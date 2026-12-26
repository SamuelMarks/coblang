# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""WebAssembly core/component extraction, `.profraw` `__llvm_prf_names` synthesis, and `rustc` wrapper."""

from __future__ import annotations

import struct
import subprocess
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Final, Protocol

WASM_TARGETS: Final[tuple[str, ...]] = (
    "wasm32-wasip1",
    "wasm32-wasip2",
    "wasm32-unknown-unknown",
    "wasm64-unknown-unknown",
)

INSTRUMENTED_CRATES: Final[frozenset[str]] = frozenset(
    {
        "coblang_common",
        "coblang_fileio",
        "coblang_sort",
        "coblang_dynload",
        "coblang_rt",
    }
)

TRACKED_PREFIXES: Final[tuple[str, ...]] = (
    "src/",
    "crates/coblang-fileio/src/",
    "crates/coblang-sort/src/",
    "crates/coblang-dynload/src/",
    "crates/coblang-dynload/build.rs",
    "crates/coblang-rt-abi/src/",
    "crates/coblang-rt-abi/build.rs",
    "crates/coblang-rt-abi/examples/",
)

RUNTIME_PACKAGES: Final[tuple[str, ...]] = (
    "coblang-common",
    "coblang-fileio",
    "coblang-sort",
    "coblang-dynload",
    "coblang-rt-abi",
)

REPO_ROOT: Final[Path] = Path(__file__).resolve().parent.parent.parent
CoordKey = tuple[int, int, int, int]


@dataclass(frozen=True)
class ToolchainPaths:
    """Resolved host paths required to build, run, and export WebAssembly coverage.

    Attributes:
        repo_root: Repository root directory.
        wasmtime: Executable path to ``wasmtime``.
        llvm_profdata: Executable path to nightly ``llvm-profdata``.
        llvm_cov: Executable path to nightly ``llvm-cov``.
        wasip2_lib_dir: Directory containing ``wasm32-wasip2`` sysroot libraries.
        wasip1_adapter: Path to ``wasi_snapshot_preview1.command.wasm`` component adapter.
    """

    repo_root: Path
    wasmtime: Path
    llvm_profdata: Path
    llvm_cov: Path
    wasip2_lib_dir: Path
    wasip1_adapter: Path


@dataclass(frozen=True)
class CommandOutcome:
    """Captured result of a subprocess execution.

    Attributes:
        returncode: Process exit code.
        stdout: Raw stdout bytes.
        stderr: Raw stderr bytes.
    """

    returncode: int
    stdout: bytes
    stderr: bytes


class CommandRunner(Protocol):
    """Callable protocol for subprocess command execution."""

    def __call__(
        self,
        cmd: Sequence[str],
        env: Mapping[str, str],
        cwd: Path | None,
        stdin_bytes: bytes | None,
        /,
    ) -> CommandOutcome:
        """Executes ``cmd`` and returns a ``CommandOutcome``.

        Args:
            cmd: Command argument sequence.
            env: Process environment mapping.
            cwd: Optional working directory.
            stdin_bytes: Optional bytes piped to standard input.

        Returns:
            Captured ``CommandOutcome``.
        """


def default_command_runner(
    cmd: Sequence[str],
    env: Mapping[str, str],
    cwd: Path | None,
    stdin_bytes: bytes | None,
) -> CommandOutcome:
    """Executes ``cmd`` as a child process and returns its captured output.

    Args:
        cmd: Argument vector starting with executable path or name.
        env: Complete environment mapping for the child process.
        cwd: Optional working directory for the child process.
        stdin_bytes: Optional bytes piped to child ``stdin``.

    Returns:
        Captured ``CommandOutcome`` with exit status, ``stdout``, and ``stderr``.
    """
    proc = subprocess.run(
        list(cmd),
        env=dict(env),
        cwd=str(cwd) if cwd is not None else None,
        input=stdin_bytes,
        capture_output=True,
        check=False,
    )
    return CommandOutcome(
        returncode=proc.returncode,
        stdout=proc.stdout,
        stderr=proc.stderr,
    )


