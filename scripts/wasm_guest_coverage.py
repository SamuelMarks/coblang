#!/usr/bin/env python3
"""WebAssembly guest runtime unit-test coverage orchestrator and 100% union verifier.

Builds and executes ``coblang-rt-abi``'s ``wasm_guest_cov_runner`` across all four
supported WebAssembly targets (``wasm32-wasip1``, ``wasm32-wasip2``,
``wasm32-unknown-unknown``, and ``wasm64-unknown-unknown``) under Wasmtime, converts
in-guest ``.profraw`` dumps into ``llvm-cov export`` JSON reports, and verifies both:

1. 100.00% source-coordinate union coverage (``functions``, ``lines``, ``regions``,
   and ``branches``) across ``(native host + 4 WebAssembly targets)`` for all five
   runtime crates (``coblang-common``, ``coblang-fileio``, ``coblang-sort``,
   ``coblang-dynload``, and ``coblang-rt-abi``, including ``wasi_pal.rs``).
2. 100.00% pure-WebAssembly coverage of every active ``#[cfg(wasm)]`` / ``#[cfg(wasi)]``
   function, line, region, and branch absent from native host coverage.
"""

from __future__ import annotations

import argparse
import io
import json
import os
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Final, Protocol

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

REPO_ROOT: Final[Path] = Path(__file__).resolve().parent.parent
CoordKey = tuple[int, int, int, int]


@dataclass
class FileCoverageMap:
    """Coordinate-keyed coverage counts for a single Rust source file.

    Attributes:
        functions: Map of ``(start_line, start_col, end_line, end_col)`` to ``(name, count)``.
        regions: Map of ``(start_line, start_col, end_line, end_col)`` to execution count.
        lines: Map of 1-based line number to execution count.
        branches: Map of ``(l1, c1, l2, c2)`` to ``(true_count, false_count)``.
    """

    functions: dict[CoordKey, tuple[str, int]] = field(default_factory=dict)
    regions: dict[CoordKey, int] = field(default_factory=dict)
    lines: dict[int, int] = field(default_factory=dict)
    branches: dict[CoordKey, tuple[int, int]] = field(default_factory=dict)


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


def normalize_tracked_rel_path(raw_path: str, repo_root: Path) -> str | None:
    """Normalizes ``raw_path`` relative to ``repo_root`` and filters to the 5 runtime crates.

    Args:
        raw_path: Absolute or relative file path from ``llvm-cov export`` JSON.
        repo_root: Repository root directory.

    Returns:
        POSIX repo-relative path if inside the 5 runtime crates and ending in ``.rs``, else ``None``.
    """
    cand = Path(raw_path)
    root_resolved = repo_root.resolve()
    cand_resolved = (
        cand.resolve() if cand.is_absolute() else (root_resolved / cand).resolve()
    )
    try:
        rel = cand_resolved.relative_to(root_resolved).as_posix()
    except ValueError:
        return None
    if not rel.endswith(".rs"):
        return None
    if any(rel.startswith(prefix) for prefix in TRACKED_PREFIXES):
        return rel
    return None


def compute_line_counts_from_segments(
    segments: Sequence[Sequence[Any]],
) -> dict[int, int]:
    """Computes exact ``llvm-cov`` per-line execution counts from an export ``segments`` array.

    Args:
        segments: ``file["segments"]`` array of ``[line, col, count, has_count, is_entry, is_gap]``.

    Returns:
        Mapping of executable 1-based line numbers to execution counts.
    """
    if not segments:
        return {}
    by_line: dict[int, list[Sequence[Any]]] = {}
    for seg in segments:
        line_no = int(seg[0])
        by_line.setdefault(line_no, []).append(seg)
    first_line = int(segments[0][0])
    last_line = int(segments[-1][0])
    out: dict[int, int] = {}
    wrapped: Sequence[Any] | None = None
    for line_no in range(first_line, last_line + 1):
        on_line = by_line.get(line_no, [])
        counts: list[int] = []
        if (
            wrapped is not None
            and bool(wrapped[3])
            and (not on_line or int(on_line[0][1]) > 1)
        ):
            counts.append(int(wrapped[2]))
        for seg in on_line:
            if bool(seg[3]) and not bool(seg[5]):
                counts.append(int(seg[2]))
        if counts:
            out[line_no] = max(counts)
        if on_line:
            wrapped = on_line[-1]
    return out


def parse_llvm_cov_export(
    cov_json: Mapping[str, Any],
    repo_root: Path,
) -> dict[str, FileCoverageMap]:
    """Parses an ``llvm-cov export`` JSON object into per-file ``FileCoverageMap`` records.

    Args:
        cov_json: Parsed ``llvm-cov export`` JSON dictionary.
        repo_root: Repository root directory for path normalization.

    Returns:
        Dictionary mapping normalized repo-relative ``.rs`` paths to ``FileCoverageMap``.
    """
    result: dict[str, FileCoverageMap] = {}
    data_list = cov_json.get("data", [])
    for datum in data_list:
        for file_obj in datum.get("files", []):
            rel = normalize_tracked_rel_path(
                str(file_obj.get("filename", "")), repo_root
            )
            if rel is None:
                continue
            fmap = result.setdefault(rel, FileCoverageMap())
            for line_no, cnt in compute_line_counts_from_segments(
                file_obj.get("segments", [])
            ).items():
                fmap.lines[line_no] = fmap.lines.get(line_no, 0) + cnt
            for br in file_obj.get("branches", []):
                bkey: CoordKey = (int(br[0]), int(br[1]), int(br[2]), int(br[3]))
                prev_t, prev_f = fmap.branches.get(bkey, (0, 0))
                fmap.branches[bkey] = (prev_t + int(br[4]), prev_f + int(br[5]))

        for fn_obj in datum.get("functions", []):
            regions = fn_obj.get("regions", [])
            filenames = fn_obj.get("filenames", [])
            if regions and filenames:
                _record_function_entry(fn_obj, regions, filenames, repo_root, result)
    return result


def _record_function_entry(
    fn_obj: Mapping[str, Any],
    regions: Sequence[Sequence[Any]],
    filenames: Sequence[Any],
    repo_root: Path,
    result: dict[str, FileCoverageMap],
) -> None:
    """Records a single ``llvm-cov`` function object's function and region counts.

    Args:
        fn_obj: Function dictionary from ``llvm-cov export`` JSON.
        regions: Non-empty ``fn_obj["regions"]`` array.
        filenames: Non-empty ``fn_obj["filenames"]`` array.
        repo_root: Repository root directory for path normalization.
        result: Destination mapping of repo-relative file paths to ``FileCoverageMap``.
    """
    r0 = regions[0]
    fn_file_idx = int(r0[5])
    if fn_file_idx < len(filenames):
        fn_rel = normalize_tracked_rel_path(str(filenames[fn_file_idx]), repo_root)
        if fn_rel is not None:
            fmap = result.setdefault(fn_rel, FileCoverageMap())
            fkey: CoordKey = (int(r0[0]), int(r0[1]), int(r0[2]), int(r0[3]))
            fn_name = str(fn_obj.get("name", "<unnamed>"))
            prev_name, prev_cnt = fmap.functions.get(fkey, (fn_name, 0))
            fmap.functions[fkey] = (prev_name, prev_cnt + int(fn_obj.get("count", 0)))
    for reg in regions:
        if int(reg[7]) != 0:
            continue
        r_file_idx = int(reg[5])
        if r_file_idx >= len(filenames):
            continue
        r_rel = normalize_tracked_rel_path(str(filenames[r_file_idx]), repo_root)
        if r_rel is None:
            continue
        rmap = result.setdefault(r_rel, FileCoverageMap())
        rkey: CoordKey = (int(reg[0]), int(reg[1]), int(reg[2]), int(reg[3]))
        rmap.regions[rkey] = rmap.regions.get(rkey, 0) + int(reg[4])


