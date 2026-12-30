#!/usr/bin/env python3
"""Computes workspace doc/test coverage percentages and updates README.md shields."""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest
import unittest.mock
from collections.abc import Mapping, Sequence


def _ensure_scripts_dir_on_path(path_entries: list[str], scripts_dir: str) -> None:
    """Prepends `scripts_dir` to `path_entries` when not already present.

    Args:
        path_entries: Mutable `sys.path`-style directory list.
        scripts_dir: Directory containing `doc_coverage_audit.py`.
    """
    if scripts_dir not in path_entries:
        path_entries.insert(0, scripts_dir)


_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent)
_ensure_scripts_dir_on_path(sys.path, _SCRIPTS_DIR)

import doc_coverage_audit

DOC_SHIELD_RE = re.compile(
    r"!\[%? ?doc coverage\]\(https://img\.shields\.io/badge/[^)]*doc(?:%20|_)coverage-[^)]+\)",
    re.IGNORECASE,
)
TEST_SHIELD_RE = re.compile(
    r"!\[%? ?test coverage\]\(https://img\.shields\.io/badge/[^)]*test(?:%20|_)coverage-[^)]+\)",
    re.IGNORECASE,
)

DEFAULT_CAND_23: tuple[str, ...] = (
    "C:/llvm-mlir-23",
    "C:/llvm-mlir-23-x64",
    "C:/llvm-mlir-23-arm64",
    "C:/Program Files/LLVM",
    "/opt/homebrew/opt/llvm@23",
    "/opt/homebrew/opt/llvm",
    "/usr/local/opt/llvm@23",
    "/usr/local/opt/llvm",
    "/usr/lib/llvm-23",
)

DEFAULT_CAND_20: tuple[str, ...] = (
    "C:/llvm-mlir-20",
    "C:/llvm-mlir-20-x64",
    "C:/llvm-mlir-20-arm64",
    "C:/Program Files/LLVM",
    "/opt/homebrew/opt/llvm@20",
    "/usr/local/opt/llvm@20",
    "/usr/lib/llvm-20",
)

DEFAULT_BREW_LIBS: tuple[str, ...] = ("/opt/homebrew/lib", "/usr/local/lib")


def configure_llvm_mlir_env(
    env: dict[str, str],
    cand_20: Sequence[str] = DEFAULT_CAND_20,
    cand_23: Sequence[str] = DEFAULT_CAND_23,
) -> None:
    """Populates `MLIR_SYS_*_PREFIX`, `LLVM_SYS_*_PREFIX`, and `TABLEGEN_*_PREFIX` in `env`.

    Probes both Windows MSVC (`C:/llvm-mlir-*`, `C:/Program Files/LLVM`) and Unix
    (`/opt/homebrew/opt/llvm*`, `/usr/local/opt/llvm*`, `/usr/lib/llvm-*`) prefixes.

    Args:
        env: Mutable environment dictionary to update in place.
        cand_20: Candidate LLVM/MLIR 20 installation prefixes.
        cand_23: Candidate LLVM/MLIR 23 installation prefixes.
    """
    want_ver = env.get("COBLANG_LLVM_VERSION", "").strip().lower()

    def _has_mlir_headers(candidate: str) -> bool:
        """Checks whether `candidate` contains `include/mlir-c/IR.h`.

        Args:
            candidate: Filesystem directory path to inspect.

        Returns:
            `True` when `candidate` is a directory shipping `include/mlir-c/IR.h`.
        """
        p = pathlib.Path(candidate)
        return p.is_dir() and (p / "include" / "mlir-c" / "IR.h").is_file()

    if want_ver in ("23", "llvm-23", "mlir-23") or env.get("MLIR_SYS_230_PREFIX") or env.get("LLVM_SYS_231_PREFIX"):
        if not env.get("MLIR_SYS_230_PREFIX"):
            for cand in cand_23:
                if _has_mlir_headers(cand):
                    env["MLIR_SYS_230_PREFIX"] = cand
                    break
        if env.get("MLIR_SYS_230_PREFIX"):
            env.setdefault("LLVM_SYS_231_PREFIX", env["MLIR_SYS_230_PREFIX"])
            env.setdefault("TABLEGEN_230_PREFIX", env["MLIR_SYS_230_PREFIX"])
        return

    if not env.get("MLIR_SYS_200_PREFIX"):
        for cand in cand_20:
            if _has_mlir_headers(cand):
                env["MLIR_SYS_200_PREFIX"] = cand
                break
    mlir_prefix = env.get("MLIR_SYS_200_PREFIX", "")
    if mlir_prefix:
        env.setdefault("LLVM_SYS_201_PREFIX", mlir_prefix)
        env.setdefault("TABLEGEN_200_PREFIX", mlir_prefix)
    elif not want_ver:
        for cand in cand_23:
            if _has_mlir_headers(cand):
                env["MLIR_SYS_230_PREFIX"] = cand
                env.setdefault("LLVM_SYS_231_PREFIX", cand)
                env.setdefault("TABLEGEN_230_PREFIX", cand)
                break


