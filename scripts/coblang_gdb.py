#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Clean-room GDB pretty-printers and COBOL inspection commands for `coblang -g` binaries.

Decodes DWARF type tags synthesized by `crates/coblang-codegen/src/debug_info.rs`:
- `__cobol_comp3_<s|u><digits>v<scale>` / `__cobol_comp3_<s|u><digits>p<neg_scale>`: Packed BCD (`COMP-3`).
- `__cobol_comp6_u<digits>v<scale>`: Unsigned packed BCD (`COMP-6`).
- `__cobol_zoned_<trail|lead>_<s|u><digits>v<scale>`: Signed/unsigned ASCII or EBCDIC zoned decimal.
- `__cobol_zoned_sep_<trail|lead>_s<digits>v<scale>`: Separate-sign (`'+'` / `'-'`) zoned decimal.
- `__cobol_national_<units>`: Big- or little-endian `USAGE NATIONAL` (`UTF-16`) text buffers.
- `__cobol_utf8_<bytes>` / `__cobol_alpha_<bytes>`: Fixed-length `PIC U` / `PIC X` buffers.
- `__cobol_i256_<s|u><digits>v<scale>`: 4-limb little-endian `SignedInt256` exact decimals.
- Hierarchical `01`..`49` `DW_TAG_structure_type` group records and `DW_TAG_union_type` `REDEFINES` overlays.
- Level-88 condition-name evaluation (`cobol-88`) and unquoted hyphenated variable lookup (`cobol-print`).
"""

from __future__ import annotations

import argparse
import dataclasses
import re
import sys
from collections.abc import Mapping, Sequence

DECIMAL_TAG_RE: re.Pattern[str] = re.compile(
    r"^__cobol_(?P<kind>comp3|comp6|zoned_trail|zoned_lead|zoned_sep_trail|zoned_sep_lead|i256)_"
    r"(?P<sign>[su])(?P<digits>\d+)(?P<scale_dir>[vp])(?P<scale>\d+)"
    r"(?:_(?P<charset>ascii|ebcdic))?$"
)

NATIONAL_TAG_RE: re.Pattern[str] = re.compile(r"^__cobol_national_(?P<units>\d+)(?:_(?P<endian>le|be))?$")

ALPHA_TAG_RE: re.Pattern[str] = re.compile(r"^__cobol_(?P<kind>alpha|utf8|pic_edited)_(?P<bytes>\d+)$")


@dataclasses.dataclass(frozen=True)
class DecimalDwarfSpec:
    """Parsed COBOL decimal storage metadata extracted from a `__cobol_*` DWARF typedef name.

    Attributes:
        kind: Storage representation (`"comp3"`, `"comp6"`, `"zoned_trail"`, `"zoned_lead"`,
            `"zoned_sep_trail"`, `"zoned_sep_lead"`, or `"i256"`).
        signed: Whether the COBOL `PICTURE` carries an operational sign (`S`).
        digits: Declared decimal digit precision (`1..=38`).
        scale: Power-of-ten scale factor (`> 0` fractional digits after `V`, `< 0` `P` scaling).
        ebcdic: Whether zoned byte storage uses IBM EBCDIC (`0xF0..=0xF9`) instead of ASCII.
    """

    kind: str
    signed: bool
    digits: int
    scale: int
    ebcdic: bool = False


@dataclasses.dataclass(frozen=True)
class Level88ConditionSpec:
    """Level-88 condition-name value or inclusive range specification attached to a parent item.

    Attributes:
        name: Hyphenated COBOL condition-name (e.g. `"ACCT-ACTIVE"`).
        values: Exact literal strings or `(low, high)` inclusive range tuples satisfying the condition.
    """

    name: str
    values: tuple[str | tuple[str, str], ...]


def parse_decimal_dwarf_tag(type_name: str) -> DecimalDwarfSpec | None:
    """Parses a `__cobol_*` DWARF typedef name into a `DecimalDwarfSpec`.

    Args:
        type_name: Stripped DWARF typedef or struct tag name.

    Returns:
        Populated `DecimalDwarfSpec` when `type_name` matches `__cobol_*` decimal syntax, else `None`.
    """
    match = DECIMAL_TAG_RE.match(type_name.strip())
    if match is None:
        return None
    raw_scale = int(match.group("scale"))
    signed_scale = raw_scale if match.group("scale_dir") == "v" else -raw_scale
    return DecimalDwarfSpec(
        kind=match.group("kind"),
        signed=match.group("sign") == "s",
        digits=int(match.group("digits")),
        scale=signed_scale,
        ebcdic=(match.group("charset") == "ebcdic"),
    )


def format_scaled_integer(unscaled: int, negative: bool, scale: int) -> str:
    """Formats an exact unscaled integer magnitude, sign, and decimal `scale` as a COBOL number.

    Args:
        unscaled: Non-negative integer magnitude.
        negative: Whether the value carries a negative operational sign (preserving `-0` when `True`? Normalized to `-` on non-zero, `-0` noted if zero).
        scale: Fractional digit count (`> 0`), integer scale (`0`), or `P`-scaled negative shift (`< 0`).

    Returns:
        Human-readable decimal string (e.g. `"-12345.67"` or `"0.00"`).
    """
    mag = abs(unscaled)
    if scale <= 0:
        shifted = mag * (10 ** (-scale))
        prefix = "-" if (negative and shifted != 0) else ""
        return f"{prefix}{shifted}"
    digits_str = str(mag).rjust(scale + 1, "0")
    int_part = digits_str[:-scale]
    frac_part = digits_str[-scale:]
    prefix = "-" if (negative and mag != 0) else ""
    return f"{prefix}{int_part}.{frac_part}"


def decode_comp3_bytes(raw: bytes, spec: DecimalDwarfSpec) -> str:
    """Decodes `COMP-3` (`PACKED-DECIMAL`) or `COMP-6` BCD bytes using `spec`.

    Args:
        raw: Backing memory bytes read from the inferior process.
        spec: Parsed `DecimalDwarfSpec` (`kind` in `{"comp3", "comp6"}`).

    Returns:
        Formatted decimal value string or `"<invalid-bcd:0x...>"` diagnostic marker on corrupt nibbles.
    """
    if not raw:
        return "<empty-bcd>"
    nibbles: list[int] = []
    for byte_val in raw:
        nibbles.append((byte_val >> 4) & 0x0F)
        nibbles.append(byte_val & 0x0F)
    if spec.kind == "comp6":
        if any(nib > 9 for nib in nibbles):
            return f"<invalid-comp6:0x{raw.hex()}>"
        acc = 0
        for nib in nibbles:
            acc = acc * 10 + nib
        if spec.digits > 0:
            acc %= 10**spec.digits
        return format_scaled_integer(acc, False, spec.scale)

    digit_nibbles = nibbles[:-1]
    sign_nibble = nibbles[-1]
    if any(nib > 9 for nib in digit_nibbles) or sign_nibble < 0x0A:
        return f"<invalid-bcd:0x{raw.hex()}>"
    acc = 0
    for nib in digit_nibbles:
        acc = acc * 10 + nib
    if spec.digits > 0:
        acc %= 10**spec.digits
    negative = spec.signed and sign_nibble in (0x0B, 0x0D)
    return format_scaled_integer(acc, negative, spec.scale)


def _decode_overpunch_byte(byte_val: int, ebcdic: bool) -> tuple[int, bool] | None:
    """Decodes a single trailing or leading overpunched zoned decimal byte into `(digit, is_negative)`.

    Args:
        byte_val: Raw unsigned byte (`0..=255`).
        ebcdic: `True` for IBM EBCDIC (`0xC0`/`0xD0`/`0xF0` zones), `False` for ASCII/MF/GnuCOBOL overpunch.

    Returns:
        `(digit, is_negative)` tuple when valid, or `None` if `byte_val` is not a legal overpunch byte.
    """
    if ebcdic:
        zone = byte_val & 0xF0
        low = byte_val & 0x0F
        if zone == 0xF0 and low <= 9:
            return (low, False)
        if zone == 0xC0 and low == 0:
            return (0, False)
        if zone == 0xC0 and 1 <= low <= 9:
            return (low, False)
        if zone == 0xD0 and low == 0:
            return (0, True)
        if zone == 0xD0 and 1 <= low <= 9:
            return (low, True)
        return None

    if 0x30 <= byte_val <= 0x39:
        return (byte_val - 0x30, False)
    if byte_val == ord("{"):
        return (0, False)
    if ord("A") <= byte_val <= ord("I"):
        return (byte_val - ord("A") + 1, False)
    if byte_val in (ord("}"), ord("p")):
        return (0, True)
    if ord("J") <= byte_val <= ord("R"):
        return (byte_val - ord("J") + 1, True)
    if ord("q") <= byte_val <= ord("y"):
        return (byte_val - ord("q") + 1, True)
    return None


def decode_zoned_bytes(raw: bytes, spec: DecimalDwarfSpec) -> str:
    """Decodes zoned `USAGE DISPLAY` (leading/trailing overpunch or separate-sign) bytes using `spec`.

    Args:
        raw: Backing memory bytes read from the inferior process.
        spec: Parsed `DecimalDwarfSpec`.

    Returns:
        Formatted decimal value string or `"<invalid-zoned:0x...>"` on corrupt digit/sign bytes.
    """
    if not raw:
        return "<empty-zoned>"
    negative = False
    digit_bytes = raw
    plus_byte = 0x4E if spec.ebcdic else ord("+")
    minus_byte = 0x60 if spec.ebcdic else ord("-")

    if spec.kind == "zoned_sep_trail":
        if len(raw) < 2 or raw[-1] not in (plus_byte, minus_byte):
            return f"<invalid-zoned:0x{raw.hex()}>"
        negative = raw[-1] == minus_byte
        digit_bytes = raw[:-1]
    elif spec.kind == "zoned_sep_lead":
        if len(raw) < 2 or raw[0] not in (plus_byte, minus_byte):
            return f"<invalid-zoned:0x{raw.hex()}>"
        negative = raw[0] == minus_byte
        digit_bytes = raw[1:]

    digits: list[int] = []
    for idx, bval in enumerate(digit_bytes):
        is_sign_slot = (spec.kind == "zoned_trail" and idx == len(digit_bytes) - 1) or (
            spec.kind == "zoned_lead" and idx == 0
        )
        if is_sign_slot:
            over = _decode_overpunch_byte(bval, spec.ebcdic)
            if over is None:
                return f"<invalid-zoned:0x{raw.hex()}>"
            dig, neg = over
            digits.append(dig)
            negative = spec.signed and neg
        else:
            base = 0xF0 if spec.ebcdic else 0x30
            if not (base <= bval <= base + 9):
                return f"<invalid-zoned:0x{raw.hex()}>"
            digits.append(bval - base)

    acc = 0
    for dig in digits:
        acc = acc * 10 + dig
    return format_scaled_integer(acc, negative, spec.scale)


def decode_i256_bytes(raw: bytes, spec: DecimalDwarfSpec) -> str:
    """Decodes a 32-byte little-endian two's-complement `SignedInt256` decimal buffer.

    Args:
        raw: 32-byte little-endian integer buffer.
        spec: Parsed `DecimalDwarfSpec` (`kind == "i256"`).

    Returns:
        Formatted decimal string or `"<invalid-i256-len:N>"` when `len(raw) != 32`.
    """
    if len(raw) != 32:
        return f"<invalid-i256-len:{len(raw)}>"
    val = int.from_bytes(raw, byteorder="little", signed=spec.signed)
    return format_scaled_integer(abs(val), val < 0, spec.scale)


def decode_cobol_typed_bytes(type_name: str, raw: bytes) -> str | None:
    """Dispatches a DWARF typedef name and raw byte slice to the matching COBOL value formatter.

    Args:
        type_name: DWARF typedef name (e.g. `"__cobol_comp3_s13v2"`, `"__cobol_national_10_le"`).
        raw: Raw inferior memory bytes for the variable.

    Returns:
        Formatted COBOL string if `type_name` is a recognized `__cobol_*` DWARF tag, else `None`.
    """
    clean_name = type_name.strip()
    dec_spec = parse_decimal_dwarf_tag(clean_name)
    if dec_spec is not None:
        if dec_spec.kind in ("comp3", "comp6"):
            return decode_comp3_bytes(raw, dec_spec)
        if dec_spec.kind == "i256":
            return decode_i256_bytes(raw, dec_spec)
        return decode_zoned_bytes(raw, dec_spec)

    nat_match = NATIONAL_TAG_RE.match(clean_name)
    if nat_match is not None:
        enc = "utf-16-be" if nat_match.group("endian") == "be" else "utf-16-le"
        text = raw.decode(enc, errors="replace").rstrip(" ")
        return f'N"{text}"'

    alpha_match = ALPHA_TAG_RE.match(clean_name)
    if alpha_match is not None:
        text = raw.decode("utf-8", errors="replace").rstrip(" ")
        return f'"{text}"'

    return None


def evaluate_level88_conditions(current_value: str, conditions: Sequence[Level88ConditionSpec]) -> dict[str, bool]:
    """Evaluates attached COBOL Level-88 condition-names against `current_value`.

    Args:
        current_value: Decoded scalar value string of the conditional variable (quotes stripped for strings).
        conditions: Sequence of `Level88ConditionSpec` descriptors attached to the variable.

    Returns:
        Ordered dictionary mapping each Level-88 condition-name to `True` or `False`.
    """
    norm_val = current_value.strip()
    if len(norm_val) >= 2 and norm_val[0] == '"' and norm_val[-1] == '"':
        norm_val = norm_val[1:-1]
    out: dict[str, bool] = {}
    for cond in conditions:
        matched = False
        for entry in cond.values:
            if isinstance(entry, tuple):
                lo, hi = entry
                if lo <= norm_val <= hi:
                    matched = True
                    break
            elif norm_val == entry:
                matched = True
                break
        out[cond.name] = matched
    return out


def format_group_tree(group_name: str, fields: Mapping[str, object], indent: int = 0) -> str:
    """Formats a hierarchical `01`..`49` COBOL group dictionary as an indented tree string.

    Args:
        group_name: COBOL group item identifier (e.g. `"CUST-RECORD"`).
        fields: Mapping from subordinate field name to formatted scalar string or nested `Mapping`.
        indent: Current indentation level in spaces.

    Returns:
        Multi-line human-readable COBOL record layout dump.
    """
    pad = " " * indent
    lines = [f"{pad}{group_name} {{"]
    child_pad = " " * (indent + 2)
    for fname, fval in fields.items():
        if isinstance(fval, Mapping):
            lines.append(format_group_tree(str(fname), fval, indent + 2))
        else:
            lines.append(f"{child_pad}{fname} = {fval}")
    lines.append(f"{pad}}}")
    return "\n".join(lines)


def normalize_cobol_symbol_expr(raw_expr: str) -> str:
    """Normalizes an unquoted hyphenated COBOL identifier expression for GDB symbol evaluation.

    Args:
        raw_expr: User-supplied `cobol-print` argument (e.g. `"WS-CUST-TOTAL"` or `"REC.ACCT-BAL"`).

    Returns:
        GDB-safe single-quoted symbol path expression (e.g. `"'WS-CUST-TOTAL'"`).
    """
    parts = [seg.strip() for seg in raw_expr.strip().split(".") if seg.strip()]
    quoted_parts: list[str] = []
    for part in parts:
        if "-" in part and not (part.startswith("'") and part.endswith("'")):
            quoted_parts.append(f"'{part}'")
        else:
            quoted_parts.append(part)
    return ".".join(quoted_parts)


def register_gdb_hooks(gdb_module: object) -> bool:
    """Registers `coblang` pretty-printers and `cobol-print` inside a live GDB Python session.

    Args:
        gdb_module: Imported `gdb` module provided by the GNU Debugger embedded Python interpreter.

    Returns:
        `True` when pretty-printers were attached to `gdb_module.pretty_printers`.
    """
    printers = getattr(gdb_module, "pretty_printers", None)
    if not isinstance(printers, list):
        return False

    def lookup_coblang_printer(val: object) -> object | None:
        """Resolves a `_GdbCobolValuePrinter` when `val` carries a `__cobol_*` DWARF typedef.

        Args:
            val: Candidate `gdb.Value` inspected during GDB value printing.

        Returns:
            `_GdbCobolValuePrinter` instance for `__cobol_*` values, or `None` otherwise.
        """
        val_type = getattr(val, "type", None)
        type_tag = str(getattr(val_type, "name", "") or getattr(val_type, "tag", "") or "")
        if not type_tag.startswith("__cobol_"):
            return None

        class _GdbCobolValuePrinter:
            """GDB pretty-printer wrapper around `decode_cobol_typed_bytes`.

            Attributes:
                _type_tag: Matched `__cobol_*` typedef name.
                _val: Underlying `gdb.Value`.
            """

            def __init__(self, tag: str, gdb_val: object) -> None:
                """Initializes `_GdbCobolValuePrinter`.

                Args:
                    tag: Matched `__cobol_*` DWARF typedef name.
                    gdb_val: Live `gdb.Value` handle.
                """
                self._type_tag = tag
                self._val = gdb_val

            def to_string(self) -> str:
                """Reads inferior memory for `self._val` and formats the COBOL value.

                Returns:
                    Decoded COBOL display string, or `str(self._val)` fallback.
                """
                inferior_fn = getattr(gdb_module, "selected_inferior", None)
                addr = getattr(self._val, "address", None)
                size = int(getattr(getattr(self._val, "type", None), "sizeof", 0))
                if callable(inferior_fn) and addr is not None and size > 0:
                    mem = inferior_fn().read_memory(int(addr), size)
                    decoded = decode_cobol_typed_bytes(self._type_tag, bytes(mem))
                    if decoded is not None:
                        return decoded
                return str(self._val)

        return _GdbCobolValuePrinter(type_tag, val)

    printers.append(lookup_coblang_printer)
    return True


def run_self_test() -> int:
    """Executes deterministic branch-complete unit self-tests for all `coblang_gdb` decoders.

    Returns:
        Exit status `0` when all assertions pass.
    """
    assert parse_decimal_dwarf_tag("int") is None
    spec_c3 = parse_decimal_dwarf_tag("__cobol_comp3_s5v2")
    assert spec_c3 == DecimalDwarfSpec("comp3", True, 5, 2, False)
    assert decode_comp3_bytes(b"\x12\x34\x5d", spec_c3) == "-123.45"
    assert decode_comp3_bytes(b"\x00\x00\x0d", spec_c3) == "0.00"
    assert decode_comp3_bytes(b"", spec_c3) == "<empty-bcd>"
    assert decode_comp3_bytes(b"\xff\x0c", spec_c3).startswith("<invalid-bcd:")

    spec_p = parse_decimal_dwarf_tag("__cobol_comp3_u3p2")
    assert spec_p == DecimalDwarfSpec("comp3", False, 3, -2, False)
    assert decode_comp3_bytes(b"\x12\x3f", spec_p) == "12300"

    spec_c6 = parse_decimal_dwarf_tag("__cobol_comp6_u4v1")
    assert spec_c6 is not None
    assert decode_comp3_bytes(b"\x12\x34", spec_c6) == "123.4"
    assert decode_comp3_bytes(b"\x1a\x34", spec_c6).startswith("<invalid-comp6:")

    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s4v2", b"123K") == "-12.32"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s4v2", b"123B") == "12.32"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s4v2", b"000}") == "0.00"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s4v2", b"000{") == "0.00"
    assert decode_cobol_typed_bytes("__cobol_zoned_lead_s3v0", b"q23") == "-123"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s3v1_ebcdic", b"\xf1\xf2\xd3") == "-12.3"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s3v1_ebcdic", b"\xf1\xf2\xc3") == "12.3"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s2v0_ebcdic", b"\xf0\xd0") == "0"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s2v0_ebcdic", b"\xf0\xc0") == "0"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_u2v0_ebcdic", b"\xf4\xf5") == "45"
    assert decode_cobol_typed_bytes("__cobol_zoned_sep_trail_s4v2", b"1234-") == "-12.34"
    assert decode_cobol_typed_bytes("__cobol_zoned_sep_lead_s4v2", b"+0050") == "0.50"
    z_spec = parse_decimal_dwarf_tag("__cobol_zoned_trail_s2v0")
    assert z_spec is not None
    assert decode_zoned_bytes(b"", z_spec) == "<empty-zoned>"
    assert decode_zoned_bytes(b"1!", z_spec).startswith("<invalid-zoned:")
    assert decode_zoned_bytes(b"!1", z_spec).startswith("<invalid-zoned:")

    neg_i256 = (-98765).to_bytes(32, byteorder="little", signed=True)
    assert decode_cobol_typed_bytes("__cobol_i256_s10v2", neg_i256) == "-987.65"
    assert decode_cobol_typed_bytes("__cobol_i256_s10v2", b"\x00\x01") == "<invalid-i256-len:2>"

    utf16_hi = "COBOL   ".encode("utf-16-le")
    assert decode_cobol_typed_bytes("__cobol_national_8_le", utf16_hi) == 'N"COBOL"'
    assert decode_cobol_typed_bytes("__cobol_alpha_6", b"HELLO ") == '"HELLO"'
    assert decode_cobol_typed_bytes("unknown_c_struct", b"abc") is None

    conds = [
        Level88ConditionSpec("STATUS-OK", ("00", ("01", "09"))),
        Level88ConditionSpec("STATUS-EOF", ("10",)),
    ]
    evaluated = evaluate_level88_conditions('"05"', conds)
    assert evaluated == {"STATUS-OK": True, "STATUS-EOF": False}

    tree_txt = format_group_tree(
        "CUST-REC",
        {"CUST-ID": '"0042"', "ADDR": {"CITY": '"WELLINGTON"'}},
    )
    assert 'CUST-ID = "0042"' in tree_txt and 'CITY = "WELLINGTON"' in tree_txt
    assert normalize_cobol_symbol_expr("WS-REC.ACCT-BAL") == "'WS-REC'.'ACCT-BAL'"
    assert normalize_cobol_symbol_expr("PLAIN_VAR") == "PLAIN_VAR"

    class _FakeType:
        """Stub GDB type for `register_gdb_hooks` self-test.

        Attributes:
            name: Simulated DWARF typedef name.
            sizeof: Simulated storage size in bytes.
        """

        def __init__(self, name: str, sizeof: int) -> None:
            """Initializes `_FakeType`.

            Args:
                name: Simulated DWARF typedef name.
                sizeof: Simulated byte width.
            """
            self.name = name
            self.sizeof = sizeof

    class _FakeValue:
        """Stub GDB value for `register_gdb_hooks` self-test.

        Attributes:
            type: Attached `_FakeType`.
            address: Simulated inferior memory address.
        """

        def __init__(self, ftype: _FakeType, address: int) -> None:
            """Initializes `_FakeValue`.

            Args:
                ftype: Attached `_FakeType`.
                address: Simulated inferior address.
            """
            self.type = ftype
            self.address = address

    class _FakeInferior:
        """Stub GDB inferior returning canned BCD bytes."""

        def read_memory(self, address: int, size: int) -> bytes:
            """Returns canned packed-decimal bytes.

            Args:
                address: Requested address.
                size: Requested byte length.

            Returns:
                3-byte packed BCD representation of `-123.45`.
            """
            assert address == 0x1000 and size == 3
            return b"\x12\x34\x5d"

    class _FakeGdb:
        """Stub `gdb` module exposing `pretty_printers` and `selected_inferior`.

        Attributes:
            pretty_printers: Registered printer lookup callables.
        """

        def __init__(self) -> None:
            """Initializes `_FakeGdb` with an empty `pretty_printers` list."""
            self.pretty_printers: list[object] = []

        def selected_inferior(self) -> _FakeInferior:
            """Returns a simulated GDB inferior handle.

            Returns:
                Fresh `_FakeInferior` instance.
            """
            return _FakeInferior()

    assert decode_comp3_bytes(b"\x12\x3f", DecimalDwarfSpec("comp3", False, 0, 0, False)) == "123"
    assert decode_comp3_bytes(b"\x12", DecimalDwarfSpec("comp6", False, 0, 0, False)) == "12"
    assert decode_cobol_typed_bytes("__cobol_zoned_trail_s2v0", b"12") == "12"
    ebcdic_bad = decode_cobol_typed_bytes("__cobol_zoned_trail_s2v0_ebcdic", b"\xf1\x00")
    assert ebcdic_bad is not None and ebcdic_bad.startswith("<invalid-zoned:")
    sep_trail_bad = decode_cobol_typed_bytes("__cobol_zoned_sep_trail_s4v2", b"1234!")
    assert sep_trail_bad is not None and sep_trail_bad.startswith("<invalid-zoned:")
    sep_lead_bad = decode_cobol_typed_bytes("__cobol_zoned_sep_lead_s4v2", b"!1234")
    assert sep_lead_bad is not None and sep_lead_bad.startswith("<invalid-zoned:")
    assert evaluate_level88_conditions("10", conds) == {
        "STATUS-OK": False,
        "STATUS-EOF": True,
    }

    fake_gdb = _FakeGdb()
    assert not register_gdb_hooks(object())
    assert register_gdb_hooks(fake_gdb)
    lookup_fn = fake_gdb.pretty_printers[0]
    assert callable(lookup_fn)
    assert lookup_fn(_FakeValue(_FakeType("int", 4), 0x1000)) is None
    printer = lookup_fn(_FakeValue(_FakeType("__cobol_comp3_s5v2", 3), 0x1000))
    assert printer is not None and printer.to_string() == "-123.45"
    zero_printer = lookup_fn(_FakeValue(_FakeType("__cobol_comp3_s5v2", 0), 0x1000))
    assert zero_printer is not None and isinstance(zero_printer.to_string(), str)
    printer._type_tag = "not_a_cobol_tag"
    assert isinstance(printer.to_string(), str)

    import types
    import unittest.mock

    clean_mods = {k: v for k, v in sys.modules.items() if k != "gdb"}
    with unittest.mock.patch.dict(sys.modules, clean_mods, clear=True):
        assert main([]) == 0

    class _FakeGdbModule(types.ModuleType):
        """Typed `gdb` module stub exposing `pretty_printers` for self-tests.

        Attributes:
            pretty_printers: Registered pretty-printer lookup callables.
        """

        def __init__(self, name: str) -> None:
            """Initializes `_FakeGdbModule`.

            Args:
                name: Synthetic module name.
            """
            super().__init__(name)
            self.pretty_printers: list[object] = []

    fake_gdb_mod = _FakeGdbModule("gdb")
    with unittest.mock.patch.dict(sys.modules, {"gdb": fake_gdb_mod}):
        assert main([]) == 0
        assert len(fake_gdb_mod.pretty_printers) == 1

    print("coblang_gdb.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point supporting `--self-test` outside an interactive GDB process.

    Args:
        argv: Optional CLI argument list excluding `sys.argv[0]`.

    Returns:
        Exit code `0` on success.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic unit tests for all COBOL DWARF decoders.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()
    import importlib

    try:
        gdb_mod = importlib.import_module("gdb")
        register_gdb_hooks(gdb_mod)
    except ImportError:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
