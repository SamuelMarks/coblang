#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Token- and brace-aware Rust + C/C++ Doxygen documentation coverage auditor.

Audits 100% of:
1. Rust (`.rs`) files across `src/`, `crates/`, `tools/`, `tests/`, and `build.rs`:
   - File-level `//!` inner module headers.
   - External `mod foo;` and inline `mod foo { ... }` declarations.
   - All `struct`, `enum`, `trait` (including `unsafe trait`), `union`, `type`, `const`,
     `static` (including `static mut` and `thread_local!`), and `macro_rules!` items
     (including `r#...` raw identifiers).
   - Every `struct` named field, `union` field, `enum` variant, and `enum` struct-variant
     field across all `#[cfg(...)]` blocks (including inactive OS/arch/feature blocks).
   - Every `fn` (free functions, `trait` methods, `impl` methods, `extern "C"` functions,
     `r#...` raw-ident functions, multi-line generic headers, and nested `<...>` bounds
     such as `FnOnce(...) -> R`), verifying `# Arguments` and backticked `` `param` ``
     entries for every non-`self`/`_` parameter (including destructured patterns).
2. C / C++ (`.c`, `.cpp`, `.h`, `.hpp`) files and CMake layouts:
   - File-level `@file` Doxygen headers.
   - All `struct` and `union` definitions plus every member field inside them.
   - Top-level `static` variables/tables in `.c`/`.cpp` translation units.
   - All function declarations and definitions (including `extern "C"`, `static`, and
     inline header helpers), verifying `@brief`, `@param` for every non-`void` parameter,
     and `@return` / `@returns` for every non-`void` return type.
   - CMake C++ layout rule: any `CMakeLists.txt` C++ project places `.hpp`/`.cpp` files
     in a `src/` subdirectory with a companion `src/CMakeLists.txt`.
