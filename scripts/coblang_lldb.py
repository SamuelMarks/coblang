#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Clean-room LLDB type summary providers for `coblang -g` DWARF & CodeView/PDB binaries.

Usage inside `lldb`:
    command script import /path/to/coblang_lldb.py

Automatically attaches regex summary formatters for `__cobol_*` DWARF/CodeView typedefs
(`COMP-3`, `COMP-6`, signed/unsigned/separate-sign zoned `USAGE DISPLAY`, `SignedInt256`,
`USAGE NATIONAL` `UTF-16`, and fixed `PIC X`/`PIC U` character fields).
"""

from __future__ import annotations

import argparse
import pathlib
import sys
from collections.abc import Sequence


def _ensure_scripts_dir_on_path(path_entries: list[str], scripts_dir: str) -> None:
    """Prepends `scripts_dir` to `path_entries` when not already present.

    Args:
        path_entries: Mutable `sys.path`-style directory list.
        scripts_dir: Directory containing `coblang_gdb.py`.
    """
    if scripts_dir not in path_entries:
        path_entries.insert(0, scripts_dir)


_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent)
_ensure_scripts_dir_on_path(sys.path, _SCRIPTS_DIR)

import coblang_gdb


def coblang_lldb_summary_provider(
    valobj: object, internal_dict: dict[str, object]
) -> str:
    """Formats an `lldb.SBValue` whose DWARF typedef starts with `__cobol_`.

    Args:
        valobj: `lldb.SBValue` being summarized by LLDB (`GetTypeName()`, `GetByteSize()`, `GetData()`).
        internal_dict: LLDB per-session internal dictionary (unused).

    Returns:
        Decoded COBOL scalar summary string, or `"<unavailable>"` when memory cannot be read.
    """
    _ = internal_dict
    get_type_name = getattr(valobj, "GetTypeName", None)
    get_byte_size = getattr(valobj, "GetByteSize", None)
    get_data = getattr(valobj, "GetData", None)
    if not (callable(get_type_name) and callable(get_byte_size) and callable(get_data)):
        return "<unavailable>"

    type_name = str(get_type_name() or "").strip()
    byte_size = int(get_byte_size() or 0)
    if byte_size <= 0:
        return "<empty>"

    sb_data = get_data()
    uint8_attr = getattr(sb_data, "uint8", None)
    raw_bytes: bytes
    if uint8_attr is not None:
        raw_bytes = bytes(int(uint8_attr[i]) for i in range(byte_size))
    else:
        read_raw = getattr(sb_data, "ReadRawData", None)
        if not callable(read_raw):
            return "<unavailable>"
        raw_bytes = bytes(read_raw(0, byte_size))

    decoded = coblang_gdb.decode_cobol_typed_bytes(type_name, raw_bytes)
    return decoded if decoded is not None else f"0x{raw_bytes.hex()}"


def __lldb_init_module(debugger: object, internal_dict: dict[str, object]) -> None:
    """LLDB module initialization hook registering the `__cobol_.*` regex summary provider.

    Args:
        debugger: Active `lldb.SBDebugger` instance.
        internal_dict: LLDB per-session dictionary.
    """
    _ = internal_dict
    handle_cmd = getattr(debugger, "HandleCommand", None)
    if callable(handle_cmd):
        handle_cmd(
            'type summary add -x "^__cobol_.*" '
            "-F coblang_lldb.coblang_lldb_summary_provider -w coblang"
        )
        handle_cmd("type category enable coblang")


def run_self_test() -> int:
    """Executes deterministic branch-complete unit self-tests for LLDB summary formatting.

    Returns:
        Exit code `0` when all assertions pass.
    """

    class _FakeSbDataUint8:
        """Stub `lldb.SBData` exposing the `.uint8` sequence property.

        Attributes:
            uint8: Backing byte list.
        """

        def __init__(self, payload: bytes) -> None:
            """Initializes `_FakeSbDataUint8`.

            Args:
                payload: Simulated inferior memory bytes.
            """
            self.uint8 = list(payload)

    class _FakeSbDataRaw:
        """Stub `lldb.SBData` exposing `ReadRawData(offset, size)` without `.uint8`.

        Attributes:
            _payload: Backing byte slice.
        """

        def __init__(self, payload: bytes) -> None:
            """Initializes `_FakeSbDataRaw`.

            Args:
                payload: Simulated inferior memory bytes.
            """
            self._payload = payload

        def ReadRawData(self, offset: int, size: int) -> bytes:
            """Reads `size` bytes starting at `offset`.

            Args:
                offset: Starting byte offset.
                size: Byte count to read.

            Returns:
                Requested byte slice.
            """
            return self._payload[offset : offset + size]

    class _FakeSbValue:
        """Stub `lldb.SBValue` for `coblang_lldb_summary_provider` unit testing.

        Attributes:
            _type_name: DWARF typedef string.
            _size: Storage byte length.
            _data: Backing stub `SBData`.
        """

        def __init__(self, type_name: str, size: int, data: object) -> None:
            """Initializes `_FakeSbValue`.

            Args:
                type_name: Simulated DWARF typedef name.
                size: Simulated byte size.
                data: Simulated `SBData` object.
            """
            self._type_name = type_name
            self._size = size
            self._data = data

        def GetTypeName(self) -> str:
            """Returns the simulated DWARF typedef name.

            Returns:
                Stored `self._type_name` string.
            """
            return self._type_name

        def GetByteSize(self) -> int:
            """Returns the simulated byte size of the value.

            Returns:
                Stored `self._size` byte length.
            """
            return self._size

        def GetData(self) -> object:
            """Returns the simulated `SBData` payload handle.

            Returns:
                Stored `self._data` object.
            """
            return self._data

    class _FakeDebugger:
        """Stub `lldb.SBDebugger` capturing `HandleCommand` strings.

        Attributes:
            commands: Recorded LLDB command strings.
        """

        def __init__(self) -> None:
            """Initializes `_FakeDebugger`."""
            self.commands: list[str] = []

        def HandleCommand(self, cmd: str) -> None:
            """Appends `cmd` to `self.commands`.

            Args:
                cmd: LLDB CLI command string.
            """
            self.commands.append(cmd)

    assert coblang_lldb_summary_provider(object(), {}) == "<unavailable>"
    assert (
        coblang_lldb_summary_provider(
            _FakeSbValue("__cobol_comp3_s5v2", 0, object()), {}
        )
        == "<empty>"
    )
    assert (
        coblang_lldb_summary_provider(
            _FakeSbValue("__cobol_comp3_s5v2", 3, object()), {}
        )
        == "<unavailable>"
    )
    assert (
        coblang_lldb_summary_provider(
            _FakeSbValue("__cobol_comp3_s5v2", 3, _FakeSbDataUint8(b"\x04\x56\x7c")),
            {},
        )
        == "45.67"
    )
    assert (
        coblang_lldb_summary_provider(
            _FakeSbValue("__cobol_zoned_sep_trail_s4v2", 5, _FakeSbDataRaw(b"0925-")),
            {},
        )
        == "-9.25"
    )
    assert (
        coblang_lldb_summary_provider(
            _FakeSbValue("__cobol_unknown", 2, _FakeSbDataUint8(b"\xab\xcd")),
            {},
        )
        == "0xabcd"
    )

    dbg = _FakeDebugger()
    __lldb_init_module(dbg, {})
    assert len(dbg.commands) == 2
    assert "coblang_lldb_summary_provider" in dbg.commands[0]
    sample_paths: list[str] = []
    _ensure_scripts_dir_on_path(sample_paths, "/tmp/coblang-scripts")
    assert sample_paths == ["/tmp/coblang-scripts"]
    _ensure_scripts_dir_on_path(sample_paths, "/tmp/coblang-scripts")
    assert sample_paths == ["/tmp/coblang-scripts"]
    __lldb_init_module(object(), {})
    assert main([]) == 0
    print("coblang_lldb.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point supporting `--self-test`.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit code `0` on success.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic unit tests for LLDB COBOL summary providers.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()
    return 0


if __name__ == "__main__":
    sys.exit(main())