def prioritize_windows_msvc_path(
    env: dict[str, str], sep: str = os.pathsep, is_windows: bool = os.name == "nt"
) -> None:
    """Places MSVC `VC\\Tools\\MSVC\\*\\bin\\Host*` ahead of Git/MSYS2 `/usr/bin` on Windows.

    Args:
        env: Mutable subprocess environment dictionary updated in place.
        sep: Path separator character (`';'` on Windows).
        is_windows: Whether Windows `PATH` ordering is active.
    """
    if not is_windows:
        return
    parts = [p for p in env.get("PATH", "").split(sep) if p]
    msvc_bins: list[str] = []
    normal_bins: list[str] = []
    coreutils_bins: list[str] = []
    for entry in parts:
        norm = entry.replace("\\", "/").rstrip("/").lower()
        if "/vc/tools/msvc/" in norm and "/bin/host" in norm:
            msvc_bins.append(entry)
        elif norm == "/usr/bin" or norm.endswith(("/git/usr/bin", "/msys64/usr/bin", "/msys32/usr/bin")):
            coreutils_bins.append(entry)
        else:
            normal_bins.append(entry)
    env["PATH"] = sep.join([*msvc_bins, *normal_bins, *coreutils_bins])


def build_cargo_env(
    base_env: Mapping[str, str] | None = None,
    home_dir: pathlib.Path | None = None,
    is_windows: bool = os.name == "nt",
    brew_libs: Sequence[str] = DEFAULT_BREW_LIBS,
    cand_20: Sequence[str] = DEFAULT_CAND_20,
    cand_23: Sequence[str] = DEFAULT_CAND_23,
) -> dict[str, str]:
    """Builds a subprocess environment with auto-detected LLVM 20/23, rustup, and library paths.

    Args:
        base_env: Optional ambient environment mapping (`os.environ` when `None`).
        home_dir: Optional user home directory (`Path.home()` when `None`).
        is_windows: Whether Windows environment conventions apply.
        brew_libs: Candidate Unix library directories prepended to `LIBRARY_PATH`.
        cand_20: Candidate LLVM/MLIR 20 prefixes.
        cand_23: Candidate LLVM/MLIR 23 prefixes.

    Returns:
        Environment dictionary suitable for `cargo` and `cargo-llvm-cov` invocations.
    """
    env = dict(os.environ if base_env is None else base_env)
    resolved_home = pathlib.Path.home() if home_dir is None else home_dir
    cargo_bin = str(resolved_home / ".cargo" / "bin")
    path_entries = [p for p in env.get("PATH", "").split(os.pathsep) if p]
    if pathlib.Path(cargo_bin).is_dir() and cargo_bin not in path_entries:
        path_entries.insert(0, cargo_bin)
        env["PATH"] = os.pathsep.join(path_entries)
    prioritize_windows_msvc_path(env, is_windows=is_windows)
    rustup_default = resolved_home / ".rustup"
    if not env.get("RUSTUP_HOME") and rustup_default.exists():
        env["RUSTUP_HOME"] = str(rustup_default.resolve())

    configure_llvm_mlir_env(env, cand_20=cand_20, cand_23=cand_23)

    if not is_windows:
        lib_parts = [p for p in env.get("LIBRARY_PATH", "").split(os.pathsep) if p]
        for brew_lib in brew_libs:
            if pathlib.Path(brew_lib).is_dir() and brew_lib not in lib_parts:
                lib_parts.insert(0, brew_lib)
        if lib_parts:
            env["LIBRARY_PATH"] = os.pathsep.join(lib_parts)
    return env


def _parse_clippy_missing_doc_json_lines(raw_output: str) -> int:
    """Counts primary missing-documentation spans from `cargo clippy --message-format=json` lines.

    Args:
        raw_output: Newline-delimited JSON output from `cargo clippy --message-format=json`.

    Returns:
        Number of distinct `(file_name, line_start, column_start)` missing-doc primary spans.
    """
    missing_spans: set[tuple[str, int, int]] = set()
    doc_codes = {
        "missing_docs",
        "clippy::missing_docs_in_private_items",
        "rustdoc::missing_crate_level_docs",
    }
    for raw_line in raw_output.splitlines():
        stripped = raw_line.strip()
        if not stripped.startswith("{"):
            continue
        try:
            msg = json.loads(stripped)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-message":
            continue
        inner = msg.get("message", {})
        code_obj = inner.get("code") or {}
        if code_obj.get("code") in doc_codes:
            for span in inner.get("spans", []):
                if span.get("is_primary"):
                    missing_spans.add(
                        (
                            str(span.get("file_name", "")),
                            int(span.get("line_start", 0)),
                            int(span.get("column_start", 0)),
                        )
                    )
    return len(missing_spans)


