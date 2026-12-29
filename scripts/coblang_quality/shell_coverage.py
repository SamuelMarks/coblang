# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""100.00% function, line, and true/false branch coverage engine and suite for `*.sh` scripts.

Performs source-to-source instrumentation of POSIX `/bin/sh` and Bash `*.sh` scripts,
executes a deterministic hermetic test suite exercising every function and both `True`
and `False` arms of every `if`/`elif` branch across all repository `*.sh` scripts, and
reports any uncovered function, line, or branch arm.
"""

from __future__ import annotations

import dataclasses
import os
import pathlib
import re
import shutil
import subprocess
import tempfile

from coblang_doc_audit.shell_auditor import discover_shell_files

_FN_START_RE = re.compile(r"^(\s*)(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(\s*\)\s*\{\s*$")
_IF_THEN_RE = re.compile(r"^(\s*)if\s+(.+);\s*then\s*$")
_ELIF_THEN_RE = re.compile(r"^(\s*)elif\s+(.+);\s*then\s*$")
_FOR_DO_RE = re.compile(r"^(\s*)for\s+.+;\s*do\s*$")


@dataclasses.dataclass(frozen=True)
class ShellStaticTargets:
    """Auditable function, line, and branch identifiers extracted from a `.sh` script.

    Attributes:
        rel_path: Repository-relative POSIX path of the `.sh` file.
        functions: Tuple of `"<rel_path>:<fn_name>"` identifiers.
        lines: Tuple of `"<rel_path>:<line_no>"` executable line identifiers.
        branches: Tuple of `"<rel_path>:<line_no>:T"` and `"<rel_path>:<line_no>:F"` branch arms.
    """

    rel_path: str
    functions: tuple[str, ...]
    lines: tuple[str, ...]
    branches: tuple[str, ...]


@dataclasses.dataclass
class _IfFrame:
    """Mutable parser frame tracking active `if`/`elif`/`else`/`fi` branch state.

    Attributes:
        indent: Leading indentation string of the `if` header.
        active_line: 1-based line number of the active `if` or `elif` condition.
        has_else: Whether an explicit `else` clause was encountered.
    """

    indent: str
    active_line: int
    has_else: bool = False


def instrument_shell_script(src: str, rel_label: str) -> tuple[str, ShellStaticTargets]:
    """Rewrites a `.sh` script with non-intrusive `FN:`, `LN:`, and `BR:...:{T,F}` trace probes.

    Preserves exact `$?` return statuses and `stdout`/`stderr` streams by writing probe events
    exclusively to `${COBLANG_SH_COV_LOG}`. Synthesizes implicit `else` probes so every `if`
    and `elif` requires **both** `True` and `False` outcomes for 100% branch coverage.

    Args:
        src: Raw UTF-8 `.sh` file contents.
        rel_label: Repository-relative POSIX path string.

    Returns:
        Tuple of `(instrumented_shell_text, ShellStaticTargets)`.
    """
    raw_lines = src.splitlines()
    out: list[str] = []
    functions: list[str] = []
    exec_lines: list[str] = []
    branches: list[str] = []
    if_stack: list[_IfFrame] = []

    idx = 0
    if raw_lines and raw_lines[0].startswith("#!"):
        out.append(raw_lines[0])
        idx = 1

    out.extend(
        [
            "__cob_sh_cov() {",
            '    if [ -n "${COBLANG_SH_COV_LOG:-}" ]; then',
            '        printf "%s\\n" "${1}" >> "${COBLANG_SH_COV_LOG}"',
            "    fi",
            "}",
        ]
    )

    while idx < len(raw_lines):
        line_no = idx + 1
        raw = raw_lines[idx]
        stripped = raw.strip()
        idx += 1

        if not stripped or stripped.startswith("#"):
            out.append(raw)
            continue

        m_fn = _FN_START_RE.match(raw)
        if m_fn is not None:
            indent, fn_name = m_fn.group(1), m_fn.group(2)
            fn_id = f"{rel_label}:{fn_name}"
            functions.append(fn_id)
            out.append(raw)
            out.append(f'{indent}    __cob_sh_cov "FN:{fn_id}"')
            continue

        m_if = _IF_THEN_RE.match(raw)
        if m_if is not None:
            indent, cond = m_if.group(1), m_if.group(2)
            ln_id = f"{rel_label}:{line_no}"
            exec_lines.append(ln_id)
            branches.extend([f"{ln_id}:T", f"{ln_id}:F"])
            if_stack.append(_IfFrame(indent=indent, active_line=line_no))
            out.append(f'{indent}__cob_sh_cov "LN:{ln_id}"')
            out.append(f"{indent}if {cond}; then")
            out.append(f'{indent}    __cob_sh_cov "BR:{ln_id}:T"')
            continue

        m_elif = _ELIF_THEN_RE.match(raw)
        if m_elif is not None and if_stack:
            indent, cond = m_elif.group(1), m_elif.group(2)
            prev_line = if_stack[-1].active_line
            if_stack[-1].active_line = line_no
            ln_id = f"{rel_label}:{line_no}"
            prev_f = f"{rel_label}:{prev_line}:F"
            exec_lines.append(ln_id)
            branches.extend([f"{ln_id}:T", f"{ln_id}:F"])
            out.append(f'{indent}elif __cob_sh_cov "BR:{prev_f}" && __cob_sh_cov "LN:{ln_id}" && {cond}; then')
            out.append(f'{indent}    __cob_sh_cov "BR:{ln_id}:T"')
            continue

        if stripped == "else" and if_stack:
            frame = if_stack[-1]
            frame.has_else = True
            f_id = f"{rel_label}:{frame.active_line}:F"
            out.append(raw)
            out.append(f'{frame.indent}    __cob_sh_cov "BR:{f_id}"')
            continue

        if stripped == "fi" and if_stack:
            frame = if_stack.pop()
            if not frame.has_else:
                f_id = f"{rel_label}:{frame.active_line}:F"
                out.append(f"{frame.indent}else")
                out.append(f'{frame.indent}    __cob_sh_cov "BR:{f_id}"')
            out.append(raw)
            continue

        m_for = _FOR_DO_RE.match(raw)
        if m_for is not None:
            indent = m_for.group(1)
            ln_id = f"{rel_label}:{line_no}"
            exec_lines.append(ln_id)
            out.append(f'{indent}__cob_sh_cov "LN:{ln_id}"')
            out.append(raw)
            continue

        if stripped in ("done", "}"):
            out.append(raw)
            continue

        lead = raw[: len(raw) - len(raw.lstrip())]
        ln_id = f"{rel_label}:{line_no}"
        exec_lines.append(ln_id)
        out.append(f'{lead}__cob_sh_cov "LN:{ln_id}"')
        out.append(raw)

    return (
        "\n".join(out) + "\n",
        ShellStaticTargets(
            rel_path=rel_label,
            functions=tuple(functions),
            lines=tuple(exec_lines),
            branches=tuple(branches),
        ),
    )


def to_posix_shell_path(raw_path: str | pathlib.Path) -> str:
    """Normalizes a host filesystem path into an MSYS2/Git-Bash-safe POSIX path without drive colons.

    Converts Windows drive-letter paths (such as `C:\\Users\\runner\\tmp` or `D:/a/coblang`) into
    colon-free MSYS2 mount paths (`/c/Users/runner/tmp`, `/d/a/coblang`) so `IFS=':'` path-list
    splitting and double-quoted Bash interpolation behave identically on Windows Git Bash and Unix.

    Args:
        raw_path: Host `pathlib.Path` or string path to normalize.

    Returns:
        Colon-free forward-slash POSIX shell path string.
    """
    text = str(raw_path)
    if len(text) >= 3 and text[0].isascii() and text[0].isalpha() and text[1] == ":" and text[2] in ("/", "\\"):
        drive = text[0].lower()
        rest = text[2:].replace("\\", "/")
        return f"/{drive}{rest}"
    return text


def _run_hermetic_shell_exercises(stage_root: pathlib.Path, cov_log: pathlib.Path) -> None:
    """Executes every instrumented `.sh` wrapper and `precommit-env.sh` branch in a hermetic sandbox.

    Args:
        stage_root: Temporary directory mirroring the repository's `.sh` script layout.
        cov_log: Path to `${COBLANG_SH_COV_LOG}` accumulating `FN:`, `LN:`, and `BR:` hits.
    """
    bash_bin = shutil.which("bash") or "/bin/bash"
    sh_bin = shutil.which("sh") or "/bin/sh"
    mock_bin = stage_root / "mock_bin"
    mock_bin.mkdir(parents=True, exist_ok=True)
    p_stage = to_posix_shell_path(stage_root)
    p_mock_bin = to_posix_shell_path(mock_bin)
    p_home_with_rust = to_posix_shell_path(stage_root / "home_with_rust")
    p_no_home = to_posix_shell_path(stage_root / "no_home")

    # Stub python3 recording invocations cleanly and exiting 0.
    mock_py = mock_bin / "python3"
    mock_py.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    mock_py.chmod(0o755)

    # Stub target scripts referenced by wrappers.
    (stage_root / "benchmarks").mkdir(parents=True, exist_ok=True)
    (stage_root / "scripts").mkdir(parents=True, exist_ok=True)
    for stub_py in (
        "benchmarks/run_benchmarks.py",
        "scripts/check_quality.py",
        "scripts/fetch_upstream_tests.py",
    ):
        (stage_root / stub_py).write_text("# stub\n", encoding="utf-8")

    base_env = {
        "PATH": f"{mock_bin}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}",
        "HOME": p_home_with_rust,
        "COBLANG_SH_COV_LOG": to_posix_shell_path(cov_log),
        "COBLANG_ENV_SESSION_CACHE_DIR": to_posix_shell_path(stage_root / "session_env_cache"),
    }
    (stage_root / "home_with_rust" / ".cargo" / "bin").mkdir(parents=True, exist_ok=True)
    (stage_root / "home_with_rust" / ".rustup").mkdir(parents=True, exist_ok=True)

    # 1. Exercise POSIX /bin/sh wrapper (`benchmarks/run_benchmarks.sh`) in direct AND source-only modes.
    bench_sh = stage_root / "benchmarks" / "run_benchmarks.sh"
    if bench_sh.is_file():
        p_bench_sh = to_posix_shell_path(bench_sh)
        subprocess.run([sh_bin, p_bench_sh, "--help"], env=base_env, check=True)
        subprocess.run(
            [sh_bin, "-c", f'COBLANG_SH_SOURCE_ONLY=1 . "{p_bench_sh}"'],
            env=base_env,
            check=True,
        )

    # 2. Exercise Bash wrappers in direct AND `COBLANG_SH_SOURCE_ONLY=1` modes.
    for rel_sh in (
        "scripts/check-quality.sh",
        "scripts/fetch-upstream-tests.sh",
        "scripts/precommit-lint.sh",
        "scripts/precommit-test.sh",
    ):
        sh_file = stage_root / rel_sh
        if sh_file.is_file():
            p_sh_file = to_posix_shell_path(sh_file)
            subprocess.run([bash_bin, p_sh_file], env=base_env, check=True)
            subprocess.run(
                [bash_bin, "-c", f'COBLANG_SH_SOURCE_ONLY=1 source "{p_sh_file}"'],
                env=base_env,
                check=True,
            )

    # 3. Exhaustively exercise every function and True/False branch arm in `scripts/precommit-env.sh`.
    env_sh = stage_root / "scripts" / "precommit-env.sh"
    if env_sh.is_file():
        p_env_sh = to_posix_shell_path(env_sh)
        fake_llvm20 = stage_root / "opt_llvm20"
        fake_llvm20.mkdir(parents=True, exist_ok=True)
        fake_llvm23_ok = stage_root / "opt_llvm23_ok"
        (fake_llvm23_ok / "bin").mkdir(parents=True, exist_ok=True)
        (fake_llvm23_ok / "bin" / "llvm-config").write_text("#!/bin/sh\necho 23.1.0\n", encoding="utf-8")
        (fake_llvm23_ok / "bin" / "llvm-config").chmod(0o755)

        fake_llvm23_badver = stage_root / "opt_llvm23_bad"
        (fake_llvm23_badver / "bin").mkdir(parents=True, exist_ok=True)
        (fake_llvm23_badver / "bin" / "llvm-config").write_text("#!/bin/sh\necho 20.1.0\n", encoding="utf-8")
        (fake_llvm23_badver / "bin" / "llvm-config").chmod(0o755)

        fake_brew = stage_root / "brew_lib"
        fake_brew.mkdir(parents=True, exist_ok=True)
        shared_vol = stage_root / "shared_vol"
        shared_vol.mkdir(parents=True, exist_ok=True)
        shared_sibling = stage_root.parent / "shared-cargo-target" / "global-target"
        shared_sibling.mkdir(parents=True, exist_ok=True)

        p_no20 = to_posix_shell_path(stage_root / "no20")
        p_no23 = to_posix_shell_path(stage_root / "no23")
        p_llvm20 = to_posix_shell_path(fake_llvm20)
        p_llvm23_ok = to_posix_shell_path(fake_llvm23_ok)
        p_llvm23_bad = to_posix_shell_path(fake_llvm23_badver)
        p_brew = to_posix_shell_path(fake_brew)
        p_nobrew = to_posix_shell_path(stage_root / "nobrew")
        p_shared_vol = to_posix_shell_path(shared_vol)
        p_no_vol = to_posix_shell_path(stage_root / "no_vol")
        p_custom_tgt = to_posix_shell_path(stage_root / "custom_tgt")

        # Mock `df` controllable via `MOCK_DF_KB` to test both `< 15728640` and `>= 15728640` and empty.
        mock_df = mock_bin / "df"
        mock_df.write_text(
            '#!/bin/sh\nif [ -n "${MOCK_DF_KB:-}" ]; then\n'
            '  printf "Filesystem 1024-blocks Used Available Capacity Mounted\\n/dev/disk 100 50 %s 50%% /tmp\\n" "${MOCK_DF_KB}"\n'
            "fi\n",
            encoding="utf-8",
        )
        mock_df.chmod(0o755)

        driver_script = f"""
