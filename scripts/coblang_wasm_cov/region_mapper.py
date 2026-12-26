# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Source-coordinate `llvm-cov export` JSON parser and 100.00% union/WASM-only verifier."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import TypedDict

from coblang_wasm_cov.profraw_merge import TRACKED_PREFIXES, CoordKey


class LlvmCovFileEntry(TypedDict, total=False):
    """Typed ``llvm-cov export`` file entry dictionary.

    Attributes:
        filename: Source file path string.
        segments: Array of ``[line, col, count, has_count, is_entry, is_gap]`` tuples.
        branches: Array of ``[l1, c1, l2, c2, true_count, false_count]`` tuples.
    """

    filename: str
    segments: Sequence[Sequence[int]]
    branches: Sequence[Sequence[int]]


class LlvmCovFunctionEntry(TypedDict, total=False):
    """Typed ``llvm-cov export`` function entry dictionary.

    Attributes:
        name: Mangled or demangled symbol identifier.
        count: Total invocation count.
        regions: Array of 8-element region coordinate/count tuples.
        filenames: Indexed source filename table referenced by ``regions``.
    """

    name: str
    count: int
    regions: Sequence[Sequence[int]]
    filenames: Sequence[str]


class LlvmCovDatum(TypedDict, total=False):
    """Single ``data[i]`` export record inside ``llvm-cov export`` JSON.

    Attributes:
        files: Per-file segment and branch coverage entries.
        functions: Per-function region coverage entries.
    """

    files: Sequence[LlvmCovFileEntry]
    functions: Sequence[LlvmCovFunctionEntry]


class LlvmCovExportJson(TypedDict, total=False):
    """Root ``llvm-cov export`` JSON object schema.

    Attributes:
        data: Export data array.
    """

    data: Sequence[LlvmCovDatum]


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
    cand_resolved = cand.resolve() if cand.is_absolute() else (root_resolved / cand).resolve()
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
    segments: Sequence[Sequence[int]],
) -> dict[int, int]:
    """Computes exact ``llvm-cov`` per-line execution counts from an export ``segments`` array.

    Args:
        segments: ``file["segments"]`` array of ``[line, col, count, has_count, is_entry, is_gap]``.

    Returns:
        Mapping of executable 1-based line numbers to execution counts.
    """
    if not segments:
        return {}
    by_line: dict[int, list[Sequence[int]]] = {}
    for seg in segments:
        line_no = int(seg[0])
        by_line.setdefault(line_no, []).append(seg)
    first_line = int(segments[0][0])
    last_line = int(segments[-1][0])
    out: dict[int, int] = {}
    wrapped: Sequence[int] | None = None
    for line_no in range(first_line, last_line + 1):
        on_line = by_line.get(line_no, [])
        counts: list[int] = []
        if wrapped is not None and bool(wrapped[3]) and (not on_line or int(on_line[0][1]) > 1):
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
    cov_json: LlvmCovExportJson,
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
            rel = normalize_tracked_rel_path(str(file_obj.get("filename", "")), repo_root)
            if rel is None:
                continue
            fmap = result.setdefault(rel, FileCoverageMap())
            for line_no, cnt in compute_line_counts_from_segments(file_obj.get("segments", [])).items():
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
    fn_obj: LlvmCovFunctionEntry,
    regions: Sequence[Sequence[int]],
    filenames: Sequence[str],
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
    if not any(
        rel == "crates/coblang-rt-abi/src/wasi_pal.rs" or rel.startswith("crates/coblang-rt-abi/src/wasi_pal/")
        for rel in wasm_union
    ):
        violations.append("missing crates/coblang-rt-abi/src/wasi_pal(.rs|/*) from WebAssembly coverage reports")

    total_union = merge_coverage_maps([host_map, wasm_union])
    for rel in sorted(total_union):
        fmap = total_union[rel]
        for fkey, (fname, fcnt) in sorted(fmap.functions.items()):
            if fcnt == 0:
                violations.append(f"[UNION] uncovered function {rel}:{fkey[0]}:{fkey[1]} ({fname})")
        for line_no, lcnt in sorted(fmap.lines.items()):
            if lcnt == 0:
                violations.append(f"[UNION] uncovered line {rel}:{line_no}")
        for rkey, rcnt in sorted(fmap.regions.items()):
            if rcnt == 0:
                violations.append(f"[UNION] uncovered region {rel}:{rkey[0]}:{rkey[1]}-{rkey[2]}:{rkey[3]}")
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
                violations.append(f"[WASM-ONLY] uncovered function {rel}:{fkey[0]}:{fkey[1]} ({fname})")
        for line_no, lcnt in sorted(wmap.lines.items()):
            if line_no not in hmap.lines and lcnt == 0:
                violations.append(f"[WASM-ONLY] uncovered line {rel}:{line_no}")
        for rkey, rcnt in sorted(wmap.regions.items()):
            if rkey not in hmap.regions and rcnt == 0:
                violations.append(f"[WASM-ONLY] uncovered region {rel}:{rkey[0]}:{rkey[1]}-{rkey[2]}:{rkey[3]}")
        for bkey, (tcnt, fcnt) in sorted(wmap.branches.items()):
            if bkey not in hmap.branches and (tcnt == 0 or fcnt == 0):
                violations.append(
                    f"[WASM-ONLY] uncovered branch {rel}:{bkey[0]}:{bkey[1]}-{bkey[2]}:{bkey[3]} "
                    f"(true={tcnt}, false={fcnt})"
                )
    return violations