def count_compiler_missing_doc_warnings(
    root: pathlib.Path,
    *,
    clippy_json_path: pathlib.Path | None = None,
    trust_prior_clippy: bool = False,
) -> int:
    """Counts compiler/Clippy missing-documentation diagnostics across the workspace.

    Args:
        root: Repository root directory.
        clippy_json_path: Optional pre-captured `cargo clippy --message-format=json` file.
        trust_prior_clippy: When `True`, skips spawning `cargo clippy` because a prior `-D warnings` gate succeeded.

    Returns:
        Number of distinct `missing_docs` / `missing_docs_in_private_items` diagnostics.
    """
    if trust_prior_clippy:
        return 0
    if clippy_json_path is not None and clippy_json_path.is_file():
        return _parse_clippy_missing_doc_json_lines(clippy_json_path.read_text(encoding="utf-8"))
    proc = subprocess.run(
        [
            "cargo",
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--message-format=json",
            "--quiet",
        ],
        cwd=root,
        env=build_cargo_env(),
        capture_output=True,
        text=True,
        check=False,
    )
    return _parse_clippy_missing_doc_json_lines(proc.stdout)


def compute_doc_coverage(
    root: pathlib.Path,
    *,
    clippy_json_path: pathlib.Path | None = None,
    trust_prior_clippy: bool = False,
    doc_summary_json: pathlib.Path | None = None,
    write_doc_summary_json: pathlib.Path | None = None,
) -> tuple[int, int, list[str]]:
    """Computes workspace Rust and C/C++ Doxygen documentation coverage (with optional JSON caching).

    Args:
        root: Repository root directory.
        clippy_json_path: Optional pre-captured `cargo clippy --message-format=json` file.
        trust_prior_clippy: Whether a prior strict Clippy pass already verified zero compiler doc warnings.
        doc_summary_json: Optional cached doc-coverage summary JSON file to read instead of re-auditing.
        write_doc_summary_json: Optional destination path to persist computed `(covered, total, errors)` JSON.

    Returns:
        Tuple of `(documented_units, total_units, strict_error_messages)`.
    """
    if doc_summary_json is not None and doc_summary_json.is_file():
        cached = json.loads(doc_summary_json.read_text(encoding="utf-8"))
        return (
            int(cached["covered"]),
            int(cached["total"]),
            [str(item) for item in cached.get("errors", [])],
        )

    documented_units, total_units, errors = doc_coverage_audit.audit_rust_doc_coverage(root)
    c_doc_units, c_tot_units, c_errors = doc_coverage_audit.audit_c_cpp_doc_coverage(root)
    documented_units += c_doc_units
    total_units += c_tot_units
    errors.extend(c_errors)
    extra_compiler_missing = count_compiler_missing_doc_warnings(
        root,
        clippy_json_path=clippy_json_path,
        trust_prior_clippy=trust_prior_clippy,
    )
    if extra_compiler_missing > 0:
        total_units += extra_compiler_missing
        errors.append(f"compiler reported {extra_compiler_missing} missing documentation diagnostic(s)")

    if write_doc_summary_json is not None:
        write_doc_summary_json.parent.mkdir(parents=True, exist_ok=True)
        write_doc_summary_json.write_text(
            json.dumps(
                {
                    "covered": documented_units,
                    "total": total_units,
                    "errors": errors,
                }
            ),
            encoding="utf-8",
        )

    return documented_units, total_units, errors