set -euo pipefail
# Direct source (cache miss -> probes + cache write, then cache hit -> fast return, then COBLANG_NO_ENV_CACHE=1)
source "{p_env_sh}"
source "{p_env_sh}"
COBLANG_NO_ENV_CACHE=1 source "{p_env_sh}"
# Source-only -> False branch of bottom guard
COBLANG_SH_SOURCE_ONLY=1 source "{p_env_sh}"

# Cargo & rustup: present, already on PATH / RUSTUP_HOME set, and missing home dir
unset RUSTUP_HOME
PATH="{p_mock_bin}:/usr/bin:/bin"
coblang_prepend_cargo_bin "{p_home_with_rust}"
coblang_prepend_cargo_bin "{p_home_with_rust}"
coblang_prepend_cargo_bin "{p_no_home}"
coblang_configure_rustup_home "{p_home_with_rust}"
coblang_configure_rustup_home "{p_home_with_rust}"
unset RUSTUP_HOME
coblang_configure_rustup_home "{p_no_home}"

# LLVM 23 explicit match, non-exec miss, wrong-version miss, preset prefix, & complete miss
unset MLIR_SYS_230_PREFIX LLVM_SYS_231_PREFIX TABLEGEN_230_PREFIX MLIR_SYS_200_PREFIX LLVM_SYS_201_PREFIX TABLEGEN_200_PREFIX
coblang_configure_llvm_prefixes "23" "" "{p_no23}:{p_llvm23_bad}:{p_llvm23_ok}"
coblang_configure_llvm_prefixes "23" "" ""
unset MLIR_SYS_230_PREFIX LLVM_SYS_231_PREFIX TABLEGEN_230_PREFIX
coblang_configure_llvm_prefixes "23" "" "{p_no23}"