"""

from __future__ import annotations

import argparse
import dataclasses
import pathlib
import re
import sys
import tempfile
import unittest
from collections.abc import Sequence

EXCLUDED_REPO_DIRS: frozenset[str] = frozenset(
    {
        ".git",
        "target",
        "__pycache__",
        ".venv",
        ".wasm-cache",
        ".upstream-cache",
        ".mypy_cache",
        ".ruff_cache",
    }
)

ITEM_QUALIFIERS: frozenset[str] = frozenset({"default", "async", "unsafe", "safe"})


@dataclasses.dataclass(frozen=True)
class RustToken:
    """Single lexical token from a Rust source file.

    Attributes:
        kind: Token category (`"OUTER_DOC"`, `"INNER_DOC"`, `"STR"`, `"LIFETIME"`, `"IDENT"`, `"NUM"`, `"PUNCT"`).
        text: Exact source text slice of the token.
        line: 1-based starting line number.
    """

    kind: str
    text: str
    line: int


def tokenize_rust(src: str) -> list[RustToken]:
    """Tokenizes Rust source text while preserving `///`/`/**` and `//!`/`/*!` doc tokens.

    Ignores ordinary `//` and nested `/* ... */` comments and never misclassifies comment
    or string/raw-string/character literal contents as Rust declarations or braces.

    Args:
        src: Full UTF-8 Rust source text.

    Returns:
        Ordered list of `RustToken` instances.
    """
    src = src.removeprefix("\ufeff")
    n = len(src)
    i = 0
    line = 1
    out: list[RustToken] = []
    raw_str_re = re.compile(r"b?c?r(#*)\"")

    while i < n:
        ch = src[i]
        if ch == "\n":
            line += 1
            i += 1
            continue
        if ch in " \t\r":
            i += 1
            continue
        if src.startswith("//", i):
            end = src.find("\n", i)
            if end == -1:
                end = n
            seg = src[i:end]
            if seg.startswith("///") and not seg.startswith("////"):
                out.append(RustToken("OUTER_DOC", seg, line))
            elif seg.startswith("//!"):
                out.append(RustToken("INNER_DOC", seg, line))
            i = end
            continue
        if src.startswith("/*", i):
            start_line = line
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    if src[j] == "\n":
                        line += 1
                    j += 1
            seg = src[i:j]
            if seg.startswith("/**") and not seg.startswith("/***") and seg != "/**/":
                out.append(RustToken("OUTER_DOC", seg, start_line))
            elif seg.startswith("/*!"):
                out.append(RustToken("INNER_DOC", seg, start_line))
            i = j
            continue
        m_raw = raw_str_re.match(src, i)
        if m_raw is not None:
            hashes = m_raw.group(1)
            start_line = line
            j = m_raw.end()
            close_pat = '"' + hashes
            end = src.find(close_pat, j)
            end = n if end == -1 else end + len(close_pat)
            line += src[i:end].count("\n")
            out.append(RustToken("STR", src[i:end], start_line))
            i = end
            continue
        if ch == '"' or (ch in "bc" and i + 1 < n and src[i + 1] == '"'):
            start_line = line
            j = i + (2 if ch in "bc" else 1)
            while j < n:
                if src[j] == "\\":
                    if j + 1 < n and src[j + 1] == "\n":
                        line += 1
                    j += 2
                    continue
                if src[j] == "\n":
                    line += 1
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            out.append(RustToken("STR", src[i:j], start_line))
            i = j
            continue
        if ch == "b" and i + 1 < n and src[i + 1] == "'":
            j = i + 2
            if j < n and src[j] == "\\":
                j += 2
                while j < n and src[j] != "'":
                    j += 1
                j = min(n, j + 1)
            else:
                j = min(n, j + 2)
            out.append(RustToken("STR", src[i:j], line))
            i = j
            continue
        if ch == "'":
            if i + 2 < n and src[i + 1] != "\\" and src[i + 2] == "'":
                out.append(RustToken("STR", src[i : i + 3], line))
                i += 3
                continue
            if i + 1 < n and src[i + 1] == "\\":
                j = i + 3
                while j < n and src[j] != "'":
                    j += 1
                j = min(n, j + 1)
                out.append(RustToken("STR", src[i:j], line))
                i = j
                continue
            j = i + 1
            while j < n and (src[j].isalnum() or src[j] == "_"):
                j += 1
            out.append(RustToken("LIFETIME", src[i:j], line))
            i = j
            continue
        if (
            src.startswith("r#", i)
            and i + 2 < n
            and (src[i + 2].isalpha() or src[i + 2] == "_")
        ):
            j = i + 2
            while j < n and (src[j].isalnum() or src[j] == "_"):
                j += 1
            out.append(RustToken("IDENT", src[i:j], line))
            i = j
            continue
        if ch.isalpha() or ch == "_":
            j = i + 1
            while j < n and (src[j].isalnum() or src[j] == "_"):
                j += 1
            out.append(RustToken("IDENT", src[i:j], line))
            i = j
            continue
        if ch.isdigit():
            j = i + 1
            while j < n and (src[j].isalnum() or src[j] in "_."):
                j += 1
            out.append(RustToken("NUM", src[i:j], line))
            i = j
            continue
        matched_multi = False
        for punct in ("..=", "::", "->", "=>", "..", "#!"):
            if src.startswith(punct, i):
                out.append(RustToken("PUNCT", punct, line))
                i += len(punct)
                matched_multi = True
                break
        if not matched_multi:
            out.append(RustToken("PUNCT", ch, line))
            i += 1
    return out


def _find_matching_delim(
    tokens: Sequence[RustToken], open_idx: int, open_ch: str, close_ch: str
) -> int:
    """Finds the token index of the matching closing delimiter `close_ch` for `tokens[open_idx]`.

    Args:
        tokens: Token stream.
        open_idx: Index of the opening delimiter token.
        open_ch: Opening punctuation character (`"("`, `"["`, or `"{"`).
        close_ch: Matching closing punctuation character (`")"`, `"]"`, or `"}"`).

    Returns:
        Token index of the matching `close_ch` (or `len(tokens) - 1` on malformed input).
    """
    depth = 0
    for idx in range(open_idx, len(tokens)):
        tok = tokens[idx]
        if tok.kind == "PUNCT":
            if tok.text == open_ch:
                depth += 1
            elif tok.text == close_ch:
                depth -= 1
                if depth == 0:
                    return idx
    return max(open_idx, len(tokens) - 1)


def _skip_angle_generics(tokens: Sequence[RustToken], idx: int) -> int:
    """Advances past an optional `<...>` generic parameter list starting at `tokens[idx]`.

    Args:
        tokens: Token stream.
        idx: Candidate index of `<`.

    Returns:
        Index immediately following the matching `>`, or `idx` if `tokens[idx]` is not `<`.
    """
    if idx >= len(tokens) or tokens[idx].kind != "PUNCT" or tokens[idx].text != "<":
        return idx
    angle = 0
    paren = 0
    bracket = 0
    brace = 0
    cur = idx
    while cur < len(tokens):
        t = tokens[cur]
        if t.kind == "PUNCT":
            if t.text == "(":
                paren += 1
            elif t.text == ")":
                paren = max(0, paren - 1)
            elif t.text == "[":
                bracket += 1
            elif t.text == "]":
                bracket = max(0, bracket - 1)
            elif t.text == "{":
                brace += 1
            elif t.text == "}":
                brace = max(0, brace - 1)
            elif paren == 0 and bracket == 0 and brace == 0:
                if t.text == "<":
                    angle += 1
                elif t.text == ">":
                    angle -= 1
                    if angle == 0:
                        return cur + 1
        cur += 1
    return cur


def _split_top_level_commas(tokens: Sequence[RustToken]) -> list[list[RustToken]]:
    """Splits a token slice on top-level `,` tokens outside `()`, `[]`, `{}`, and `<>`.

    Args:
        tokens: Slice inside `(...)` or `{...}` excluding outer delimiters.

    Returns:
        Non-empty comma-separated token sublists.
    """
    parts: list[list[RustToken]] = []
    cur: list[RustToken] = []
    paren = 0
    bracket = 0
    brace = 0
    angle = 0
    for tok in tokens:
        is_top_comma = False
        if tok.kind == "PUNCT":
            if tok.text == "(":
                paren += 1
            elif tok.text == ")":
                paren = max(0, paren - 1)
            elif tok.text == "[":
                bracket += 1
            elif tok.text == "]":
                bracket = max(0, bracket - 1)
            elif tok.text == "{":
                brace += 1
            elif tok.text == "}":
                brace = max(0, brace - 1)
            elif paren == 0 and bracket == 0 and brace == 0:
                if tok.text == "<":
                    angle += 1
                elif tok.text == ">":
                    angle = max(0, angle - 1)
                elif tok.text == "," and angle == 0:
                    is_top_comma = True
        if is_top_comma:
            if cur:
                parts.append(cur)
                cur = []
        else:
            cur.append(tok)
    if cur:
        parts.append(cur)
    return parts


def _unquote_rust_str(lit: str) -> str:
    """Extracts the inner text of a Rust string or raw-string literal token for `#[doc = ...]`.

    Args:
        lit: Raw string literal token text.

    Returns:
        Unquoted string content.
    """
    m_raw = re.match(r"^b?c?r(#*)\"(.*)\"\1$", lit, re.DOTALL)
    if m_raw is not None:
        return m_raw.group(2)
    if lit.startswith(('b"', 'c"')) and lit.endswith('"'):
        return lit[2:-1]
    if lit.startswith('"') and lit.endswith('"') and len(lit) >= 2:
        return lit[1:-1]
    return lit


def _inspect_attribute(attr_inner: Sequence[RustToken]) -> tuple[list[str], bool]:
    """Extracts `#[doc = "..."]` text lines and `#[test]` / `#[*::test]` markers from an attribute.

    Args:
        attr_inner: Tokens inside `#[ ... ]` or `#![ ... ]`.

    Returns:
        Tuple of `(extracted_doc_lines, is_test_attribute)`.
    """
    docs: list[str] = []
    is_test = False
    if not attr_inner:
        return docs, is_test
    first = attr_inner[0]
    if first.kind == "IDENT" and first.text == "doc":
        for idx, tok in enumerate(attr_inner):
            if tok.kind == "PUNCT" and tok.text == "=" and idx + 1 < len(attr_inner):
                nxt = attr_inner[idx + 1]
                if nxt.kind == "STR":
                    docs.append(_unquote_rust_str(nxt.text))
        if not docs:
            docs.append("doc")
    ident_chain = [
        t.text
        for t in attr_inner
        if t.kind == "IDENT" or (t.kind == "PUNCT" and t.text in ("::", "("))
    ]
    if ident_chain:
        head_idents: list[str] = []
        for item in ident_chain:
            if item == "(":
                break
            if item != "::":
                head_idents.append(item)
        if head_idents and head_idents[-1] == "test":
            is_test = True
    return docs, is_test


def _extract_pattern_bindings(pat_tokens: Sequence[RustToken]) -> list[str]:
    """Extracts bound parameter identifier names from a Rust parameter pattern before `:`.

    Handles simple `[mut] [ref] x`, raw `r#type`, `x @ subpat`, tuple `(a, b)`, slice `[a, b]`,
    and struct `Foo { a, b: c, .. }` destructuring while excluding `self` and `_`.

    Args:
        pat_tokens: Pattern tokens preceding the parameter's top-level `:` token.

    Returns:
        Ordered list of bound variable identifiers.
    """
    # Strip leading outer attributes `#[...]` on parameter.
    cleaned: list[RustToken] = []
    i = 0
    while i < len(pat_tokens):
        if (
            pat_tokens[i].kind == "PUNCT"
            and pat_tokens[i].text == "#"
            and i + 1 < len(pat_tokens)
            and pat_tokens[i + 1].kind == "PUNCT"
            and pat_tokens[i + 1].text == "["
        ):
            close_b = _find_matching_delim(pat_tokens, i + 1, "[", "]")
            i = close_b + 1
            continue
        cleaned.append(pat_tokens[i])
        i += 1

    if not cleaned:
        return []
    only_idents = [t.text for t in cleaned if t.kind == "IDENT"]
    if only_idents in (["self"], ["mut", "self"]):
        return []

    bindings: list[str] = []
    idx = 0
    while idx < len(cleaned):
        tok = cleaned[idx]
        if tok.kind == "PUNCT" and tok.text == "{":
            close_brace = _find_matching_delim(cleaned, idx, "{", "}")
            for field_part in _split_top_level_commas(cleaned[idx + 1 : close_brace]):
                if any(ft.kind == "PUNCT" and ft.text == ".." for ft in field_part):
                    continue
                colon_pos = -1
                for f_i, ft in enumerate(field_part):
                    if ft.kind == "PUNCT" and ft.text == ":":
                        colon_pos = f_i
                        break
                if colon_pos >= 0:
                    bindings.extend(
                        _extract_pattern_bindings(field_part[colon_pos + 1 :])
                    )
                else:
                    bindings.extend(_extract_pattern_bindings(field_part))
            idx = close_brace + 1
            continue
        if tok.kind == "IDENT":
            word = tok.text
            if word in ("mut", "ref", "self", "Self", "box", "_"):
                idx += 1
                continue
            # Skip path prefix segments `Foo::Bar(...)` or struct constructor `Foo { ... }`.
            if idx + 1 < len(cleaned) and cleaned[idx + 1].kind == "PUNCT":
                nxt_p = cleaned[idx + 1].text
                if nxt_p in ("::", "{", "("):
                    idx += 1
                    continue
            if (
                idx > 0
                and cleaned[idx - 1].kind == "PUNCT"
                and cleaned[idx - 1].text == "::"
            ):
                idx += 1
                continue
            bindings.append(word)
        idx += 1
    return bindings


def _parse_fn_parameter_bindings(param_list_tokens: Sequence[RustToken]) -> list[str]:
    """Parses all non-receiver, non-`_` parameter names from tokens inside `fn name(...)`.

    Args:
        param_list_tokens: Tokens strictly inside the function's parameter parentheses.

    Returns:
        Ordered list of parameter identifiers requiring `# Arguments` documentation.
    """
    out: list[str] = []
    for param in _split_top_level_commas(param_list_tokens):
        paren = 0
        bracket = 0
        brace = 0
        angle = 0
        colon_idx = -1
        i = 0
        while i < len(param):
            tok = param[i]
            if (
                tok.kind == "PUNCT"
                and tok.text == "#"
                and i + 1 < len(param)
                and param[i + 1].kind == "PUNCT"
                and param[i + 1].text == "["
            ):
                i = _find_matching_delim(param, i + 1, "[", "]") + 1
                continue
            if tok.kind == "PUNCT":
                if tok.text == "(":
                    paren += 1
                elif tok.text == ")":
                    paren = max(0, paren - 1)
                elif tok.text == "[":
                    bracket += 1
                elif tok.text == "]":
                    bracket = max(0, bracket - 1)
                elif tok.text == "{":
                    brace += 1
                elif tok.text == "}":
                    brace = max(0, brace - 1)
                elif paren == 0 and bracket == 0 and brace == 0:
                    if tok.text == "<":
                        angle += 1
                    elif tok.text == ">":
                        angle = max(0, angle - 1)
                    elif tok.text == ":" and angle == 0:
                        colon_idx = i
                        break
            i += 1
        if colon_idx < 0:
            continue
        out.extend(_extract_pattern_bindings(param[:colon_idx]))
    return out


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


def _audit_named_fields(
    field_block_inner: Sequence[RustToken], owner_desc: str, acc: _RustAuditAcc
) -> None:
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
                has_vis = (
                    i + 1 < len(entry)
                    and entry[i + 1].kind == "PUNCT"
                    and entry[i + 1].text == "("
                )
                i = (
                    _find_matching_delim(entry, i + 1, "(", ")") + 1
                    if has_vis
                    else i + 1
                )
                continue
            if (
                tok.kind == "IDENT"
                and i + 1 < len(entry)
                and entry[i + 1].kind == "PUNCT"
                and entry[i + 1].text == ":"
            ):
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


def _audit_enum_variants(
    enum_body_inner: Sequence[RustToken], enum_name: str, acc: _RustAuditAcc
) -> None:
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

    Allows intervening non-doc inner attributes such as `#![allow(...)]` or `#![cfg_attr(...)]`.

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


def _audit_rust_scope(
    tokens: Sequence[RustToken], scope_kind: str, acc: _RustAuditAcc
) -> None:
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
        # Inner attribute `#![...]`
        if (
            tok.kind == "PUNCT"
            and tok.text == "#!"
            and i + 1 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "["
        ):
            i = _find_matching_delim(tokens, i + 1, "[", "]") + 1
            continue
        # Outer attribute `#[...]`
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
        # Visibility `pub` / `pub(...)`
        if tok.kind == "IDENT" and tok.text == "pub":
            has_vis = (
                i + 1 < n
                and tokens[i + 1].kind == "PUNCT"
                and tokens[i + 1].text == "("
            )
            i = _find_matching_delim(tokens, i + 1, "(", ")") + 1 if has_vis else i + 1
            continue
        # Item qualifiers (`unsafe`, `async`, `default`, `safe`)
        if tok.kind == "IDENT" and tok.text in ITEM_QUALIFIERS:
            i += 1
            continue
        # `const` qualifier before `fn` / `unsafe` / `extern` vs `const NAME:` item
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
                k = i + 2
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
                            k += 1
                            break
                    k += 1
                i = k
                continue
            reset_pending()
            i += 1
            continue

        # `extern ["ABI"] { ... }` or `extern ["ABI"] fn` or `extern crate`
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
            # `extern crate foo;`
            reset_pending()
            while i < n and not (tokens[i].kind == "PUNCT" and tokens[i].text == ";"):
                i += 1
            i += 1
            continue

        # `macro_rules! name { ... }`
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
            if (
                j < n
                and tokens[j].kind == "PUNCT"
                and tokens[j].text in ("{", "(", "[")
            ):
                close_map = {"{": "}", "(": ")", "[": "]"}
                open_c = tokens[j].text
                j = _find_matching_delim(tokens, j, open_c, close_map[open_c]) + 1
                if j < n and tokens[j].kind == "PUNCT" and tokens[j].text == ";":
                    j += 1
            i = j
            continue

        # `thread_local! { ... }` -> descend so inner `static` items are audited!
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

        # Other macro invocations `foo!(...)` / `foo! { ... }` / `foo![...]`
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
            if (
                end_m < n
                and tokens[end_m].kind == "PUNCT"
                and tokens[end_m].text == ";"
            ):
                end_m += 1
            reset_pending()
            i = end_m
            continue

        # `mod name;` or `mod name { ... }`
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

        # `struct Name ...` or `union Name ...`
        if (
            tok.kind == "IDENT"
            and tok.text in ("struct", "union")
            and i + 1 < n
            and tokens[i + 1].kind == "IDENT"
        ):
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
                        _audit_named_fields(
                            tokens[j + 1 : close_brace], f"{kw} `{sname}`", acc
                        )
                        j = close_brace + 1
                        break
                j += 1
            i = j
            continue

        # `enum Name ... { ... }`
        if (
            tok.kind == "IDENT"
            and tok.text == "enum"
            and i + 1 < n
            and tokens[i + 1].kind == "IDENT"
        ):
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

        # `trait Name ... { ... }` or trait alias `trait Name = ...;`
        if (
            tok.kind == "IDENT"
            and tok.text == "trait"
            and i + 1 < n
            and tokens[i + 1].kind == "IDENT"
        ):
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

        # `impl ... { ... }`
        if tok.kind == "IDENT" and tok.text == "impl":
            # Skip `impl Trait` return/arg existential types when inside expressions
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
                elif (
                    tj.kind == "IDENT"
                    and tj.text == "for"
                    and paren == 0
                    and bracket == 0
                    and angle == 0
                ):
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

        # `static [mut] NAME: ...`
        if tok.kind == "IDENT" and tok.text == "static":
            j = i + 1
            if j < n and tokens[j].kind == "IDENT" and tokens[j].text == "mut":
                j += 1
            if (
                j + 1 < n
                and tokens[j].kind == "IDENT"
                and tokens[j + 1].kind == "PUNCT"
                and tokens[j + 1].text == ":"
            ):
                st_name = tokens[j].text
                acc.record(
                    bool(doc_chunks),
                    tok.line,
                    f"static `{st_name}` is missing `///` doc comment",
                )
                reset_pending()
                k = j + 2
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
                            k += 1
                            break
                    k += 1
                i = k
                continue

        # `type Name ...;`
        if (
            tok.kind == "IDENT"
            and tok.text == "type"
            and i + 1 < n
            and tokens[i + 1].kind == "IDENT"
        ):
            ty_name = tokens[i + 1].text
            acc.record(
                bool(doc_chunks),
                tok.line,
                f"type `{ty_name}` is missing `///` doc comment",
            )
            reset_pending()
            k = i + 2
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
                        k += 1
                        break
                k += 1
            i = k
            continue

        # `fn name[<...>](...)` (excluding `fn(...) -> ...` function-pointer type syntax!)
        if (
            tok.kind == "IDENT"
            and tok.text == "fn"
            and i + 1 < n
            and tokens[i + 1].kind == "IDENT"
        ):
            fn_name = tokens[i + 1].text
            after_gen = _skip_angle_generics(tokens, i + 2)
            if (
                after_gen < n
                and tokens[after_gen].kind == "PUNCT"
                and tokens[after_gen].text == "("
            ):
                doc_text = "\n".join(doc_chunks)
                acc.record(
                    bool(doc_chunks),
                    tok.line,
                    f"function `{fn_name}` is missing `///` doc comment",
                )
                close_paren = _find_matching_delim(tokens, after_gen, "(", ")")
                if not has_test_attr:
                    params = _parse_fn_parameter_bindings(
                        tokens[after_gen + 1 : close_paren]
                    )
                    has_args_hdr = "# Arguments" in doc_text
                    if params and not has_args_hdr:
                        acc.errors.append(
                            f"{acc.rel_path}:{tok.line}: function `{fn_name}` takes parameters "
                            f"{params} but lacks `# Arguments` section"
                        )
                    for p_name in params:
                        plain = p_name.removeprefix("r#")
                        documented_param = has_args_hdr and (
                            f"`{p_name}`" in doc_text or f"`{plain}`" in doc_text
                        )
                        acc.record(
                            documented_param,
                            tok.line,
                            f"function `{fn_name}` does not document parameter `{p_name}` under `# Arguments`",
                        )
                reset_pending()
                # Advance past return type and `where` clause to `;` or `{ ... }` body.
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
                                _audit_rust_scope(
                                    tokens[k + 1 : close_body], "FN_BODY", acc
                                )
                                k = close_body + 1
                                break
                    k += 1
                i = k
                continue

        # Inside function bodies, descend into `{ ... }` blocks to catch nested items/statics,
        # and clear stale doc comments on ordinary statements `;`.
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

        # `use ...;` clears pending docs and skips to `;`.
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
            if (
                not any(part in EXCLUDED_REPO_DIRS for part in rel_parts)
                and p.is_file()
            ):
                candidates.add(p)
    return sorted(candidates)


def audit_rust_doc_coverage(repo_root: pathlib.Path) -> tuple[int, int, list[str]]:
    """Audits all repository `.rs` files with a token- and brace-aware declaration parser.

    Args:
        repo_root: Repository root directory.

    Returns:
        Tuple of `(documented_units, total_units, violation_messages)`.
    """
    total_doc = 0
    total_units = 0
    all_errors: list[str] = []
    for rs_path in discover_rust_files(repo_root):
        rel = str(rs_path.relative_to(repo_root))
        src = rs_path.read_text(encoding="utf-8")
        tokens = tokenize_rust(src)
        acc = _RustAuditAcc(rel_path=rel)
        acc.record(
            _has_leading_inner_doc(tokens),
            1,
            "missing `//!` file/module documentation header",
        )
        _audit_rust_scope(tokens, "MOD", acc)
        total_doc += acc.documented
        total_units += acc.total
        all_errors.extend(acc.errors)
    return total_doc, total_units, all_errors


# ============================================================================
# C / C++ Doxygen Completeness & CMake `src/` Layout Auditor (Phase 7.2)
# ============================================================================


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

    Handles function-pointer parameters such as `void (*jmp_fn)(void *, int)`,
    arrays `char buf[64]`, pointers `const cob_field *const *fields`, and `(void)` / `...`.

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
        `True` when the return type is not `void` (note `void *` IS non-void!).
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

    # 1. File-level `@file` Doxygen block
    has_file_doc = bool(re.search(r"/\*\*[\s\S]*?@file\b[\s\S]*?\*/", src))
    record(has_file_doc, 1, "missing `/** @file ... */` Doxygen file header")

    # Strip non-Doxygen comments and preprocessor lines while preserving line numbers,
    # keeping `/** ... */` and `/// ...` Doxygen blocks attached to declarations.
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
        # Ignore simple non-function typedefs (`typedef int8_t cob_s8_t;`, `typedef jmp_buf __cob_jmp_buf_t;`)
        if stmt.startswith("typedef ") and "{" not in stmt:
            return
        # Ignore `extern` variable imports (`COB_EXT_IMPORT int cob_call_params;`) if documented or check it!
        if re.match(r"^(?:COB_EXT_IMPORT|extern)\s+(?!\"C\")[^()]+$", stmt):
            var_idents = re.findall(r"[A-Za-z_][A-Za-z0-9_]*", stmt)
            vname = var_idents[-1] if var_idents else stmt
            record(
                bool(doc), s_line, f"global declaration `{vname}` lacks Doxygen comment"
            )
            return
        # Top-level `static` global variable / table
        if stmt.startswith("static ") and "(" not in stmt.split("=", 1)[0]:
            lhs = stmt.split("=", 1)[0]
            lhs_no_arr = re.sub(r"\[[^\]]*\]", "", lhs)
            var_idents = re.findall(r"[A-Za-z_][A-Za-z0-9_]*", lhs_no_arr)
            vname = var_idents[-1] if var_idents else lhs
            record(
                bool(doc), s_line, f"static variable `{vname}` lacks Doxygen comment"
            )
            return
        # Function prototype or definition (linear `(` scan avoiding regex backtracking)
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
        # Preprocessor directives `#...` (including `\` line continuations) when outside statements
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
        # Doxygen block comment `/** ... */`
        if (
            src.startswith("/**", i)
            and not src.startswith("/***", i)
            and not src.startswith("/**/", i)
        ):
            end_c = src.find("*/", i + 3)
            end_c = n if end_c == -1 else end_c + 2
            seg = src[i:end_c]
            if brace_depth == len(extern_c_depths) and "@file" not in seg:
                pending_doc = (pending_doc + "\n" + seg).strip() if pending_doc else seg
            line += seg.count("\n")
            i = end_c
            continue
        # Non-Doxygen block comment `/* ... */`
        if src.startswith("/*", i):
            end_c = src.find("*/", i + 2)
            end_c = n if end_c == -1 else end_c + 2
            line += src[i:end_c].count("\n")
            i = end_c
            continue
        # Doxygen `///` comment
        if src.startswith("///", i) and not src.startswith("////", i):
            end_l = src.find("\n", i)
            end_l = n if end_l == -1 else end_l
            seg = src[i:end_l]
            if brace_depth == len(extern_c_depths):
                pending_doc = (pending_doc + "\n" + seg).strip() if pending_doc else seg
            i = end_l
            continue
        # Regular `//` comment
        if src.startswith("//", i):
            end_l = src.find("\n", i)
            i = n if end_l == -1 else end_l
            continue
        # String or char literal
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
                    # Read optional trailing typedef alias before `;`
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
                    # Ignore static variable array initializer `{0, 0};` when `m_su` matched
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


def audit_c_cpp_doc_coverage(repo_root: pathlib.Path) -> tuple[int, int, list[str]]:
    """Audits all repository C/C++ files for 100% Doxygen coverage and CMake `src/` layout compliance.

    Args:
        repo_root: Repository root directory.

    Returns:
        Tuple of `(documented_units, total_units, violation_messages)`.
    """
    doc_sum = 0
    tot_sum = 0
    errors = verify_cmake_cpp_layout(repo_root)
    for c_path in discover_c_cpp_files(repo_root):
        rel = str(c_path.relative_to(repo_root))
        d, t, errs = audit_c_cpp_file_text(c_path.read_text(encoding="utf-8"), rel)
        doc_sum += d
        tot_sum += t
        errors.extend(errs)
    return doc_sum, tot_sum, errors


class DocCoverageAuditSelfTests(unittest.TestCase):
    """Branch-complete unit tests for Rust and C/C++ documentation coverage auditors."""

    def test_rust_tokenizer_and_helper_edge_cases(self) -> None:
        """Exercises all `tokenize_rust`, delimiter, generic, unquote, attribute, and pattern branches."""
        tricky_src = (
            "\ufeff//! Inner doc\n"
            "// plain comment\n"
            "//// four-slash non-doc\n"
            "/* outer /* nested\n */ comment */\n"
            "/** block outer doc\n */\n"
            "/*! block inner doc */\n"
            "/**/\n"
            'r#"raw\nstring"#\n'
            'r#"unclosed raw\n'
        )
        toks = tokenize_rust(tricky_src)
        self.assertTrue(any(t.kind == "INNER_DOC" for t in toks))
        self.assertTrue(any(t.kind == "OUTER_DOC" for t in toks))

        tricky_lits = (
            '"esc\\\nline\n\\"end" b"bytes" c"cstr" '
            "b'a' b'\\x7f' 'z' '\\n' '\\x7f' 'lt r#type 123_456.78 ..= -> => #! // eof_no_nl"
        )
        toks2 = tokenize_rust(tricky_lits)
        self.assertTrue(any(t.kind == "LIFETIME" and t.text == "'lt" for t in toks2))
        self.assertTrue(any(t.kind == "NUM" for t in toks2))
        # Unclosed string literal at EOF
        toks_unclosed = tokenize_rust('"unterminated')
        self.assertEqual(toks_unclosed[0].kind, "STR")

        # Malformed unclosed delimiter & angle generics
        unclosed_p = tokenize_rust("(a, b")
        self.assertEqual(
            _find_matching_delim(unclosed_p, 0, "(", ")"), len(unclosed_p) - 1
        )
        gen_toks = tokenize_rust("<[u8; 4], Const<{ 1 + 2 }>, Fn(i32)>")
        self.assertEqual(_skip_angle_generics(gen_toks, 0), len(gen_toks))
        unclosed_g = tokenize_rust("<T")
        self.assertEqual(_skip_angle_generics(unclosed_g, 0), len(unclosed_g))
        # Consecutive/leading commas and generics in `_split_top_level_commas`
        comma_toks = tokenize_rust(", A<B, C>, [u8; 2], { 1 },, D")
        self.assertEqual(len(_split_top_level_commas(comma_toks)), 4)
        self.assertEqual(_split_top_level_commas([]), [])

        # `_unquote_rust_str` & `_inspect_attribute`
        self.assertEqual(_unquote_rust_str('r#"hi"#'), "hi")
        self.assertEqual(_unquote_rust_str('b"hi"'), "hi")
        self.assertEqual(_unquote_rust_str('"hi"'), "hi")
        self.assertEqual(_unquote_rust_str("plain"), "plain")
        self.assertEqual(_inspect_attribute([]), ([], False))
        self.assertEqual(
            _inspect_attribute(tokenize_rust('doc = "hello"')), (["hello"], False)
        )
        self.assertEqual(
            _inspect_attribute(tokenize_rust("doc = NON_STR")), (["doc"], False)
        )
        self.assertEqual(
            _inspect_attribute(tokenize_rust("doc(hidden)")), (["doc"], False)
        )
        self.assertEqual(
            _inspect_attribute(tokenize_rust('tokio::test(flavor = "multi_thread")')),
            ([], True),
        )
        self.assertEqual(_inspect_attribute(tokenize_rust("123")), ([], False))
        self.assertEqual(_inspect_attribute(tokenize_rust("(a)")), ([], False))

        # `_extract_pattern_bindings` & `_parse_fn_parameter_bindings`
        self.assertEqual(_extract_pattern_bindings(tokenize_rust("#[attr]")), [])
        self.assertEqual(_extract_pattern_bindings(tokenize_rust("mut self")), [])
        self.assertEqual(_extract_pattern_bindings(tokenize_rust("ns::UNIT_CONST")), [])
        pat_toks = tokenize_rust(
            "#[cfg(unix)] mut self, "
            "#[allow(unused)] Pt { x, y: z, .. }: Pt, "
            "ns::Wrap(inner): ns::Wrap<[u8; 2]>, "
            "[s1, s2]: [u8; 2], "
            "<T as Trait>::Pat: i32, "
            "bare_no_colon, "
            "_: [u8; { 1 }]"
        )
        self.assertEqual(
            _parse_fn_parameter_bindings(pat_toks),
            ["x", "z", "inner", "s1", "s2", "T", "as", "Trait"],
        )
        # `_has_leading_inner_doc` branches
        self.assertFalse(_has_leading_inner_doc([]))
        self.assertTrue(
            _has_leading_inner_doc(
                tokenize_rust('#![allow(unused)]\n#![doc = "inner attr doc"]\n')
            )
        )
        self.assertFalse(
            _has_leading_inner_doc(tokenize_rust("#![allow(unused)]\npub struct S;\n"))
        )

    def test_rust_parser_covers_fields_variants_raw_idents_generics_and_destructured_args(
        self,
    ) -> None:
        """Verifies positive 100% and negative missing-doc detection across complex Rust syntax."""
        good_rs = (
            "//! File module docs.\n"
            "#![allow(dead_code)]\n"
            "use std::collections::{BTreeMap, BTreeSet};\n"
            "extern crate core;\n"
            "/// Macro docs.\nmacro_rules! m { ($x:ident) => { fn $x() {} }; }\n"
            "/// Paren macro.\nmacro_rules! mp ( () => {} );\n"
            "/// No-body macro.\nmacro_rules! mb;\n"
            "vec![1, 2, 3];\n"
            "foo! { 1 }\n"
            "/// Unit struct.\n#[allow(dead_code)]\npub(crate) struct Unit;\n"
            "/// Tuple struct.\npub struct Tup(pub(crate) u8);\n"
            "/// Where struct.\npub struct WhereS<T> where T: Clone {\n"
            "    /// Field v.\n    pub v: T,\n"
            "    +,\n"
            "    pub\n"
            "}\n"
            "/// Struct docs.\npub struct Pair<T> {\n"
            '    #[doc = "First field."]\n    #[cfg(unix)]\n    pub(super) a: T,\n'
            "    /// Second field.\n    b: u32,\n"
            "    #[cfg(windows)]\n"
            "}\n"
            "/// Where enum.\npub enum WhereE<T> where T: Clone {\n"
            "    /// Variant A.\n    + A(T),\n"
            "}\n"
            "/// Enum docs.\npub enum Kind {\n"
            '    #[doc = "Unit variant."]\n    Empty,\n'
            "    /// Struct variant.\n    Named {\n        /// Payload field.\n        val: i32,\n    },\n"
            "    #[cfg(windows)]\n"
            "}\n"
            "/// Const item.\npub const C_ARR: [u8; 2] = { ([1, 2]) };\n"
            "const _: () = ();\n"
            "const;\n"
            "/// Static mut item.\nstatic mut G_STATE: [u8; 1] = { ([0]) };\n"
            "/// Static tuple.\nstatic G_TUP: (u8, u8) = (1, 2);\n"
            "static;\n"
            "thread_local! {\n    /// Thread-local static.\n    static TL_VAL: u32 = 1;\n}\n"
            "/// Type alias.\npub type Callback = [Box<dyn Fn(i32) -> ({ 1 })>; 1];\n"
            "/// Tuple type.\npub type TupTy = (u8, u8);\n"
            "/// Brace type.\npub type TBrace = { u8 };\n"
            "/// External module.\npub mod submod;\n"
            "mod inline_mod {\n    //! Inline module inner doc.\n}\n"
            'extern "C" {\n    /// Foreign fn.\n    fn c_hook();\n}\n'
            '/// Extern C fn.\npub const unsafe extern "C" fn exported() -> (i32, [u8; 1]) { (0, [0]) }\n'
            "/// Trait alias.\npub trait CloneAlias = Clone;\n"
            "/// Trait docs.\npub unsafe trait Port {\n"
            "    /// Associated type.\n    type Out;\n"
            "    /// Method docs.\n    /// # Arguments\n    /// * `cb` - Callback.\n    /// * `x` - Tuple left.\n    /// * `y` - Tuple right.\n"
            "    fn r#return<F: FnOnce(i32) -> i32>(&self, cb: F, (x, y): (i32, i32)) -> Result<Self::Out, ()>;\n"
            "}\n"
            "impl Unit {\n    /// Inherent method.\n    pub fn make() -> impl Clone {\n"
            "        //! Inner note inside fn.\n"
            "        let _ = (1, [2]);\n        { let y = 3; let _ = y; }\n        0_u8\n    }\n}\n"
            "impl<T: Clone> Port for Pair<[T; 1]> {\n"
            "    /// Out type.\n    type Out = i32;\n"
            "    /// Impl method.\n    /// # Arguments\n    /// * `cb` - Callback.\n    /// * `x` - X.\n    /// * `y` - Y.\n"
            "    fn r#return<F: FnOnce(i32) -> i32>(&self, cb: F, (x, y): (i32, i32)) -> Result<i32, ()> { Ok(cb(x + y)) }\n"
            "}\n"
            "impl<T> !Send for (Pair<T>);\n"
            "#[test]\n/// Test docs without needing `# Arguments`.\nfn sample_test() {}\n"
        )
        # Also test malformed EOF fragments directly on `_audit_rust_scope`
        for frag in (
            "pub",
            "/// d\nconst EOF_C: u8 = 1",
            "/// d\nstatic EOF_S: u8 = 1",
            "impl EofImpl",
            "struct EofStruct",
            "enum EofEnum",
            "trait EofTrait",
            "type EofType",
            "fn not_a_fn_ptr_or_call;",
            "/// Doc.\nfn eof_fn()",
            "{ let outside_fn_brace = 1; }",
        ):
            acc_f = _RustAuditAcc(rel_path="frag.rs")
            _audit_rust_scope(tokenize_rust(frag), "MOD", acc_f)

        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            (tmp / "src" / "target").mkdir(parents=True)
            (tmp / "src" / "dir.rs").mkdir(parents=True)
            (tmp / "src" / "target" / "ignored.rs").write_text(
                "fn ignored() {}\n", encoding="utf-8"
            )
            (tmp / "src" / "lib.rs").write_text(good_rs, encoding="utf-8")
            doc_c, tot_c, errs = audit_rust_doc_coverage(tmp)
            self.assertEqual(errs, [])
            self.assertEqual(doc_c, tot_c)
            self.assertGreater(tot_c, 15)

            bad_rs = (
                "pub struct Undoc { pub f: u8 }\n"
                "pub enum E { V { g: u8 } }\n"
                "fn calc(a: i32, b: i32) -> i32 { a + b }\n"
            )
            (tmp / "src" / "bad.rs").write_text(bad_rs, encoding="utf-8")
            d2, t2, errs2 = audit_rust_doc_coverage(tmp)
            self.assertLess(d2, t2)
            self.assertTrue(any("missing `//!`" in e for e in errs2))
            self.assertTrue(any("field `f`" in e for e in errs2))
            self.assertTrue(any("variant `E::V`" in e for e in errs2))
            self.assertTrue(any("field `g`" in e for e in errs2))
            self.assertTrue(any("parameter `a`" in e for e in errs2))

    def test_c_cpp_doxygen_and_cmake_layout_auditor(self) -> None:
        """Verifies Doxygen `@file`, `@struct`, field, `@param`, `@return`, CMake `src/`, and `main` CLI."""
        self.assertEqual(_split_c_params("void"), [])
        self.assertEqual(_split_c_params("int a, ..., int"), ["a", "int"])
        self.assertEqual(_split_c_params("int a,"), ["a"])
        self.assertEqual(_split_c_params("*"), [])
        self.assertFalse(_c_return_is_non_void("static inline"))
        self.assertFalse(_c_return_is_non_void("void"))
        self.assertTrue(_c_return_is_non_void("void *"))

        good_h = (
            "/**\n * @file demo.h\n * @brief Demo header.\n */\n"
            "#define MULTI_MACRO \\\n    1\n"
            "#define CONT_EOF \\\n"
        )
        d0, t0, e0 = audit_c_cpp_file_text(good_h, "eof_macro.h")
        self.assertEqual(e0, [])
        self.assertEqual(d0, t0)
        _, _, _ = audit_c_cpp_file_text("/** @file c.h */\n#define NO_NL 1", "c.h")
        _, _, _ = audit_c_cpp_file_text('/** @file d.h */\n"unclosed_str', "d.h")
        _, _, _ = audit_c_cpp_file_text(
            "/** @file e.h */\n/** @brief s */\nstruct {/** @brief f */int a[2];}",
            "e.h",
        )

        rich_cpp = (
            "/**\n * @file rich.hpp\n * @brief Rich header.\n */\n"
            "/* regular block\n comment */\n"
            "// regular line comment\n"
            "//// four-slash line comment\n"
            "typedef int my_int_t;\n"
            "int plain_global = 1;\n"
            '"top_str";\n'
            "{\n0\n};\n"
            ";\n"
            'extern "C" {\n'
            "/** @brief Imported global counter. */\n"
            "extern int g_counter;\n"
            "/** @brief Static lookup table. */\n"
            'static const char *g_name = "line\\\ncont\nend";\n'
            "/** @struct box_s\n * @brief Box container.\n */\n"
            "/** @brief Extra doc line. */\n"
            "typedef struct box_s {\n"
            "    /* non-doc inside struct */\n"
            "    // line non-doc inside struct\n"
            "    /** @brief First part. */\n"
            "    /** @brief Value slot. */\n    int v;\n"
            "    /// Slash doc line 1.\n"
            "    /// Slash doc line 2.\n"
            "    int (*hook)(int);\n"
            "    ;\n"
            "} box_t;\n"
            "/** @brief Multiline alias struct. */\n"
            "typedef struct {\n    /** @brief Val. */\n    int z;\n}\nml_alias_t;\n"
            "/** @brief Nested struct. */\n"
            "struct outer_s { struct { /** @brief k */ int k; } /** @brief Inner field. */ inner; };\n"
            "}\n"
            "/// Triple-slash function doc line 1.\n"
            "/// @param in_val Input integer.\n"
            "/// @param fn_ptr Callback pointer.\n"
            "/// @return Transformed result.\n"
            "int run_box(int in_val, int (*fn_ptr)(void *, int));\n"
            "/** @brief Void helper.\n */\n"
            "void noop_helper(void) {\n"
            "    /// inner doc ignored inside body\n"
            '    const char *s = "a\\nb";\n'
            "    if (s) {}\n"
            "}\n"
            "if (1);\n"
            "(fn_call)(1);\n"
            "// trailing eof comment"
        )
        d, t, errs = audit_c_cpp_file_text(rich_cpp, "include/rich.hpp")
        self.assertEqual(errs, [])
        self.assertEqual(d, t)
        # Also test `///` at EOF without newline and unclosed struct/comments
        _, _, _ = audit_c_cpp_file_text("/** @file a.h */\n/// eof doc", "a.h")
        _, _, _ = audit_c_cpp_file_text(
            "/** @file b.h */\n/** @brief s */\nstruct s { /// f\nint x; };", "b.h"
        )

        bad_c = (
            "struct s { int x; };\nstatic int g = 1;\nint add(int a) { return a; }\n"
        )
        d_b, t_b, errs_b = audit_c_cpp_file_text(bad_c, "bad.c")
        self.assertLess(d_b, t_b)
        self.assertGreaterEqual(len(errs_b), 5)

        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            # Excluded dir with CMakeLists.txt and .c + directory ending in `.c`
            (tmp / "target").mkdir()
            (tmp / "dir.c").mkdir()
            (tmp / "no_src_proj").mkdir()
            (tmp / "no_src_proj" / "CMakeLists.txt").write_text(
                "project(nosrc)\n", encoding="utf-8"
            )
            (tmp / "target" / "CMakeLists.txt").write_text(
                "project(ign)\n", encoding="utf-8"
            )
            (tmp / "target" / "ign.c").write_text("int x;\n", encoding="utf-8")

            # Compliant subproject `proj_ok` with `src/CMakeLists.txt` and `proj_c_only` with `src/only.c`
            (tmp / "proj_ok" / "src").mkdir(parents=True)
            (tmp / "proj_ok" / "CMakeLists.txt").write_text(
                "project(ok)\n", encoding="utf-8"
            )
            (tmp / "proj_ok" / "src" / "CMakeLists.txt").write_text(
                "# lib\n", encoding="utf-8"
            )
            (tmp / "proj_ok" / "src" / "ok.cpp").write_text(rich_cpp, encoding="utf-8")
            (tmp / "proj_c_only" / "src").mkdir(parents=True)
            (tmp / "proj_c_only" / "CMakeLists.txt").write_text(
                "project(co)\n", encoding="utf-8"
            )
            (tmp / "proj_c_only" / "src" / "only.c").write_text(
                good_h, encoding="utf-8"
            )
            (tmp / "src").mkdir()
            (tmp / "src" / "lib.rs").write_text("//! Module doc.\n", encoding="utf-8")

            self.assertEqual(verify_cmake_cpp_layout(tmp), [])
            self.assertEqual(main(["--repo-root", str(tmp)]), 0)
            self.assertEqual(main(["--repo-root", str(tmp), "--rust-only"]), 0)
            self.assertEqual(main(["--repo-root", str(tmp), "--c-only"]), 0)

            # Violating CMake + >50 Rust/C violations to exercise `len(errors) > 50` truncation
            (tmp / "CMakeLists.txt").write_text("project(demo)\n", encoding="utf-8")
            (tmp / "root.cpp").write_text(good_h, encoding="utf-8")
            (tmp / "src" / "sub.cpp").write_text(good_h, encoding="utf-8")
            cmake_errs = verify_cmake_cpp_layout(tmp)
            self.assertEqual(len(cmake_errs), 2)
            many_undoc = "".join(f"pub fn f{idx}(x: i32) {{}}\n" for idx in range(30))
            (tmp / "src" / "many_bad.rs").write_text(many_undoc, encoding="utf-8")
            self.assertEqual(main(["--repo-root", str(tmp)]), 1)


def run_self_tests() -> int:
    """Runs `DocCoverageAuditSelfTests` and returns `0` on success or `1` on failure.

    Returns:
        Process exit status code.
    """
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(DocCoverageAuditSelfTests)
    result = unittest.TextTestRunner(verbosity=0).run(suite)
    if not result.wasSuccessful():  # pragma: no cover
        return 1
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint running `--self-test` or full workspace Rust + C/C++ doc coverage audit.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit code (`0` when 100% covered or self-tests pass, `1` on violations).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="Run unit self-tests.")
    parser.add_argument(
        "--rust-only", action="store_true", help="Audit only Rust `.rs` files."
    )
    parser.add_argument(
        "--c-only", action="store_true", help="Audit only C/C++ files and CMake layout."
    )
    parser.add_argument(
        "--repo-root",
        default=None,
        help="Optional repository root override (defaults to parent of `scripts/`).",
    )
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    if args.self_test:
        return run_self_tests()

    repo_root = (
        pathlib.Path(args.repo_root).resolve()
        if args.repo_root
        else pathlib.Path(__file__).resolve().parent.parent
    )
    errors: list[str] = []
    if not args.c_only:
        r_doc, r_tot, r_errs = audit_rust_doc_coverage(repo_root)
        print(f"Rust doc coverage: {r_doc}/{r_tot} ({len(r_errs)} violation(s))")
        errors.extend(r_errs)
    if not args.rust_only:
        c_doc, c_tot, c_errs = audit_c_cpp_doc_coverage(repo_root)
        print(f"C/C++ Doxygen coverage: {c_doc}/{c_tot} ({len(c_errs)} violation(s))")
        errors.extend(c_errs)
    for err in errors[:50]:
        print(err, file=sys.stderr)
    if len(errors) > 50:
        print(f"... and {len(errors) - 50} more violation(s)", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