def encode_uleb128(value: int) -> bytes:
    """Encodes a non-negative integer as unsigned LEB128 bytes.

    Args:
        value: Non-negative integer to encode.

    Returns:
        Unsigned LEB128 byte sequence.

    Raises:
        ValueError: If ``value`` is negative.
    """
    if value < 0:
        msg = f"ULEB128 value must be non-negative, got {value}"
        raise ValueError(msg)
    out = bytearray()
    rem = value
    while True:
        byte = rem & 0x7F
        rem >>= 7
        if rem != 0:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def decode_uleb128(data: bytes, offset: int) -> tuple[int, int]:
    """Decodes an unsigned LEB128 integer starting at ``offset`` in ``data``.

    Args:
        data: Source byte buffer.
        offset: Starting byte index inside ``data``.

    Returns:
        Tuple ``(decoded_value, next_offset)``.

    Raises:
        ValueError: If ``data`` ends mid-ULEB128 sequence.
    """
    result = 0
    shift = 0
    pos = offset
    while pos < len(data):
        byte = data[pos]
        pos += 1
        result |= (byte & 0x7F) << shift
        if (byte & 0x80) == 0:
            return result, pos
        shift += 7
    msg = "Truncated ULEB128 integer in WebAssembly binary"
    raise ValueError(msg)


def extract_core_wasm_module(wasm_bytes: bytes) -> bytes:
    """Extracts the instrumented core WebAssembly module from a raw module or WASI P2 component.

    Args:
        wasm_bytes: Raw ``.wasm`` file bytes (core module ``\\0asm\\x01...`` or component ``\\0asm\\x0d...``).

    Returns:
        Core WebAssembly module bytes containing ``__llvm_covmap``.

    Raises:
        ValueError: If ``wasm_bytes`` is neither a valid core module nor a component with ``__llvm_covmap``.
    """
    if wasm_bytes.startswith(b"\x00asm\x01\x00\x00\x00"):
        return wasm_bytes
    if not wasm_bytes.startswith(b"\x00asm\x0d\x00\x01\x00"):
        msg = "Unrecognized WebAssembly magic/version header"
        raise ValueError(msg)
    pos = 8
    fallback_core: bytes | None = None
    while pos < len(wasm_bytes):
        sec_id = wasm_bytes[pos]
        sec_len, payload_start = decode_uleb128(wasm_bytes, pos + 1)
        payload_end = payload_start + sec_len
        if payload_end > len(wasm_bytes):
            msg = "Truncated component section in WASI P2 binary"
            raise ValueError(msg)
        payload = wasm_bytes[payload_start:payload_end]
        if sec_id == 1 and payload.startswith(b"\x00asm\x01\x00\x00\x00"):
            if b"__llvm_covmap" in payload:
                return payload
            fallback_core = fallback_core or payload
        pos = payload_end
    if fallback_core is not None:
        return fallback_core
    msg = "No core WebAssembly module section found inside WASI P2 component"
    raise ValueError(msg)


def extract_profraw_names(profraw_bytes: bytes) -> bytes:
    """Extracts the ``__llvm_prf_names`` payload from a v10/v11 ``.profraw`` buffer.

    Args:
        profraw_bytes: Raw ``.profraw`` bytes serialized by ``wasm_guest_cov_runner``.

    Returns:
        Unpadded ``__llvm_prf_names`` byte slice.

    Raises:
        ValueError: If ``profraw_bytes`` has an invalid header or out-of-range ``names_size``.
    """
    if len(profraw_bytes) < 128:
        msg = f".profraw buffer too small ({len(profraw_bytes)} bytes)"
        raise ValueError(msg)
    magic, version = struct.unpack_from("<QQ", profraw_bytes, 0)
    if magic not in (0xFF6C_7072_6F66_5281, 0xFF6C_7072_6F66_7281):
        msg = f"Invalid .profraw magic: 0x{magic:016x}"
        raise ValueError(msg)
    base_ver = version & 0xFFFF_FFFF
    names_word_idx = 12 if base_ver >= 11 else 9
    names_size = int(struct.unpack_from("<Q", profraw_bytes, names_word_idx * 8)[0])
    names_pad = (8 - (names_size % 8)) % 8
    total_tail = names_size + names_pad
    if names_size == 0 or total_tail > len(profraw_bytes):
        msg = f"Invalid names_size ({names_size}) in .profraw"
        raise ValueError(msg)
    start = len(profraw_bytes) - total_tail
    end = len(profraw_bytes) - names_pad
    return profraw_bytes[start:end]