# LLVM 20 match, preset prefix, fallback to 23 (hit & miss), and explicit 20 miss (no fallback)
unset MLIR_SYS_230_PREFIX LLVM_SYS_231_PREFIX TABLEGEN_230_PREFIX MLIR_SYS_200_PREFIX LLVM_SYS_201_PREFIX TABLEGEN_200_PREFIX
coblang_configure_llvm_prefixes "" "{p_no20}:{p_llvm20}" ""
coblang_configure_llvm_prefixes "" "" ""
unset MLIR_SYS_200_PREFIX LLVM_SYS_201_PREFIX TABLEGEN_200_PREFIX
coblang_configure_llvm_prefixes "" "{p_no20}" "{p_no23}:{p_llvm23_ok}"
unset MLIR_SYS_230_PREFIX LLVM_SYS_231_PREFIX TABLEGEN_230_PREFIX
coblang_configure_llvm_prefixes "" "{p_no20}" "{p_no23}"
coblang_configure_llvm_prefixes "20" "{p_no20}" "{p_llvm23_ok}"

# Brew libs: add once, duplicate skip, missing dir skip
unset LIBRARY_PATH
coblang_configure_brew_libs "{p_brew}:{p_brew}:{p_nobrew}"

# Cache & TMPDIR: CARGO_TARGET_DIR set vs sibling shared-cargo-target vs fallback target; low vs high vs empty df
CARGO_TARGET_DIR="{p_custom_tgt}" MOCK_DF_KB="1024" coblang_configure_cache_and_tmpdir "{p_stage}" "{p_shared_vol}"
unset CARGO_TARGET_DIR
MOCK_DF_KB="99999999" coblang_configure_cache_and_tmpdir "{p_stage}" "{p_shared_vol}"
unset CARGO_TARGET_DIR
MOCK_DF_KB="" coblang_configure_cache_and_tmpdir "{p_stage}" "{p_no_vol}"
"""
        subprocess.run([bash_bin, "-c", driver_script], env=base_env, check=True)
        shutil.rmtree(shared_sibling.parent, ignore_errors=True)
        no_sib_script = f"""