def compute_test_coverage(root: pathlib.Path, summary_json: pathlib.Path | None = None) -> tuple[int, int]:
    """Reads cached `--summary-json` or runs `cargo +nightly llvm-cov --branch` to aggregate coverage totals.

    Args:
        root: Repository root directory.
        summary_json: Optional path to an existing `llvm-cov --json --summary-only` file.

    Returns:
        Tuple of `(covered_points, total_points)` summed across functions, lines, and branches.

    Raises:
        RuntimeError: If `llvm-cov` coverage command exits non-zero.
        subprocess.CalledProcessError: If `cargo metadata` exits non-zero.
    """
    if summary_json is not None and summary_json.is_file():
        report = json.loads(summary_json.read_text(encoding="utf-8"))
    else:
        env = build_cargo_env()
        if "CARGO_LLVM_COV_TARGET_DIR" not in env:
            meta = subprocess.run(
                ["cargo", "metadata", "--format-version", "1", "--no-deps"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            base_tgt = env.get("CARGO_TARGET_DIR") or json.loads(meta.stdout)["target_directory"]
            cov_dir = pathlib.Path(base_tgt) / "llvm-cov-coblang"
            cov_dir.mkdir(parents=True, exist_ok=True)
            env["CARGO_LLVM_COV_TARGET_DIR"] = str(cov_dir)
        proc = subprocess.run(
            [
                "cargo",
                "+nightly",
                "llvm-cov",
                "--workspace",
                "--branch",
                "--include-build-script",
                "--ignore-filename-regex",
                r"(/|\\)rustlib(/|\\)src(/|\\)rust(/|\\)library(/|\\)",
                "--json",
                "--summary-only",
            ],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            sys.stderr.write(proc.stderr)
            raise RuntimeError(f"cargo llvm-cov failed with exit code {proc.returncode}")
        report = json.loads(proc.stdout)

    totals = report["data"][0]["totals"]
    covered = 0
    total = 0
    for metric in ("functions", "lines", "branches", "regions"):
        info = totals[metric]
        covered += int(info["covered"])
        total += int(info["count"])
    return covered, total


def format_percentage_and_color(covered: int, total: int) -> tuple[str, str]:
    """Formats a coverage ratio into a badge text string and Shields.io color name.

    Never rounds an incomplete ratio (`covered < total`) up to `100%`.

    Args:
        covered: Covered items/points count.
        total: Total items/points count.

    Returns:
        Tuple of `(display_pct_without_percent_sign, shield_color)`.
    """
    if total == 0 or covered >= total:
        return "100", "brightgreen"
    pct = (covered * 100.0) / total
    capped = min(pct, 99.9)
    display = f"{capped:.1f}"
    if pct >= 95.0:
        color = "green"
    elif pct >= 90.0:
        color = "yellowgreen"
    elif pct >= 80.0:
        color = "yellow"
    elif pct >= 70.0:
        color = "orange"
    else:
        color = "red"
    return display, color


def build_shield_markdown(kind: str, covered: int, total: int) -> str:
    """Builds a Markdown Shields.io badge for `doc` or `test` coverage.

    Args:
        kind: Either `"doc"` or `"test"`.
        covered: Covered count.
        total: Total count.

    Returns:
        Markdown image badge string.
    """
    pct_str, color = format_percentage_and_color(covered, total)
    label = f"{kind} coverage"
    url_label = f"{kind}%20coverage"
    return f"![{label}](https://img.shields.io/badge/{url_label}-{pct_str}%25-{color})"


def upsert_shield_in_text(text: str, kind: str, shield_md: str) -> str:
    """Inserts or updates a single coverage shield inside Markdown text.

    Args:
        text: Existing Markdown content of `README.md`.
        kind: Either `"doc"` or `"test"`.
        shield_md: Rendered Markdown shield string to place into `text`.

    Returns:
        Updated Markdown content with `shield_md` present and up to date.
    """
    target_re = DOC_SHIELD_RE if kind == "doc" else TEST_SHIELD_RE
    sibling_re = TEST_SHIELD_RE if kind == "doc" else DOC_SHIELD_RE

    if target_re.search(text):
        return target_re.sub(shield_md, text, count=1)

    sibling_match = sibling_re.search(text)
    if sibling_match:
        if kind == "doc":
            return text[: sibling_match.start()] + shield_md + " " + text[sibling_match.start() :]
        return text[: sibling_match.end()] + " " + shield_md + text[sibling_match.end() :]

    lf = chr(10)
    lines = text.splitlines(keepends=True)
    if lines and lines[0].startswith("#"):
        insert_pos = len(lines[0])
        prefix = "" if lines[0].endswith(lf) else lf
        return text[:insert_pos] + f"{prefix}{lf}{shield_md}{lf}" + text[insert_pos:]

    if text.strip():
        return f"# coblang{lf}{lf}{shield_md}{lf}{lf}{text}"
    return f"# coblang{lf}{lf}{shield_md}{lf}"


def update_or_check_readme(readme_path: pathlib.Path, kind: str, shield_md: str, check_only: bool) -> bool:
    """Applies or checks a coverage shield in `readme_path`.

    Args:
        readme_path: Path to `README.md`.
        kind: `"doc"` or `"test"`.
        shield_md: Expected Markdown badge string.
        check_only: When `True`, do not write changes and return `False` if outdated.

    Returns:
        `True` when `readme_path` is already up to date (or updated cleanly in write mode).
    """
    existing = readme_path.read_text(encoding="utf-8") if readme_path.exists() else ""
    updated = upsert_shield_in_text(existing, kind, shield_md)
    if updated == existing:
        return True
    if check_only:
        print(
            f"{readme_path}: `{kind} coverage` shield is missing or out of date (expected {shield_md})",
            file=sys.stderr,
        )
        return False
    readme_path.write_text(updated, encoding="utf-8")
    print(f"Updated `{kind} coverage` shield in {readme_path}: {shield_md}")
    return True


def run_self_test() -> int:
    """Runs branch-complete unit tests covering all shield, env, and coverage helpers.

    Returns:
        Exit status `0` when all assertions pass.
    """
    tc = unittest.TestCase()
    paths: list[str] = []
    _ensure_scripts_dir_on_path(paths, "/tmp/s")
    _ensure_scripts_dir_on_path(paths, "/tmp/s")
    assert paths == ["/tmp/s"]

    w_env = {
        "PATH": (
            r"C:\Program Files\Git\usr\bin;C:\Windows\System32;"
            r"C:\VS\VC\Tools\MSVC\14.52\bin\HostX64\x64"
        )
    }
    prioritize_windows_msvc_path(w_env, sep=";", is_windows=False)
    prioritize_windows_msvc_path(w_env, sep=";", is_windows=True)
    assert w_env["PATH"].startswith(r"C:\VS\VC\Tools\MSVC")

    assert format_percentage_and_color(0, 0) == ("100", "brightgreen")
    assert format_percentage_and_color(10, 10) == ("100", "brightgreen")
    assert format_percentage_and_color(96, 100) == ("96.0", "green")
    assert format_percentage_and_color(92, 100) == ("92.0", "yellowgreen")
    assert format_percentage_and_color(85, 100) == ("85.0", "yellow")
    assert format_percentage_and_color(75, 100) == ("75.0", "orange")
    assert format_percentage_and_color(50, 100) == ("50.0", "red")

    doc_badge = build_shield_markdown("doc", 100, 100)
    test_badge = build_shield_markdown("test", 95, 100)
    assert "brightgreen" in doc_badge and "green" in test_badge

    empty_up = upsert_shield_in_text("", "doc", doc_badge)
    assert doc_badge in empty_up
    plain_up = upsert_shield_in_text("Intro paragraph.\n", "doc", doc_badge)
    assert plain_up.startswith("# coblang\n\n")
    hdr_no_lf = upsert_shield_in_text("# Title", "doc", doc_badge)
    assert doc_badge in hdr_no_lf
    hdr_lf = upsert_shield_in_text("# Title\n\nBody\n", "doc", doc_badge)
    with_both = upsert_shield_in_text(hdr_lf, "test", test_badge)
    assert doc_badge in with_both and test_badge in with_both
    # Insert `doc` ahead of existing `test`-only text, and replace existing `doc` shield:
    only_test = f"# Title\n\n{test_badge}\n"
    prepended_doc = upsert_shield_in_text(only_test, "doc", doc_badge)
    assert prepended_doc.index(doc_badge) < prepended_doc.index(test_badge)
    replaced_doc = upsert_shield_in_text(prepended_doc, "doc", build_shield_markdown("doc", 80, 100))
    assert "yellow" in replaced_doc

    with tempfile.TemporaryDirectory(prefix="shields_selftest_") as tmp_str:
        tmp = pathlib.Path(tmp_str)
        fake_20 = tmp / "llvm20"
        (fake_20 / "include" / "mlir-c").mkdir(parents=True)
        (fake_20 / "include" / "mlir-c" / "IR.h").write_text("/* ir */", encoding="utf-8")
        fake_23 = tmp / "llvm23"
        (fake_23 / "include" / "mlir-c").mkdir(parents=True)
        (fake_23 / "include" / "mlir-c" / "IR.h").write_text("/* ir */", encoding="utf-8")

        e23: dict[str, str] = {"COBLANG_LLVM_VERSION": "23"}
        configure_llvm_mlir_env(e23, cand_20=(), cand_23=(str(tmp / "no23"), str(fake_23)))
        assert e23["MLIR_SYS_230_PREFIX"] == str(fake_23)

        e23_miss: dict[str, str] = {"COBLANG_LLVM_VERSION": "23"}
        configure_llvm_mlir_env(e23_miss, cand_20=(), cand_23=(str(tmp / "no23"),))
        assert "MLIR_SYS_230_PREFIX" not in e23_miss

        e23_preset: dict[str, str] = {"MLIR_SYS_230_PREFIX": str(fake_23)}
        configure_llvm_mlir_env(e23_preset, cand_20=(), cand_23=())
        assert e23_preset["TABLEGEN_230_PREFIX"] == str(fake_23)

        e20: dict[str, str] = {}
        configure_llvm_mlir_env(e20, cand_20=(str(tmp / "no20"), str(fake_20)), cand_23=())
        assert e20["MLIR_SYS_200_PREFIX"] == str(fake_20)

        e20_preset: dict[str, str] = {"MLIR_SYS_200_PREFIX": str(fake_20)}
        configure_llvm_mlir_env(e20_preset, cand_20=(), cand_23=())
        assert e20_preset["TABLEGEN_200_PREFIX"] == str(fake_20)

        efallback: dict[str, str] = {}
        configure_llvm_mlir_env(
            efallback,
            cand_20=(str(tmp / "no20"),),
            cand_23=(str(tmp / "no23"), str(fake_23)),
        )
        assert efallback["MLIR_SYS_230_PREFIX"] == str(fake_23)

        emiss_all: dict[str, str] = {}
        configure_llvm_mlir_env(emiss_all, cand_20=(), cand_23=())
        assert not emiss_all

        e20_explicit_miss: dict[str, str] = {"COBLANG_LLVM_VERSION": "20"}
        configure_llvm_mlir_env(e20_explicit_miss, cand_20=(), cand_23=(str(fake_23),))
        assert "MLIR_SYS_230_PREFIX" not in e20_explicit_miss

        # `build_cargo_env` across home `.cargo/bin` + `.rustup`, Windows, and Unix `brew_libs`:
        fake_home = tmp / "home"
        (fake_home / ".cargo" / "bin").mkdir(parents=True)
        (fake_home / ".rustup").mkdir(parents=True)
        brew_dir = tmp / "brew_lib"
        brew_dir.mkdir()
        built_unix = build_cargo_env(
            base_env={"PATH": "/usr/bin"},
            home_dir=fake_home,
            is_windows=False,
            brew_libs=(str(brew_dir), str(brew_dir)),
            cand_20=(str(fake_20),),
            cand_23=(),
        )
        assert str(fake_home / ".cargo" / "bin") in built_unix["PATH"]
        assert "RUSTUP_HOME" in built_unix
        assert built_unix["LIBRARY_PATH"] == str(brew_dir)

        built_win = build_cargo_env(
            base_env={"PATH": str(fake_home / ".cargo" / "bin"), "RUSTUP_HOME": "/r"},
            home_dir=tmp / "empty_home",
            is_windows=True,
            brew_libs=(),
            cand_20=(),
            cand_23=(),
        )
        assert "LIBRARY_PATH" not in built_win
        built_unix_nolib = build_cargo_env(
            base_env={"PATH": ""},
            home_dir=tmp / "empty_home",
            is_windows=False,
            brew_libs=(str(tmp / "missing_lib"),),
            cand_20=(),
            cand_23=(),
        )
        assert "LIBRARY_PATH" not in built_unix_nolib

        # `count_compiler_missing_doc_warnings` & `compute_doc_coverage`:
        clippy_lines = "\n".join(
            [
                "non-json-banner",
                "{malformed",
                json.dumps({"reason": "build-finished"}),
                json.dumps({"reason": "compiler-message", "message": {"code": None}}),
                json.dumps(
                    {
                        "reason": "compiler-message",
                        "message": {
                            "code": {"code": "missing_docs"},
                            "spans": [
                                {
                                    "is_primary": False,
                                    "file_name": "a.rs",
                                    "line_start": 1,
                                    "column_start": 1,
                                },
                                {
                                    "is_primary": True,
                                    "file_name": "a.rs",
                                    "line_start": 2,
                                    "column_start": 1,
                                },
                            ],
                        },
                    }
                ),
            ]
        )
        with (
            unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["cargo"], 0, clippy_lines, ""),
            ),
            unittest.mock.patch.object(doc_coverage_audit, "audit_rust_doc_coverage", return_value=(10, 10, [])),
            unittest.mock.patch.object(doc_coverage_audit, "audit_c_cpp_doc_coverage", return_value=(5, 5, [])),
        ):
            doc_c, doc_t, doc_errs = compute_doc_coverage(tmp)
            assert doc_c == 15 and doc_t == 16 and len(doc_errs) == 1

        with (
            unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["cargo"], 0, "", ""),
            ),
            unittest.mock.patch.object(doc_coverage_audit, "audit_rust_doc_coverage", return_value=(10, 10, [])),
            unittest.mock.patch.object(doc_coverage_audit, "audit_c_cpp_doc_coverage", return_value=(5, 5, [])),
        ):
            assert compute_doc_coverage(tmp) == (15, 15, [])

        clippy_file = tmp / "clippy_msgs.jsonl"
        clippy_file.write_text(clippy_lines, encoding="utf-8")
        doc_cache_file = tmp / "cache" / "doc-summary.json"
        with (
            unittest.mock.patch.object(doc_coverage_audit, "audit_rust_doc_coverage", return_value=(10, 10, [])),
            unittest.mock.patch.object(doc_coverage_audit, "audit_c_cpp_doc_coverage", return_value=(5, 5, [])),
        ):
            assert count_compiler_missing_doc_warnings(tmp, trust_prior_clippy=True) == 0
            assert count_compiler_missing_doc_warnings(tmp, clippy_json_path=clippy_file) == 1
            assert compute_doc_coverage(
                tmp,
                trust_prior_clippy=True,
                write_doc_summary_json=doc_cache_file,
            ) == (15, 15, [])
        assert doc_cache_file.is_file()
        assert compute_doc_coverage(tmp, doc_summary_json=doc_cache_file) == (
            15,
            15,
            [],
        )

        # `compute_test_coverage` from summary_json, live subprocess ok, and live subprocess failure:
        sample_cov = {
            "data": [
                {
                    "totals": {
                        "functions": {"covered": 10, "count": 10},
                        "lines": {"covered": 20, "count": 20},
                        "branches": {"covered": 30, "count": 30},
                        "regions": {"covered": 40, "count": 40},
                    }
                }
            ]
        }
        sum_file = tmp / "summary.json"
        sum_file.write_text(json.dumps(sample_cov), encoding="utf-8")
        assert compute_test_coverage(tmp, sum_file) == (100, 100)

        meta_json = json.dumps({"target_directory": str(tmp / "tdir")})
        with (
            unittest.mock.patch.object(sys.modules[__name__], "build_cargo_env", return_value={}),
            unittest.mock.patch(
                "subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess(["cargo"], 0, meta_json, ""),
                    subprocess.CompletedProcess(["cargo"], 0, json.dumps(sample_cov), ""),
                ],
            ),
        ):
            assert compute_test_coverage(tmp, None) == (100, 100)

        with (
            unittest.mock.patch.object(
                sys.modules[__name__],
                "build_cargo_env",
                return_value={"CARGO_LLVM_COV_TARGET_DIR": str(tmp / "cov")},
            ),
            unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["cargo"], 1, "", "cov boom\n"),
            ),
            contextlib.redirect_stderr(io.StringIO()),
            tc.assertRaises(RuntimeError),
        ):
            compute_test_coverage(tmp, None)

        # `update_or_check_readme` & `main()` CLI dispatch:
        rm = tmp / "README.md"
        with contextlib.redirect_stderr(io.StringIO()):
            assert not update_or_check_readme(rm, "doc", doc_badge, check_only=True)
        with contextlib.redirect_stdout(io.StringIO()):
            assert update_or_check_readme(rm, "doc", doc_badge, check_only=False)
            assert update_or_check_readme(rm, "doc", doc_badge, check_only=True)

        with contextlib.redirect_stderr(io.StringIO()), tc.assertRaises(SystemExit):
            main([])

        other_sum = tmp / "other_sum.json"
        other_sum.write_text(
            json.dumps(
                {
                    "data": [
                        {
                            "totals": {
                                "functions": {"covered": 5, "count": 10},
                                "lines": {"covered": 5, "count": 10},
                                "branches": {"covered": 5, "count": 10},
                                "regions": {"covered": 5, "count": 10},
                            }
                        }
                    ]
                }
            ),
            encoding="utf-8",
        )
        saved_cwd = pathlib.Path.cwd()
        try:
            with (
                unittest.mock.patch.object(
                    sys.modules[__name__],
                    "compute_doc_coverage",
                    return_value=(10, 10, []),
                ),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                assert main(["--metric", "doc", "--verify-strict-100"]) == 0
                assert (
                    main(
                        [
                            "--metric",
                            "doc",
                            "--verify-strict-100",
                            "--clippy-json",
                            str(clippy_file),
                            "--doc-summary-json",
                            str(doc_cache_file),
                            "--write-doc-summary-json",
                            str(doc_cache_file),
                        ]
                    )
                    == 0
                )
                assert (
                    main(
                        [
                            "--metric",
                            "test",
                            "--verify-strict-100",
                            "--summary-json",
                            str(sum_file),
                        ]
                    )
                    == 0
                )
                assert main(["--metric", "doc", "--readme", str(rm)]) == 0
                assert (
                    main(
                        [
                            "--metric",
                            "all",
                            "--readme",
                            str(rm),
                            "--summary-json",
                            str(sum_file),
                        ]
                    )
                    == 0
                )
                assert (
                    main(
                        [
                            "--metric",
                            "test",
                            "--readme",
                            str(rm),
                            "--summary-json",
                            str(tmp / "other_sum.json"),
                            "--check",
                        ]
                    )
                    == 1
                )
            with (
                unittest.mock.patch.object(
                    sys.modules[__name__],
                    "compute_doc_coverage",
                    return_value=(9, 10, ["missing item doc"]),
                ),
                contextlib.redirect_stderr(io.StringIO()),
            ):
                assert main(["--metric", "doc", "--verify-strict-100"]) == 1
                assert (
                    main(
                        [
                            "--metric",
                            "test",
                            "--verify-strict-100",
                            "--summary-json",
                            str(other_sum),
                        ]
                    )
                    == 1
                )
        finally:
            os.chdir(saved_cwd)

    print("update-readme-shields.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for computing coverage metrics and updating `README.md` shields.

    Args:
        argv: Optional CLI argument sequence excluding `argv[0]`.

    Returns:
        Process exit status (`0` on success, `1` on failure).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--metric",
        choices=("doc", "test", "all"),
        default=None,
        help="Coverage shield metric to compute and update.",
    )
    parser.add_argument(
        "--readme",
        default="README.md",
        help="Path to README.md relative to repository root.",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify README.md shield(s) are already up to date without modifying files.",
    )
    parser.add_argument(
        "--verify-strict-100",
        action="store_true",
        help="Exit non-zero if documentation coverage has any undocumented item/parameter.",
    )
    parser.add_argument(
        "--summary-json",
        default=None,
        help="Optional path to precomputed cargo llvm-cov --json --summary-only output.",
    )
    parser.add_argument(
        "--clippy-json",
        default=None,
        help="Optional path to pre-captured cargo clippy --message-format=json output.",
    )
    parser.add_argument(
        "--trust-prior-clippy",
        action="store_true",
        help="Skip spawning duplicate cargo clippy when a prior strict Clippy gate already passed.",
    )
    parser.add_argument(
        "--doc-summary-json",
        default=None,
        help="Optional path to cached doc-coverage summary JSON to reuse without re-scanning.",
    )
    parser.add_argument(
        "--write-doc-summary-json",
        default=None,
        help="Optional path where computed doc-coverage summary JSON will be written.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic branch-complete unit self-tests and exit.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()
    if args.metric is None:
        parser.error("the following arguments are required: --metric")

    root = pathlib.Path(__file__).resolve().parent.parent
    os.chdir(root)
    env_copy = dict(os.environ)
    configure_llvm_mlir_env(env_copy)
    os.environ.update(env_copy)
    readme_arg = pathlib.Path(args.readme)
    readme_path = readme_arg if readme_arg.is_absolute() else root / readme_arg
    clippy_json_path = pathlib.Path(args.clippy_json) if args.clippy_json else None
    doc_sum_in = pathlib.Path(args.doc_summary_json) if args.doc_summary_json else None
    doc_sum_out = pathlib.Path(args.write_doc_summary_json) if args.write_doc_summary_json else None

    if args.verify_strict_100:
        if args.metric in ("doc", "all"):
            doc_cov, doc_tot, errors = compute_doc_coverage(
                root,
                clippy_json_path=clippy_json_path,
                trust_prior_clippy=bool(args.trust_prior_clippy),
                doc_summary_json=doc_sum_in,
                write_doc_summary_json=doc_sum_out,
            )
            if errors or doc_cov != doc_tot:
                for err in errors:
                    print(err, file=sys.stderr)
                return 1
        if args.metric in ("test", "all"):
            summary_path = pathlib.Path(args.summary_json) if args.summary_json else None
            test_cov, test_tot = compute_test_coverage(root, summary_path)
            if test_tot == 0 or test_cov != test_tot:
                print(
                    f"Strict 100% test coverage check failed: {test_cov}/{test_tot}",
                    file=sys.stderr,
                )
                return 1
        return 0

    ok = True
    if args.metric in ("doc", "all"):
        doc_cov, doc_tot, _ = compute_doc_coverage(
            root,
            clippy_json_path=clippy_json_path,
            trust_prior_clippy=bool(args.trust_prior_clippy),
            doc_summary_json=doc_sum_in,
            write_doc_summary_json=doc_sum_out,
        )
        doc_shield = build_shield_markdown("doc", doc_cov, doc_tot)
        print(f"doc coverage: {doc_cov}/{doc_tot} -> {doc_shield}")
        ok = update_or_check_readme(readme_path, "doc", doc_shield, args.check) and ok

    if args.metric in ("test", "all"):
        summary_path = pathlib.Path(args.summary_json) if args.summary_json else None
        test_cov, test_tot = compute_test_coverage(root, summary_path)
        test_shield = build_shield_markdown("test", test_cov, test_tot)
        print(f"test coverage: {test_cov}/{test_tot} -> {test_shield}")
        ok = update_or_check_readme(readme_path, "test", test_shield, args.check) and ok

    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