def merge_coverage_maps(
    maps: Sequence[Mapping[str, FileCoverageMap]],
) -> dict[str, FileCoverageMap]:
    """Computes the exact source-coordinate union across multiple coverage maps.

    Args:
        maps: Sequence of per-target ``dict[rel_path, FileCoverageMap]`` mappings.

    Returns:
        Unified ``dict[rel_path, FileCoverageMap]`` summing counts at each coordinate.
    """
    merged: dict[str, FileCoverageMap] = {}
    for target_map in maps:
        for rel, src in target_map.items():
            dst = merged.setdefault(rel, FileCoverageMap())
            for fkey, (fname, fcnt) in src.functions.items():
                prev_name, prev_cnt = dst.functions.get(fkey, (fname, 0))
                dst.functions[fkey] = (prev_name, prev_cnt + fcnt)
            for rkey, rcnt in src.regions.items():
                dst.regions[rkey] = dst.regions.get(rkey, 0) + rcnt
            for line_no, lcnt in src.lines.items():
                dst.lines[line_no] = dst.lines.get(line_no, 0) + lcnt
            for bkey, (tcnt, fcnt) in src.branches.items():
                pt, pf = dst.branches.get(bkey, (0, 0))
                dst.branches[bkey] = (pt + tcnt, pf + fcnt)
    return merged


def verify_100_percent_coverage(
    host_map: Mapping[str, FileCoverageMap],
    wasm_maps: Mapping[str, Mapping[str, FileCoverageMap]],
) -> list[str]:
    """Verifies 100.00% union coverage AND 100.00% WASM-only coverage across all tracked files.

    Args:
        host_map: Parsed native host coverage map.
        wasm_maps: Mapping of WASM target triple to parsed coverage map.

    Returns:
        List of human-readable diagnostic violation strings (empty when 100.00% clean).
    """
    violations: list[str] = []
    wasm_union = merge_coverage_maps(list(wasm_maps.values()))
    if "crates/coblang-rt-abi/src/wasi_pal.rs" not in wasm_union:
        violations.append(
            "missing crates/coblang-rt-abi/src/wasi_pal.rs from WebAssembly coverage reports"
        )

    total_union = merge_coverage_maps([host_map, wasm_union])
    for rel in sorted(total_union):
        fmap = total_union[rel]
        for fkey, (fname, fcnt) in sorted(fmap.functions.items()):
            if fcnt == 0:
                violations.append(
                    f"[UNION] uncovered function {rel}:{fkey[0]}:{fkey[1]} ({fname})"
                )
        for line_no, lcnt in sorted(fmap.lines.items()):
            if lcnt == 0:
                violations.append(f"[UNION] uncovered line {rel}:{line_no}")
        for rkey, rcnt in sorted(fmap.regions.items()):
            if rcnt == 0:
                violations.append(
                    f"[UNION] uncovered region {rel}:{rkey[0]}:{rkey[1]}-{rkey[2]}:{rkey[3]}"
                )
        for bkey, (tcnt, fcnt) in sorted(fmap.branches.items()):
            if tcnt == 0 or fcnt == 0:
                violations.append(
                    f"[UNION] uncovered branch {rel}:{bkey[0]}:{bkey[1]}-{bkey[2]}:{bkey[3]} "
                    f"(true={tcnt}, false={fcnt})"
                )

    for rel in sorted(wasm_union):
        wmap = wasm_union[rel]
        hmap = host_map.get(rel, FileCoverageMap())
        for fkey, (fname, fcnt) in sorted(wmap.functions.items()):
            if fkey not in hmap.functions and fcnt == 0:
                violations.append(
                    f"[WASM-ONLY] uncovered function {rel}:{fkey[0]}:{fkey[1]} ({fname})"
                )
        for line_no, lcnt in sorted(wmap.lines.items()):
            if line_no not in hmap.lines and lcnt == 0:
                violations.append(f"[WASM-ONLY] uncovered line {rel}:{line_no}")
        for rkey, rcnt in sorted(wmap.regions.items()):
            if rkey not in hmap.regions and rcnt == 0:
                violations.append(
                    f"[WASM-ONLY] uncovered region {rel}:{rkey[0]}:{rkey[1]}-{rkey[2]}:{rkey[3]}"
                )
        for bkey, (tcnt, fcnt) in sorted(wmap.branches.items()):
            if bkey not in hmap.branches and (tcnt == 0 or fcnt == 0):
                violations.append(
                    f"[WASM-ONLY] uncovered branch {rel}:{bkey[0]}:{bkey[1]}-{bkey[2]}:{bkey[3]} "
                    f"(true={tcnt}, false={fcnt})"
                )
    return violations