def append_prf_names_custom_section(wasm_bytes: bytes, names_bytes: bytes) -> bytes:
    """Appends a ``__llvm_prf_names`` custom section to a core WebAssembly module.

    Args:
        wasm_bytes: Core module or WASI P2 component bytes.
        names_bytes: Raw ``__llvm_prf_names`` payload extracted from ``.profraw``.

    Returns:
        Core WebAssembly module bytes with ``__llvm_prf_names`` custom section appended.
    """
    core_wasm = extract_core_wasm_module(wasm_bytes)
    sec_name = b"__llvm_prf_names"
    sec_body = encode_uleb128(len(sec_name)) + sec_name + names_bytes
    custom_sec = b"\x00" + encode_uleb128(len(sec_body)) + sec_body
    return core_wasm + custom_sec


def _filter_coblang_rt_crate_types(raw_types: str) -> list[str]:
    """Filters ``cdylib`` and ``staticlib`` out of a comma-separated ``--crate-type`` value.

    Args:
        raw_types: Comma-separated crate type argument passed to ``rustc``.

    Returns:
        Remaining crate types (defaulting to ``["rlib"]`` if all entries were filtered).
    """
    kept = [t for t in raw_types.split(",") if t and t not in ("cdylib", "staticlib")]
    return kept if kept else ["rlib"]


def compute_wrapped_rustc_cmd(argv: Sequence[str]) -> list[str]:
    """Computes the wrapped ``rustc`` command line for ``RUSTC_WORKSPACE_WRAPPER``.

    Appends ``-C instrument-coverage -Z coverage-options=branch -Z no-profiler-runtime``
    only when compiling one of the five workspace runtime library crates for a ``wasm*``
    target, and strips ``cdylib``/``staticlib`` from ``coblang_rt`` so example linking
    succeeds cleanly.

    Args:
        argv: Arguments passed by Cargo after the wrapper path (``[rustc_bin, ...]``).

    Returns:
        Transformed command list ready to execute.

    Raises:
        ValueError: If ``argv`` is empty.
    """
    if not argv:
        msg = "RUSTC_WORKSPACE_WRAPPER expected at least rustc executable path"
        raise ValueError(msg)
    rustc_bin = argv[0]
    args = list(argv[1:])
    target = ""
    crate_name = ""
    is_print = False
    idx = 0
    while idx < len(args):
        tok = args[idx]
        if tok == "--print" or tok.startswith("--print="):
            is_print = True
        elif tok == "--target" and idx + 1 < len(args):
            target = args[idx + 1]
        elif tok.startswith("--target="):
            target = tok.split("=", 1)[1]
        elif tok == "--crate-name" and idx + 1 < len(args):
            crate_name = args[idx + 1]
        elif tok.startswith("--crate-name="):
            crate_name = tok.split("=", 1)[1]
        idx += 1

    if not target.startswith("wasm") or is_print:
        return [rustc_bin, *args]

    filtered: list[str] = [rustc_bin]
    i = 0
    while i < len(args):
        tok = args[i]
        if crate_name == "coblang_rt" and tok == "--crate-type" and i + 1 < len(args):
            for ct in _filter_coblang_rt_crate_types(args[i + 1]):
                filtered.extend(["--crate-type", ct])
            i += 2
            continue
        if crate_name == "coblang_rt" and tok.startswith("--crate-type="):
            raw_ct = tok.split("=", 1)[1]
            for ct in _filter_coblang_rt_crate_types(raw_ct):
                filtered.append(f"--crate-type={ct}")
            i += 1
            continue
        filtered.append(tok)
        i += 1

    if crate_name in INSTRUMENTED_CRATES:
        filtered.extend(
            [
                "-C",
                "opt-level=0",
                "-C",
                "instrument-coverage",
                "-Z",
                "coverage-options=branch",
                "-Z",
                "no-profiler-runtime",
            ]
        )
    return filtered
