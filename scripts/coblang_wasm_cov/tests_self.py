# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete deterministic self-tests for `coblang_wasm_cov` and `wasm_guest_coverage.py`."""

from __future__ import annotations

import io
import json
import os
import runpy
import struct
import sys
import tempfile
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path

import wasm_guest_coverage

from coblang_wasm_cov.profraw_merge import (
    REPO_ROOT,
    CommandOutcome,
    CommandRunner,
    append_prf_names_custom_section,
    compute_wrapped_rustc_cmd,
    decode_uleb128,
    default_command_runner,
    encode_uleb128,
    extract_core_wasm_module,
    extract_profraw_names,
)
from coblang_wasm_cov.region_mapper import (
    LlvmCovExportJson,
    compute_line_counts_from_segments,
    normalize_tracked_rel_path,
    parse_llvm_cov_export,
    verify_100_percent_coverage,
)
from coblang_wasm_cov.runner import (
    build_wasm_target_runner,
    detect_profraw_version,
    discover_toolchain_paths,
    ensure_host_cov_json,
    run_coverage_verification,
    run_wasm_target_modes,
)


def main(
    argv: Sequence[str] | None = None,
    runner: CommandRunner = default_command_runner,
    exec_fn: Callable[[str, list[str]], object] = os.execvp,
    repo_root: Path = REPO_ROOT,
    out_stream: io.TextIOBase | None = None,
) -> int:
    """Forwards CLI test calls to `wasm_guest_coverage.main`.

    Args:
        argv: CLI arguments under test.
        runner: Subprocess execution callback.
        exec_fn: Process replacement callback.
        repo_root: Synthetic repository root directory.
        out_stream: Output text stream.

    Returns:
        CLI exit status code.
    """
    return wasm_guest_coverage.main(
        argv=argv,
        runner=runner,
        exec_fn=exec_fn,
        repo_root=repo_root,
        out_stream=out_stream,
    )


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
    fn: Callable[[], object],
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
        encode_uleb128(0) == b"\x00" and decode_uleb128(encode_uleb128(16385), 0) == (16385, 3),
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
    _check(extract_core_wasm_module(comp_fb) == core_plain, "Expected fallback core module")

    raw11 = _make_synthetic_profraw(11, b"fn_a", is_64=True)
    raw10 = _make_synthetic_profraw(10, b"fn_b_123", is_64=False)
    _check(
        extract_profraw_names(raw11) == b"fn_a" and extract_profraw_names(raw10) == b"fn_b_123",
        "extract_profraw_names mismatch",
    )
    appended = append_prf_names_custom_section(comp_both, b"fn_a")
    _check(
        appended.startswith(b"\x00asm\x01\x00\x00\x00") and b"__llvm_prf_names" in appended,
        "Custom section append mismatch",
    )

    c_host = compute_wrapped_rustc_cmd(["rustc", "--crate-name", "coblang_rt"])
    c_print = compute_wrapped_rustc_cmd(["rustc", "--target=wasm32-wasip1", "--crate-name=coblang_rt", "--print=cfg"])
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
        "-C" not in c_host and "-C" not in c_print and "-C" not in c_ex and "instrument-coverage" in c_rt,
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

        host_json: LlvmCovExportJson = {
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
        wasm_bad_json: LlvmCovExportJson = {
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
    p2_dir = repo / ".wasm-cache" / "wasi-sdk" / "wasi-sdk-25" / "share" / "wasi-sysroot" / "lib" / "wasm32-wasip2"
    adapter = repo / ".wasm-cache" / "adapters" / "wasi_snapshot_preview1.command.wasm"
    sysroot = repo / "fake_sysroot"
    llvm_bin = sysroot / "lib" / "rustlib" / "aarch64-apple-darwin" / "bin"
    wt_exe = wt.with_suffix(".exe")
    for d in (wt.parent, p2_dir, adapter.parent, llvm_bin):
        d.mkdir(parents=True, exist_ok=True)
    for f in (wt, wt_exe, adapter, llvm_bin / "llvm-profdata", llvm_bin / "llvm-cov"):
        f.write_bytes(b"bin")
        f.chmod(0o755)

    clean_cov: LlvmCovExportJson = {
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
            return CommandOutcome(0, b"rustc 1.95.0-nightly\nhost: aarch64-apple-darwin\n", b"")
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
            w_out = Path(env["CARGO_TARGET_DIR"]) / tgt / "debug" / "examples" / "wasm_guest_cov_runner.wasm"
            w_out.parent.mkdir(parents=True, exist_ok=True)
            w_out.write_bytes(core_wasm)
            return CommandOutcome(0, b"", b"")
        if exe == "wasmtime":
            joined = " ".join(cmd)
            rc = 15 if "exit-sigterm" in joined else (11 if "exit-sighandler" in joined else 0)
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
    rc_ok = run_coverage_verification(repo, None, None, None, False, fake_runner, out_buf)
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
    rc_fail = run_coverage_verification(repo, host_file, custom_work, custom_work / "tgt", True, fake_runner, fail_buf)
    rc_fail_again = run_coverage_verification(
        repo, host_file, custom_work, custom_work / "tgt", True, fake_runner, fail_buf
    )
    _check(
        rc_fail == 1 and rc_fail_again == 1 and custom_work.exists(),
        "Expected failure exit 1 and preserved work_dir",
    )

    real_out = default_command_runner([sys.executable, "-c", "pass"], os.environ, None, b"")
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

    def bad_runner(
        _c: Sequence[str],
        _e: Mapping[str, str],
        _d: Path | None,
        _i: bytes | None,
    ) -> CommandOutcome:
        """Simulates a failing subprocess command returning exit code 1.

        Args:
            _c: Command argument sequence.
            _e: Environment mapping.
            _d: Working directory.
            _i: Optional stdin bytes.

        Returns:
            Failing `CommandOutcome` with exit status 1.
        """
        return CommandOutcome(1, b"", b"boom")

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
                CommandOutcome(1, b"", b"run_err") if Path(c[0]).name == "probe_bin" else base_runner(c, e, d, i)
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
        lambda: build_wasm_target_runner("wasm32-wasip1", tools, work, work / "w.sh", {}, bad_runner),
        "wasm_build_err",
    )
    wasm_f = work / "dummy.wasm"
    wasm_f.write_bytes(b"\x00asm\x01\x00\x00\x00")
    _expect_raises(
        RuntimeError,
        lambda: run_wasm_target_modes("wasm32-wasip1", wasm_f, 11, tools, work, {}, bad_runner),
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
                CommandOutcome(1, b"", b"merge_fail") if Path(c[0]).name == "llvm-profdata" else base_runner(c, e, d, i)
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
                CommandOutcome(1, b"", b"cov_fail") if Path(c[0]).name == "llvm-cov" else base_runner(c, e, d, i)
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
    runpy.run_path(
        str(Path(__file__).resolve().parent.parent / "wasm_guest_coverage.py"), run_name="_wasm_guest_cov_import_probe"
    )
    return 0