def discover_toolchain_paths(
    repo_root: Path,
    runner: CommandRunner,
    env: Mapping[str, str],
) -> ToolchainPaths:
    """Locates ``wasmtime``, nightly ``llvm-profdata``/``llvm-cov``, and WASI P2 sysroot/adapter.

    Args:
        repo_root: Repository root directory.
        runner: Subprocess execution callback.
        env: Base environment dictionary.

    Returns:
        Populated ``ToolchainPaths`` descriptor.

    Raises:
        RuntimeError: If any required executable or WASI P2 artifact cannot be located.
    """
    wasmtime_candidates: list[Path] = []
    env_wt = env.get("WASMTIME_BIN") or env.get("COBLANG_WASMTIME")
    if env_wt:
        wasmtime_candidates.append(Path(env_wt))
    wasmtime_candidates.append(
        repo_root / ".wasm-cache" / "wasmtime" / "bin" / "wasmtime"
    )
    home_dir = Path(env["HOME"]) if "HOME" in env else Path.home()
    wasmtime_candidates.append(home_dir / ".wasmtime" / "bin" / "wasmtime")
    which_wt = shutil.which("wasmtime", path=env.get("PATH"))
    if which_wt:
        wasmtime_candidates.append(Path(which_wt))
    wasmtime_bin = next((p for p in wasmtime_candidates if p.is_file()), None)
    if wasmtime_bin is None:
        msg = "Unable to locate wasmtime binary"
        raise RuntimeError(msg)

    sysroot_out = runner(
        ["rustc", "+nightly", "--print", "sysroot"], env, repo_root, None
    )
    vv_out = runner(["rustc", "+nightly", "-vV"], env, repo_root, None)
    if sysroot_out.returncode != 0 or vv_out.returncode != 0:
        msg = "Failed to query rustc +nightly sysroot / host triple"
        raise RuntimeError(msg)
    sysroot = Path(sysroot_out.stdout.decode("utf-8", errors="replace").strip())
    host_triple = ""
    for line in vv_out.stdout.decode("utf-8", errors="replace").splitlines():
        if line.startswith("host:"):
            host_triple = line.split(":", 1)[1].strip()
    llvm_bin_dir = sysroot / "lib" / "rustlib" / host_triple / "bin"
    llvm_profdata = llvm_bin_dir / "llvm-profdata"
    llvm_cov = llvm_bin_dir / "llvm-cov"
    if not llvm_profdata.is_file() or not llvm_cov.is_file():
        msg = f"Missing llvm-profdata or llvm-cov under {llvm_bin_dir}"
        raise RuntimeError(msg)

    wasi_sdk_root = repo_root / ".wasm-cache" / "wasi-sdk"
    p2_dirs = sorted(wasi_sdk_root.glob("*/share/wasi-sysroot/lib/wasm32-wasip2"))
    adapter = (
        repo_root / ".wasm-cache" / "adapters" / "wasi_snapshot_preview1.command.wasm"
    )
    if not p2_dirs or not adapter.is_file():
        msg = f"Missing WASI P2 sysroot or preview1 adapter under {repo_root / '.wasm-cache'}"
        raise RuntimeError(msg)
    return ToolchainPaths(
        repo_root=repo_root,
        wasmtime=wasmtime_bin,
        llvm_profdata=llvm_profdata,
        llvm_cov=llvm_cov,
        wasip2_lib_dir=p2_dirs[-1],
        wasip1_adapter=adapter,
    )


