# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Token- and delimiter-aware lexical analyzer for Rust documentation audits."""

from __future__ import annotations

import dataclasses
import re
from collections.abc import Sequence

EXCLUDED_REPO_DIRS: frozenset[str] = frozenset(
    {
        ".git",
        "target",
        "__pycache__",
        ".venv",
        ".wasm-cache",
        ".llvm-osx64-cache",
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
                i += 1 + (j - i - 1)
                continue
            j = i + 1
            while j < n and (src[j].isalnum() or src[j] == "_"):
                j += 1
            out.append(RustToken("LIFETIME", src[i:j], line))
            i = j
            continue
        if src.startswith("r#", i) and i + 2 < n and (src[i + 2].isalpha() or src[i + 2] == "_"):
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


def _find_matching_delim(tokens: Sequence[RustToken], open_idx: int, open_ch: str, close_ch: str) -> int:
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
    ident_chain = [t.text for t in attr_inner if t.kind == "IDENT" or (t.kind == "PUNCT" and t.text in ("::", "("))]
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

    Args:
        pat_tokens: Pattern tokens preceding the parameter's top-level `:` token.

    Returns:
        Ordered list of bound variable identifiers.
    """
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
                    bindings.extend(_extract_pattern_bindings(field_part[colon_pos + 1 :]))
                else:
                    bindings.extend(_extract_pattern_bindings(field_part))
            idx = close_brace + 1
            continue
        if tok.kind == "IDENT":
            word = tok.text
            if word in ("mut", "ref", "self", "Self", "box", "_"):
                idx += 1
                continue
            if idx + 1 < len(cleaned) and cleaned[idx + 1].kind == "PUNCT":
                nxt_p = cleaned[idx + 1].text
                if nxt_p in ("::", "{", "("):
                    idx += 1
                    continue
            if idx > 0 and cleaned[idx - 1].kind == "PUNCT" and cleaned[idx - 1].text == "::":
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