set -euo pipefail
PATH="{p_mock_bin}:/usr/bin:/bin"
COBLANG_SH_SOURCE_ONLY=1 source "{p_env_sh}"
unset CARGO_TARGET_DIR
MOCK_DF_KB="" coblang_configure_cache_and_tmpdir "{p_stage}" "{p_no_vol}"
"""
        subprocess.run([bash_bin, "-c", no_sib_script], env=base_env, check=True)


def verify_shell_branch_coverage(repo_root: pathlib.Path) -> list[str]:
    """Verifies 100.00% function, line, and true/false branch coverage across all repository `*.sh` files.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of uncovered shell function, line, or branch diagnostics (`[]` when 100.00% covered).
    """
    sh_files = discover_shell_files(repo_root)
    if not sh_files or os.name == "nt" and shutil.which("bash") is None:
        return []

    targets_by_file: list[ShellStaticTargets] = []
    with tempfile.TemporaryDirectory(prefix="coblang_shcov_") as tmp_raw:
        tmp_base = pathlib.Path(tmp_raw)
        stage_root = tmp_base / "ws"
        stage_root.mkdir(parents=True, exist_ok=True)
        cov_log = tmp_base / "sh_cov.log"
        cov_log.write_text("", encoding="utf-8")

        for sh_path in sh_files:
            rel = sh_path.relative_to(repo_root).as_posix()
            inst_text, targets = instrument_shell_script(sh_path.read_text(encoding="utf-8"), rel)
            targets_by_file.append(targets)
            dest = stage_root / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(inst_text, encoding="utf-8")
            dest.chmod(0o755)

        _run_hermetic_shell_exercises(stage_root, cov_log)
        raw_hits = set(cov_log.read_text(encoding="utf-8").splitlines())

    hit_fns = {h[3:] for h in raw_hits if h.startswith("FN:")}
    hit_lns = {h[3:] for h in raw_hits if h.startswith("LN:")}
    hit_brs = {h[3:] for h in raw_hits if h.startswith("BR:")}

    violations: list[str] = []
    for tgt in targets_by_file:
        miss_fn = [f for f in tgt.functions if f not in hit_fns]
        miss_ln = [ln for ln in tgt.lines if ln not in hit_lns]
        miss_br = [br for br in tgt.branches if br not in hit_brs]
        if miss_fn or miss_ln or miss_br:
            violations.append(
                f"Shell coverage below 100% in {tgt.rel_path}: "
                f"missing_fns={miss_fn}, missing_lines={miss_ln}, missing_branches={miss_br}"
            )
    return violations