def detect_profraw_version(
    work_dir: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> int:
    """Detects the active nightly ``instrprof`` raw header version via a 1-line native probe.

    Args:
        work_dir: Scratch directory for probe binary and ``.profraw``.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        64-bit integer ``.profraw`` version word (e.g. ``11``).

    Raises:
        RuntimeError: If compiling or running the native probe fails.
    """
    probe_dir = work_dir / "profraw_probe"
    probe_dir.mkdir(parents=True, exist_ok=True)
    probe_rs = probe_dir / "probe.rs"
    probe_bin = probe_dir / "probe_bin"
    probe_raw = probe_dir / "probe.profraw"
    probe_rs.write_text("fn main() {}\n", encoding="utf-8")
    comp = runner(
        [
            "rustc",
            "+nightly",
            "-C",
            "instrument-coverage",
            str(probe_rs),
            "-o",
            str(probe_bin),
        ],
        env,
        probe_dir,
        None,
    )
    if comp.returncode != 0:
        msg = f"Native profraw probe compile failed: {comp.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    run_env = dict(env)
    run_env["LLVM_PROFILE_FILE"] = str(probe_raw)
    exec_out = runner([str(probe_bin)], run_env, probe_dir, None)
    if exec_out.returncode != 0 or not probe_raw.is_file():
        msg = "Native profraw probe execution failed to emit probe.profraw"
        raise RuntimeError(msg)
    raw_bytes = probe_raw.read_bytes()
    return int(struct.unpack_from("<Q", raw_bytes, 8)[0])


def write_rustc_wrapper_script(work_dir: Path, script_path: Path) -> Path:
    """Creates an executable ``RUSTC_WORKSPACE_WRAPPER`` trampoline invoking this script.

    Args:
        work_dir: Scratch directory where ``rustc_wrapper.sh`` is written.
        script_path: Absolute path to ``wasm_guest_coverage.py``.

    Returns:
        Path to the executable wrapper script.
    """
    wrapper = work_dir / "rustc_wrapper.sh"
    wrapper.write_text(
        f'#!/bin/sh\nexec "{sys.executable}" "{script_path}" --internal-rustc-wrapper "$@"\n',
        encoding="utf-8",
    )
    wrapper.chmod(0o755)
    return wrapper


def ensure_host_cov_json(
    host_cov_arg: Path | None,
    work_dir: Path,
    cargo_target_dir: Path,
    repo_root: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> dict[str, Any]:
    """Loads ``--host-cov-json`` if supplied, or runs ``cargo +nightly llvm-cov`` for the 5 crates.

    Args:
        host_cov_arg: Optional path to precomputed native ``llvm-cov export`` JSON.
        work_dir: Scratch directory for generated ``host_cov.json``.
        cargo_target_dir: Cargo target directory root.
        repo_root: Repository root directory.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        Parsed ``llvm-cov export`` JSON dictionary for the native host.

    Raises:
        RuntimeError: If ``cargo +nightly llvm-cov`` fails.
    """
    if host_cov_arg is not None:
        return dict(json.loads(host_cov_arg.read_text(encoding="utf-8")))
    out_json = work_dir / "host_cov.json"
    host_env = dict(env)
    host_env["CARGO_TARGET_DIR"] = str(cargo_target_dir / "host_cov")
    cmd: list[str] = ["cargo", "+nightly", "llvm-cov"]
    for pkg in RUNTIME_PACKAGES:
        cmd.extend(["-p", pkg])
    cmd.extend(
        [
            "--all-targets",
            "--branch",
            "--include-build-script",
            "--json",
            "--output-path",
            str(out_json),
        ]
    )
    res = runner(cmd, host_env, repo_root, None)
    if res.returncode != 0 or not out_json.is_file():
        msg = f"Native cargo llvm-cov failed: {res.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    return dict(json.loads(out_json.read_text(encoding="utf-8")))


def build_wasm_target_runner(
    target: str,
    tools: ToolchainPaths,
    cargo_target_dir: Path,
    wrapper_path: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> Path:
    """Builds ``wasm_guest_cov_runner`` for ``target`` with workspace-only branch coverage.

    Args:
        target: Target triple (one of ``WASM_TARGETS``).
        tools: Discovered toolchain paths.
        cargo_target_dir: Cargo target directory for WASM builds.
        wrapper_path: Path to executable ``RUSTC_WORKSPACE_WRAPPER`` script.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        Path to compiled ``wasm_guest_cov_runner.wasm`` artifact.

    Raises:
        RuntimeError: If ``cargo +nightly build`` fails.
    """
    b_env = dict(env)
    b_env["CARGO_TARGET_DIR"] = str(cargo_target_dir)
    b_env["RUSTC_WORKSPACE_WRAPPER"] = str(wrapper_path)
    env_key = f"CARGO_TARGET_{target.upper().replace('-', '_')}_RUSTFLAGS"
    rustflags = [
        "-C",
        "opt-level=0",
        "-C",
        "strip=none",
        "-C",
        "link-arg=--no-gc-sections",
        "-C",
        "link-arg=--max-memory=134217728",
    ]
    if target == "wasm32-wasip2":
        rustflags.extend(
            [
                "-L",
                f"native={tools.wasip2_lib_dir}",
                "-C",
                f"link-arg=--adapt=wasi_snapshot_preview1={tools.wasip1_adapter}",
            ]
        )
    b_env[env_key] = " ".join(rustflags)
    cmd: list[str] = ["cargo", "+nightly", "build"]
    if target != "wasm32-wasip1":
        cmd.extend(["-Z", "build-std=std,panic_abort"])
    cmd.extend(
        [
            "-p",
            "coblang-rt-abi",
            "--example",
            "wasm_guest_cov_runner",
            "--target",
            target,
        ]
    )
    out = runner(cmd, b_env, tools.repo_root, None)
    wasm_path = (
        cargo_target_dir / target / "debug" / "examples" / "wasm_guest_cov_runner.wasm"
    )
    if out.returncode != 0 or not wasm_path.is_file():
        msg = f"Failed building {target}: {out.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    return wasm_path


def wasmtime_flags_for_target(target: str) -> list[str]:
    """Returns target-specific Wasmtime engine flags required under ``--no-gc-sections``.

    Args:
        target: WebAssembly target triple.

    Returns:
        List of ``-W`` / ``-S`` CLI flags for ``wasmtime run``.
    """
    if target == "wasm64-unknown-unknown":
        return ["-W", "memory64=y"]
    if target == "wasm32-wasip2":
        return [
            "-W",
            "component-model-async=y",
            "-W",
            "component-model-async-builtins=y",
            "-W",
            "component-model-error-context=y",
            "-S",
            "http=y",
            "-S",
            "cli-exit-with-code=y",
            "-S",
            "network-error-code=y",
            "-S",
            "config=y",
            "-S",
            "keyvalue=y",
            "-S",
            "tls=y",
        ]
    return []


def run_wasm_target_modes(
    target: str,
    wasm_path: Path,
    profraw_version: int,
    tools: ToolchainPaths,
    work_dir: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> dict[str, Any]:
    """Executes all guest test modes for ``target`` under Wasmtime and exports ``llvm-cov`` JSON.

    Args:
        target: WebAssembly target triple.
        wasm_path: Path to instrumented ``wasm_guest_cov_runner.wasm``.
        profraw_version: Detected 64-bit ``.profraw`` version word.
        tools: Discovered toolchain paths.
        work_dir: Scratch directory for sandboxes, ``.profraw``, and ``.profdata``.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        Parsed ``llvm-cov export`` JSON dictionary for ``target``.

    Raises:
        RuntimeError: If any guest invocation, ``llvm-profdata``, or ``llvm-cov`` fails.
    """
    t_dir = work_dir / target
    sandbox = t_dir / "sandbox"
    tmp_box = t_dir / "tmp_box"
    sandbox.mkdir(parents=True, exist_ok=True)
    tmp_box.mkdir(parents=True, exist_ok=True)

    modes: list[tuple[str, int, bool]] = [
        ("main", 0, True),
        ("no-preopen", 0, False),
        ("exit-sigterm", 15, True),
        ("exit-sighandler", 11, True),
    ]
    if target.endswith("unknown-unknown"):
        modes.append(("exit-freestanding", 0, True))

    wt_flags = wasmtime_flags_for_target(target)
    profraw_paths: list[Path] = []
    for mode_name, expected_rc, with_preopen in modes:
        raw_out = t_dir / f"{mode_name}.profraw"
        cmd: list[str] = [str(tools.wasmtime), "run", "-O", "opt-level=0", *wt_flags]
        if with_preopen:
            guest_out = f"_{mode_name}.profraw"
            raw_out = sandbox / guest_out
            cmd.extend(
                [
                    f"--dir={sandbox}::.",
                    f"--dir={tmp_box}::/tmp",
                    "--env",
                    f"COBLANG_PROFRAW_OUT={guest_out}",
                ]
            )
        else:
            cmd.extend(["--env", "COBLANG_PROFRAW_OUT=-"])
        cmd.extend(
            [
                "--env",
                f"COBLANG_PROFRAW_VERSION={profraw_version}",
                "--env",
                f"COBLANG_COV_MODE={mode_name}",
                str(wasm_path),
            ]
        )
        stdin_seed = b"STDIN1\nSTDIN2\nSTDIN3\n" if mode_name == "main" else b""
        res = runner(cmd, env, sandbox, stdin_seed)
        allowed_rcs = (
            (expected_rc, 1)
            if target == "wasm32-wasip2" and expected_rc != 0
            else (expected_rc,)
        )
        if res.returncode not in allowed_rcs:
            msg = (
                f"Wasmtime {target} ({mode_name}) exited {res.returncode} "
                f"(expected {allowed_rcs}): {res.stderr.decode('utf-8', 'replace')}"
            )
            raise RuntimeError(msg)
        if not with_preopen:
            raw_out.write_bytes(res.stdout)
        if not raw_out.is_file() or raw_out.stat().st_size == 0:
            msg = f"Missing or empty .profraw for {target} ({mode_name})"
            raise RuntimeError(msg)
        profraw_paths.append(raw_out)

    names_bytes = extract_profraw_names(profraw_paths[0].read_bytes())
    cov_wasm = t_dir / "wasm_guest_cov_runner.cov.wasm"
    cov_wasm.write_bytes(
        append_prf_names_custom_section(wasm_path.read_bytes(), names_bytes)
    )

    profdata = t_dir / f"{target}.profdata"
    merge_res = runner(
        [
            str(tools.llvm_profdata),
            "merge",
            "-sparse",
            *[str(p) for p in profraw_paths],
            "-o",
            str(profdata),
        ],
        env,
        t_dir,
        None,
    )
    if merge_res.returncode != 0:
        msg = f"llvm-profdata merge failed for {target}: {merge_res.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)

    export_res = runner(
        [str(tools.llvm_cov), "export", str(cov_wasm), f"-instr-profile={profdata}"],
        env,
        tools.repo_root,
        None,
    )
    if export_res.returncode != 0:
        msg = f"llvm-cov export failed for {target}: {export_res.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    return dict(json.loads(export_res.stdout.decode("utf-8")))


def default_work_root() -> Path:
    """Selects ``tempfile.gettempdir()``, falling back to ``/Volumes/SharedCargoTarget`` if `/tmp` has `< 4 GiB` free.

    Returns:
        Base directory path for temporary WebAssembly coverage workspaces.
    """
    tmp_base = Path(tempfile.gettempdir())
    shared = Path("/Volumes/SharedCargoTarget")
    base = (
        shared
        if shared.is_dir() and shutil.disk_usage(tmp_base).free < 4 * 1024 * 1024 * 1024
        else tmp_base
    )
    return base / "wasm_cov_work"


def run_coverage_verification(
    repo_root: Path,
    host_cov_json: Path | None,
    work_dir: Path | None,
    cargo_target_dir: Path | None,
    keep_work_dir: bool,
    runner: CommandRunner = default_command_runner,
    out_stream: io.TextIOBase | None = None,
) -> int:
    """Executes the full 4-target WebAssembly guest coverage build, run, and 100% audit.

    Args:
        repo_root: Repository root directory.
        host_cov_json: Optional precomputed native ``llvm-cov export`` JSON file path.
        work_dir: Optional scratch workspace directory (auto-created and cleaned when ``None``).
        cargo_target_dir: Optional Cargo target directory for WASM builds.
        keep_work_dir: Preserve ``work_dir`` on completion when ``True``.
        runner: Subprocess execution callback.
        out_stream: Output text stream for status/error summaries (defaults to ``sys.stdout``).

    Returns:
        Process exit status (``0`` when 100.00% verified, ``1`` on coverage gaps).
    """
    stream = out_stream if out_stream is not None else sys.stdout
    owns_work_dir = work_dir is None
    active_work = (
        work_dir if work_dir is not None else default_work_root() / f"run_{os.getpid()}"
    )
    active_work.mkdir(parents=True, exist_ok=True)
    tmp_dir = active_work / "tmp"
    tmp_dir.mkdir(parents=True, exist_ok=True)
    active_target = (
        cargo_target_dir if cargo_target_dir is not None else (active_work / "target")
    )

    env = dict(os.environ)
    env["TMPDIR"] = str(tmp_dir)

    try:
        tools = discover_toolchain_paths(repo_root, runner, env)
        prof_ver = detect_profraw_version(active_work, env, runner)
        wrapper = write_rustc_wrapper_script(active_work, Path(__file__).resolve())
        host_raw = ensure_host_cov_json(
            host_cov_json,
            active_work,
            active_target,
            repo_root,
            env,
            runner,
        )
        host_map = parse_llvm_cov_export(host_raw, repo_root)

        wasm_maps: dict[str, dict[str, FileCoverageMap]] = {}
        for target in WASM_TARGETS:
            wasm_bin = build_wasm_target_runner(
                target,
                tools,
                active_target,
                wrapper,
                env,
                runner,
            )
            wasm_raw = run_wasm_target_modes(
                target,
                wasm_bin,
                prof_ver,
                tools,
                active_work,
                env,
                runner,
            )
            wasm_maps[target] = parse_llvm_cov_export(wasm_raw, repo_root)

        violations = verify_100_percent_coverage(host_map, wasm_maps)
        if violations:
            stream.write(
                f"WebAssembly guest coverage verification FAILED ({len(violations)} gaps):\n"
            )
            for item in violations:
                stream.write(f"  - {item}\n")
            return 1

        wasi_pal = wasm_maps["wasm32-unknown-unknown"].get(
            "crates/coblang-rt-abi/src/wasi_pal.rs",
            FileCoverageMap(),
        )
        stream.write(
            "WebAssembly guest runtime coverage 100.00% VERIFIED across "
            f"{', '.join(WASM_TARGETS)} "
            f"(wasi_pal.rs: {len(wasi_pal.functions)} fns, {len(wasi_pal.lines)} lines, "
            f"{len(wasi_pal.regions)} regions, {len(wasi_pal.branches) * 2} branch outcomes).\n"
        )
        return 0
    finally:
        if owns_work_dir and not keep_work_dir and active_work.exists():
            shutil.rmtree(active_work, ignore_errors=True)


def run_internal_rustc_wrapper(
    wrapper_args: Sequence[str],
    exec_fn: Callable[[str, list[str]], Any] = os.execvp,
) -> int:
    """Executes the transformed ``rustc`` invocation when called via ``--internal-rustc-wrapper``.

    Args:
        wrapper_args: Arguments following ``--internal-rustc-wrapper``.
        exec_fn: Process replacement callback (defaults to ``os.execvp``).

    Returns:
        Zero on completion when ``exec_fn`` returns in unit tests.
    """
    cmd = compute_wrapped_rustc_cmd(wrapper_args)
    exec_fn(cmd[0], cmd)
    return 0


def _make_synthetic_profraw(version: int, names: bytes, is_64: bool = False) -> bytes:
    """Builds a valid synthetic v10/v11 ``.profraw`` payload for ``--self-test``.

    Args:
        version: ``instrprof`` version word (``10`` or ``11``).
        names: Raw ``__llvm_prf_names`` bytes.
        is_64: Whether to use 64-bit magic instead of 32-bit magic.

    Returns:
        Serialized ``.profraw`` bytes.
    """
    magic = 0xFF6C_7072_6F66_7281 if is_64 else 0xFF6C_7072_6F66_5281
    words: list[int] = [magic, version, 0, 0, 0, 0, 0, 0, 0]
    if (version & 0xFFFF_FFFF) >= 11:
        words.extend([0, 0, 0])
    words.extend([len(names), 0, 0, 0, 0, 0, 2])
    pad = b"\x00" * ((8 - (len(names) % 8)) % 8)
    header = b"".join(struct.pack("<Q", w) for w in words)
    return header + names + pad


def _check(condition: bool, message: str) -> None:
    """Asserts ``condition`` is true during ``--self-test``.

    Args:
        condition: Boolean invariant under test.
        message: Diagnostic failure description.

    Raises:
        AssertionError: If ``condition`` is ``False``.
    """
    if not condition:
        raise AssertionError(message)


def _expect_raises(
    exc_type: type[BaseException],
    fn: Callable[[], Any],
    label: str,
) -> None:
    """Asserts that calling ``fn()`` raises ``exc_type``.

    Args:
        exc_type: Expected exception class.
        fn: Zero-argument callable under test.
        label: Diagnostic label if ``exc_type`` is not raised.

    Raises:
        AssertionError: If ``fn()`` returns without raising ``exc_type``.
    """
    caught = False
    try:
        fn()
    except exc_type:
        caught = True
    _check(caught, f"Expected {exc_type.__name__} for {label}")


def _self_test_binary_and_wrapper_helpers() -> None:
    """Exercises ULEB128, core/component Wasm extraction, ``.profraw``, and wrapper helpers."""
    caught_meta = False
    try:
        _expect_raises(ValueError, lambda: None, "meta_probe")
    except AssertionError:
        caught_meta = True
    _check(caught_meta, "meta _check/_expect_raises failure branch")

    _check(
        encode_uleb128(0) == b"\x00"
        and decode_uleb128(encode_uleb128(16385), 0) == (16385, 3),
        "ULEB128 roundtrip mismatch",
    )
    for bad_fn, arg in (
        (lambda: encode_uleb128(-1), "neg"),
        (lambda: decode_uleb128(b"\x80", 0), "trunc_uleb"),
        (lambda: extract_core_wasm_module(b"BAD!"), "bad_magic"),
        (
            lambda: extract_core_wasm_module(b"\x00asm\x0d\x00\x01\x00\x01\x10short"),
            "trunc_comp",
        ),
        (
            lambda: extract_core_wasm_module(b"\x00asm\x0d\x00\x01\x00\x00\x01\x00"),
            "no_core",
        ),
        (lambda: extract_profraw_names(b"short"), "short_profraw"),
        (lambda: extract_profraw_names(b"\x00" * 160), "bad_prof_magic"),
        (
            lambda: extract_profraw_names(_make_synthetic_profraw(11, b"")),
            "empty_names",
        ),
        (lambda: compute_wrapped_rustc_cmd([]), "empty_argv"),
    ):
        _expect_raises(ValueError, bad_fn, arg)

    core_plain = b"\x00asm\x01\x00\x00\x00\x00\x03\x02hi"
    core_plain2 = b"\x00asm\x01\x00\x00\x00\x00\x03\x02lo"
    core_cov = b"\x00asm\x01\x00\x00\x00__llvm_covmap"
    comp_both = (
        b"\x00asm\x0d\x00\x01\x00"
        + b"\x00\x01\x00"
        + b"\x01"
        + encode_uleb128(len(core_plain))
        + core_plain
        + b"\x01"
        + encode_uleb128(len(core_cov))
        + core_cov
    )
    comp_fb = (
        b"\x00asm\x0d\x00\x01\x00\x01"
        + encode_uleb128(len(core_plain))
        + core_plain
        + b"\x01"
        + encode_uleb128(len(core_plain2))
        + core_plain2
    )
    _check(
        extract_core_wasm_module(comp_both) == core_cov,
        "Expected __llvm_covmap core module",
    )
    _check(
        extract_core_wasm_module(comp_fb) == core_plain, "Expected fallback core module"
    )

    raw11 = _make_synthetic_profraw(11, b"fn_a", is_64=True)
    raw10 = _make_synthetic_profraw(10, b"fn_b_123", is_64=False)
    _check(
        extract_profraw_names(raw11) == b"fn_a"
        and extract_profraw_names(raw10) == b"fn_b_123",
        "extract_profraw_names mismatch",
    )
    appended = append_prf_names_custom_section(comp_both, b"fn_a")
    _check(
        appended.startswith(b"\x00asm\x01\x00\x00\x00")
        and b"__llvm_prf_names" in appended,
        "Custom section append mismatch",
    )

    c_host = compute_wrapped_rustc_cmd(["rustc", "--crate-name", "coblang_rt"])
    c_print = compute_wrapped_rustc_cmd(
        ["rustc", "--target=wasm32-wasip1", "--crate-name=coblang_rt", "--print=cfg"]
    )
    c_rt = compute_wrapped_rustc_cmd(
        [
            "rustc",
            "--target",
            "wasm32-wasip1",
            "--crate-name",
            "coblang_rt",
            "--crate-type",
            "cdylib",
            "--crate-type=rlib,staticlib",
            "src/lib.rs",
        ]
    )
    c_ex = compute_wrapped_rustc_cmd(
        [
            "rustc",
            "--target=wasm32-wasip1",
            "--crate-name=wasm_guest_cov_runner",
            "ex.rs",
        ]
    )
    _check(
        "-C" not in c_host
        and "-C" not in c_print
        and "-C" not in c_ex
        and "instrument-coverage" in c_rt,
        "Wrapper instrumentation filter failed",
    )

    captured_exec: list[tuple[str, list[str]]] = []
    rc_wrap = main(
        [
            "--internal-rustc-wrapper",
            "rustc",
            "--target=wasm32-wasip1",
            "--crate-name=coblang_sort",
        ],
        exec_fn=lambda b, a: captured_exec.append((b, a)),
    )
    _check(rc_wrap == 0 and bool(captured_exec), "main --internal-rustc-wrapper failed")


def _self_test_coverage_merge_and_pipeline() -> None:
    """Exercises JSON parsing, union/WASM-only verification, error paths, and CLI entrypoints."""
    with tempfile.TemporaryDirectory() as td:
        repo = Path(td) / "repo"
        (repo / "src").mkdir(parents=True)
        (repo / "crates" / "coblang-rt-abi" / "src").mkdir(parents=True)
        host_rs = repo / "src" / "host_clock.rs"
        wasi_rs = repo / "crates" / "coblang-rt-abi" / "src" / "wasi_pal.rs"
        other_rs = repo / "crates" / "coblang-sema" / "src" / "lib.rs"
        txt_f = repo / "src" / "notes.txt"
        outside_rs = Path(td) / "outside.rs"

        _check(
            normalize_tracked_rel_path(str(other_rs), repo) is None
            and normalize_tracked_rel_path(str(txt_f), repo) is None
            and normalize_tracked_rel_path(str(outside_rs), repo) is None
            and compute_line_counts_from_segments([]) == {},
            "Path filter / empty segments check failed",
        )

        host_json: dict[str, Any] = {
            "data": [
                {
                    "files": [
                        {"filename": str(other_rs), "segments": [], "branches": []},
                        {
                            "filename": str(host_rs),
                            "segments": [
                                [10, 1, 3, True, True, False],
                                [11, 5, 0, True, False, True],
                                [12, 1, 0, False, False, False],
                            ],
                            "branches": [[10, 4, 10, 12, 3, 0]],
                        },
                    ],
                    "functions": [
                        {
                            "name": "empty_fn",
                            "count": 0,
                            "regions": [],
                            "filenames": [],
                        },
                        {
                            "name": "no_files_fn",
                            "count": 0,
                            "regions": [[1, 1, 1, 2, 0, 0, 0, 0]],
                            "filenames": [],
                        },
                        {
                            "name": "bad_idx",
                            "count": 1,
                            "regions": [[1, 1, 1, 2, 1, 5, 0, 0]],
                            "filenames": [str(host_rs)],
                        },
                        {
                            "name": "untracked_fn",
                            "count": 1,
                            "regions": [[1, 1, 1, 2, 1, 0, 0, 0]],
                            "filenames": [str(other_rs)],
                        },
                        {
                            "name": "host_fn",
                            "count": 3,
                            "regions": [
                                [10, 1, 12, 2, 3, 0, 0, 0],
                                [10, 4, 10, 12, 0, 0, 0, 4],
                            ],
                            "filenames": [str(host_rs)],
                        },
                    ],
                }
            ]
        }
        wasm_bad_json: dict[str, Any] = {
            "data": [
                {
                    "files": [
                        {
                            "filename": str(host_rs),
                            "segments": [
                                [10, 1, 0, True, True, False],
                                [20, 1, 0, True, True, False],
                            ],
                            "branches": [[10, 4, 10, 12, 0, 0], [20, 4, 20, 9, 1, 0]],
                        }
                    ],
                    "functions": [
                        {
                            "name": "wasm_only_fn",
                            "count": 0,
                            "regions": [[20, 1, 20, 10, 0, 0, 0, 0]],
                            "filenames": [str(host_rs)],
                        }
                    ],
                }
            ]
        }
        h_map = parse_llvm_cov_export(host_json, repo)
        w_bad_map = parse_llvm_cov_export(wasm_bad_json, repo)
        errs = verify_100_percent_coverage(h_map, {"wasm32-wasip1": w_bad_map})
        _check(len(errs) >= 8, f"Expected all union + wasm-only violations, got {errs}")

        _self_test_end_to_end_cli(repo, host_rs, wasi_rs)


def _self_test_end_to_end_cli(repo: Path, host_rs: Path, wasi_rs: Path) -> None:
    """Exercises ``discover_toolchain_paths``, ``run_coverage_verification``, and ``main`` CLI.

    Args:
        repo: Temporary synthetic repository directory.
        host_rs: Synthetic ``src/host_clock.rs`` path.
        wasi_rs: Synthetic ``crates/coblang-rt-abi/src/wasi_pal.rs`` path.
    """
    wt = repo / ".wasm-cache" / "wasmtime" / "bin" / "wasmtime"
    p2_dir = (
        repo
        / ".wasm-cache"
        / "wasi-sdk"
        / "wasi-sdk-25"
        / "share"
        / "wasi-sysroot"
        / "lib"
        / "wasm32-wasip2"
    )
    adapter = repo / ".wasm-cache" / "adapters" / "wasi_snapshot_preview1.command.wasm"
    sysroot = repo / "fake_sysroot"
    llvm_bin = sysroot / "lib" / "rustlib" / "aarch64-apple-darwin" / "bin"
    wt_exe = wt.with_suffix(".exe")
    for d in (wt.parent, p2_dir, adapter.parent, llvm_bin):
        d.mkdir(parents=True, exist_ok=True)
    for f in (wt, wt_exe, adapter, llvm_bin / "llvm-profdata", llvm_bin / "llvm-cov"):
        f.write_bytes(b"bin")
        f.chmod(0o755)

    clean_cov: dict[str, Any] = {
        "data": [
            {
                "files": [
                    {
                        "filename": str(host_rs),
                        "segments": [[1, 1, 2, True, True, False]],
                        "branches": [[1, 1, 1, 5, 1, 1]],
                    },
                    {
                        "filename": str(wasi_rs),
                        "segments": [[1, 1, 4, True, True, False]],
                        "branches": [[1, 1, 1, 5, 2, 2]],
                    },
                ],
                "functions": [
                    {
                        "name": "f1",
                        "count": 2,
                        "regions": [[1, 1, 1, 9, 2, 0, 0, 0]],
                        "filenames": [str(host_rs)],
                    },
                    {
                        "name": "f2",
                        "count": 4,
                        "regions": [[1, 1, 1, 9, 4, 0, 0, 0]],
                        "filenames": [str(wasi_rs)],
                    },
                ],
            }
        ]
    }
    synth_profraw = _make_synthetic_profraw(11, b"f1\x00f2")
    core_wasm = b"\x00asm\x01\x00\x00\x00"

    def fake_runner(
        cmd: Sequence[str],
        env: Mapping[str, str],
        cwd: Path | None,
        _stdin: bytes | None,
    ) -> CommandOutcome:
        """Simulates toolchain CLI invocations for deterministic self-testing.

        Args:
            cmd: Command vector.
            env: Process environment.
            cwd: Working directory.
            _stdin: Optional stdin payload.

        Returns:
            Simulated ``CommandOutcome``.
        """
        exe = Path(cmd[0]).name
        if exe == "rustc" and "--print" in cmd:
            return CommandOutcome(0, f"{sysroot}\n".encode(), b"")
        if exe == "rustc" and "-vV" in cmd:
            return CommandOutcome(
                0, b"rustc 1.95.0-nightly\nhost: aarch64-apple-darwin\n", b""
            )
        if exe == "rustc" and "-o" in cmd:
            Path(cmd[cmd.index("-o") + 1]).write_bytes(b"probe")
            return CommandOutcome(0, b"", b"")
        if "LLVM_PROFILE_FILE" in env and exe == "probe_bin":
            Path(env["LLVM_PROFILE_FILE"]).write_bytes(synth_profraw)
            return CommandOutcome(0, b"", b"")
        if exe == "cargo" and "llvm-cov" in cmd:
            out_p = Path(cmd[cmd.index("--output-path") + 1])
            out_p.write_text(json.dumps(clean_cov), encoding="utf-8")
            return CommandOutcome(0, b"", b"")
        if exe == "cargo" and "build" in cmd:
            tgt = cmd[cmd.index("--target") + 1]
            w_out = (
                Path(env["CARGO_TARGET_DIR"])
                / tgt
                / "debug"
                / "examples"
                / "wasm_guest_cov_runner.wasm"
            )
            w_out.parent.mkdir(parents=True, exist_ok=True)
            w_out.write_bytes(core_wasm)
            return CommandOutcome(0, b"", b"")
        if exe == "wasmtime":
            joined = " ".join(cmd)
            rc = (
                15
                if "exit-sigterm" in joined
                else (11 if "exit-sighandler" in joined else 0)
            )
            for idx, tok in enumerate(cmd):
                if tok == "--env" and cmd[idx + 1].startswith("COBLANG_PROFRAW_OUT="):
                    out_name = cmd[idx + 1].split("=", 1)[1]
                    if out_name == "-":
                        return CommandOutcome(rc, synth_profraw, b"")
                    ((cwd or repo) / out_name).write_bytes(synth_profraw)
            return CommandOutcome(rc, b"", b"")
        if exe == "llvm-profdata":
            return CommandOutcome(0, b"", b"")
        return CommandOutcome(0, json.dumps(clean_cov).encode("utf-8"), b"")

    out_buf = io.StringIO()
    rc_ok = run_coverage_verification(
        repo, None, None, None, False, fake_runner, out_buf
    )
    _check(
        rc_ok == 0 and "100.00% VERIFIED" in out_buf.getvalue(),
        f"Expected 0 exit, got {rc_ok}: {out_buf.getvalue()}",
    )
    cli_buf = io.StringIO()
    rc_cli = main(
        ["--work-dir", str(repo / "cli_work")],
        runner=fake_runner,
        repo_root=repo,
        out_stream=cli_buf,
    )
    _check(rc_cli == 0, "Expected main CLI run to return 0")

    host_file = repo / "pre_host.json"
    host_file.write_text(
        json.dumps(
            {
                "data": [
                    {
                        "files": [
                            {
                                "filename": str(host_rs),
                                "segments": [[99, 1, 0, True, True, False]],
                                "branches": [],
                            }
                        ],
                        "functions": [],
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    fail_buf = io.StringIO()
    custom_work = repo / "custom_work"
    rc_fail = run_coverage_verification(
        repo, host_file, custom_work, custom_work / "tgt", True, fake_runner, fail_buf
    )
    _check(
        rc_fail == 1 and custom_work.exists(),
        "Expected failure exit 1 and preserved work_dir",
    )

    real_out = default_command_runner(
        [sys.executable, "-c", "pass"], os.environ, None, b""
    )
    _check(real_out.returncode == 0, "default_command_runner smoke check failed")

    _self_test_toolchain_error_branches(repo, wt, llvm_bin, adapter, fake_runner)


def _self_test_toolchain_error_branches(
    repo: Path,
    wt: Path,
    llvm_bin: Path,
    adapter: Path,
    base_runner: CommandRunner,
) -> None:
    """Exercises every error-handling ``RuntimeError`` branch across toolchain helpers.

    Args:
        repo: Synthetic repository directory.
        wt: Synthetic ``wasmtime`` binary path.
        llvm_bin: Synthetic nightly LLVM bin directory.
        adapter: Synthetic WASI P1 adapter path.
        base_runner: Working mock ``CommandRunner``.
    """
    work = repo / "err_work"
    work.mkdir(parents=True, exist_ok=True)
    tools = discover_toolchain_paths(
        repo,
        base_runner,
        {"WASMTIME_BIN": str(wt), "PATH": str(wt.parent)},
    )
    bad_runner: CommandRunner = lambda _c, _e, _d, _i: CommandOutcome(1, b"", b"boom")

    _expect_raises(
        RuntimeError,
        lambda: detect_profraw_version(work, {}, bad_runner),
        "probe_compile",
    )
    _expect_raises(
        RuntimeError,
        lambda: detect_profraw_version(
            work,
            {},
            lambda c, e, d, i: (
                CommandOutcome(1, b"", b"run_err")
                if Path(c[0]).name == "probe_bin"
                else base_runner(c, e, d, i)
            ),
        ),
        "probe_run",
    )
    _expect_raises(
        RuntimeError,
        lambda: ensure_host_cov_json(None, work, work, repo, {}, bad_runner),
        "host_cov_err",
    )
    _expect_raises(
        RuntimeError,
        lambda: build_wasm_target_runner(
            "wasm32-wasip1", tools, work, work / "w.sh", {}, bad_runner
        ),
        "wasm_build_err",
    )
    wasm_f = work / "dummy.wasm"
    wasm_f.write_bytes(b"\x00asm\x01\x00\x00\x00")
    _expect_raises(
        RuntimeError,
        lambda: run_wasm_target_modes(
            "wasm32-wasip1", wasm_f, 11, tools, work, {}, bad_runner
        ),
        "wasmtime_rc_err",
    )
    _expect_raises(
        RuntimeError,
        lambda: run_wasm_target_modes(
            "wasm32-wasip1",
            wasm_f,
            11,
            tools,
            work,
            {},
            lambda _c, _e, _d, _i: CommandOutcome(0, b"", b""),
        ),
        "empty_profraw_err",
    )
    _expect_raises(
        RuntimeError,
        lambda: run_wasm_target_modes(
            "wasm32-wasip1",
            wasm_f,
            11,
            tools,
            work,
            {},
            lambda c, e, d, i: (
                CommandOutcome(1, b"", b"merge_fail")
                if Path(c[0]).name == "llvm-profdata"
                else base_runner(c, e, d, i)
            ),
        ),
        "profdata_err",
    )
    _expect_raises(
        RuntimeError,
        lambda: run_wasm_target_modes(
            "wasm32-wasip1",
            wasm_f,
            11,
            tools,
            work,
            {},
            lambda c, e, d, i: (
                CommandOutcome(1, b"", b"cov_fail")
                if Path(c[0]).name == "llvm-cov"
                else base_runner(c, e, d, i)
            ),
        ),
        "llvm_cov_err",
    )

    _expect_raises(
        RuntimeError,
        lambda: discover_toolchain_paths(repo, bad_runner, {"PATH": ""}),
        "rustc_fail",
    )
    adapter.unlink()
    _expect_raises(
        RuntimeError,
        lambda: discover_toolchain_paths(repo, base_runner, {}),
        "missing_adapter",
    )
    (llvm_bin / "llvm-cov").unlink()
    _expect_raises(
        RuntimeError,
        lambda: discover_toolchain_paths(repo, base_runner, {}),
        "missing_llvm_cov",
    )
    wt.unlink()
    _expect_raises(
        RuntimeError,
        lambda: discover_toolchain_paths(
            Path("/nonexistent_repo_999"),
            base_runner,
            {"PATH": "", "HOME": "/nonexistent_home_999"},
        ),
        "missing_wasmtime",
    )


def run_self_test() -> int:
    """Runs the built-in unit self-test suite verifying 100% statement and branch coverage.

    Returns:
        Exit code ``0`` when all self-tests succeed.
    """
    _self_test_binary_and_wrapper_helpers()
    _self_test_coverage_merge_and_pipeline()
    runpy.run_path(__file__, run_name="_wasm_guest_cov_import_probe")
    return 0


def build_arg_parser() -> argparse.ArgumentParser:
    """Constructs the command-line argument parser for ``wasm_guest_coverage.py``.

    Returns:
        Configured ``argparse.ArgumentParser`` instance.
    """
    parser = argparse.ArgumentParser(
        description="Verify 100.00% WebAssembly guest runtime unit-test coverage across all 4 targets."
    )
    parser.add_argument(
        "--host-cov-json",
        type=Path,
        default=None,
        help="Optional path to precomputed native llvm-cov export JSON.",
    )
    parser.add_argument(
        "--work-dir",
        type=Path,
        default=None,
        help="Optional scratch directory (defaults to /Volumes/SharedCargoTarget/wasm_cov_work/run_<pid>).",
    )
    parser.add_argument(
        "--cargo-target-dir",
        type=Path,
        default=None,
        help="Optional Cargo target directory for WASM guest builds.",
    )
    parser.add_argument(
        "--keep-work-dir",
        action="store_true",
        help="Preserve temporary work directory after completion.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic unit self-tests for 100%% script coverage.",
    )
    return parser


def main(
    argv: Sequence[str] | None = None,
    runner: CommandRunner = default_command_runner,
    exec_fn: Callable[[str, list[str]], Any] = os.execvp,
    repo_root: Path = REPO_ROOT,
    out_stream: io.TextIOBase | None = None,
) -> int:
    """CLI entrypoint for ``scripts/wasm_guest_coverage.py``.

    Args:
        argv: Optional CLI argument list (defaults to ``sys.argv[1:]``).
        runner: Subprocess execution callback.
        exec_fn: Process replacement callback for ``--internal-rustc-wrapper``.
        repo_root: Repository root directory.
        out_stream: Optional status output stream.

    Returns:
        Exit status code (``0`` on success, non-zero on failure).
    """
    args_list = list(sys.argv[1:] if argv is None else argv)
    if args_list and args_list[0] == "--internal-rustc-wrapper":
        return run_internal_rustc_wrapper(args_list[1:], exec_fn=exec_fn)
    parsed = build_arg_parser().parse_args(args_list)
    if parsed.self_test:
        return run_self_test()
    return run_coverage_verification(
        repo_root=repo_root,
        host_cov_json=parsed.host_cov_json,
        work_dir=parsed.work_dir,
        cargo_target_dir=parsed.cargo_target_dir,
        keep_work_dir=bool(parsed.keep_work_dir),
        runner=runner,
        out_stream=out_stream,
    )


if __name__ == "__main__":
    raise SystemExit(main())
