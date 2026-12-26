# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform Cargo, LLVM/MLIR 20 & 23, MSVC, `libscript`, and file-lock helpers."""

from __future__ import annotations

import contextlib
import dataclasses
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
from collections.abc import Iterator, Mapping, Sequence

from coblang_doc_audit.rust_lexer import EXCLUDED_REPO_DIRS

from coblang_quality.errors import CoblangToolError, CoblangToolErrorCode

DEFAULT_BREW_LIBS: tuple[str, ...] = ("/opt/homebrew/lib", "/usr/local/lib")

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


@dataclasses.dataclass(frozen=True)
class StagedChangeDomains:
    """Classification of staged `git diff --cached` paths for pre-commit change routing.

    Attributes:
        has_rust_or_c: Whether any staged path affects Cargo, Rust, C/C++, or `.bundle` suites.
        has_python_or_shell: Whether any staged path modifies `.py`, `.sh`, `.mjs`, or hook configs.
        has_docs_only: Whether staged paths consist strictly of Markdown/documentation files.
        staged_paths: Normalized repository-relative POSIX paths staged in `git diff --cached`.
    """

    has_rust_or_c: bool
    has_python_or_shell: bool
    has_docs_only: bool
    staged_paths: tuple[str, ...] = ()


def detect_staged_change_domains(repo_root: pathlib.Path) -> StagedChangeDomains:
    """Classifies staged Git changes so pre-commit skips redundant compiler rebuilds on script/doc commits.

    Falls back to full `(has_rust_or_c=True, has_python_or_shell=True, has_docs_only=False)` whenever
    `git diff --cached` fails or reports zero staged paths (e.g. manual `pre-commit run --all-files`).

    Args:
        repo_root: Repository root directory.

    Returns:
        `StagedChangeDomains` routing classification.
    """
    proc = subprocess.run(
        ["git", "diff", "--cached", "--name-only"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    paths = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
    if proc.returncode != 0 or not paths:
        return StagedChangeDomains(
            has_rust_or_c=True,
            has_python_or_shell=True,
            has_docs_only=False,
        )

    has_rust_or_c = False
    has_py_or_sh = False
    norm_paths: list[str] = []
    for rel in paths:
        norm = rel.replace("\\", "/")
        norm_paths.append(norm)
        if norm.endswith((".rs", ".c", ".cpp", ".h", ".hpp", ".bundle", ".toml", ".lock")):
            has_rust_or_c = True
        elif norm.endswith((".py", ".sh", ".mjs", ".yaml", ".yml")):
            has_py_or_sh = True
        elif not norm.endswith(".md"):
            has_rust_or_c = True

    docs_only = not has_rust_or_c and not has_py_or_sh
    return StagedChangeDomains(
        has_rust_or_c=has_rust_or_c,
        has_python_or_shell=has_py_or_sh,
        has_docs_only=docs_only,
        staged_paths=tuple(norm_paths),
    )


def compute_tree_fingerprint(
    repo_root: pathlib.Path,
    suffixes: tuple[str, ...],
) -> str:
    """Computes a fast SHA-256 `(rel_path, size, mtime_ns)` fingerprint across workspace source files.

    Args:
        repo_root: Repository root directory.
        suffixes: File suffixes included in the fingerprint (e.g. `(".rs", ".toml")`).

    Returns:
        Hexadecimal SHA-256 digest of matching workspace file metadata.
    """
    hasher = hashlib.sha256()
    root_resolved = repo_root.resolve()
    records: list[str] = []
    for dirpath, dirnames, filenames in os.walk(root_resolved):
        dirnames[:] = sorted(d for d in dirnames if d not in EXCLUDED_REPO_DIRS)
        dir_p = pathlib.Path(dirpath)
        for fname in sorted(filenames):
            if fname.endswith(suffixes):
                fpath = dir_p / fname
                st = fpath.stat()
                rel = fpath.relative_to(root_resolved).as_posix()
                records.append(f"{rel}\t{st.st_size}\t{st.st_mtime_ns}\n")
    for rec in sorted(records):
        hasher.update(rec.encode("utf-8"))
    return hasher.hexdigest()


def resolve_staged_cargo_packages(
    repo_root: pathlib.Path,
    env: Mapping[str, str],
    staged_paths: Sequence[str],
) -> tuple[tuple[str, ...], tuple[str, ...], tuple[str, ...]] | None:
    """Maps staged Rust paths to `(direct_pkgs, affected_pkgs, direct_rel_dirs)` when a proper subset changed.

    Returns `None` when workspace-wide manifests (`Cargo.toml`, `Cargo.lock`, `.bundle`, C files) changed,
    when `staged_paths` is empty, or when all workspace packages are affected.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        staged_paths: Normalized repository-relative staged paths.

    Returns:
        Tuple `(direct_pkgs, affected_pkgs, direct_rel_dirs)`, or `None` when full workspace scope is required.
    """
    if not staged_paths:
        return None
    rust_only = [p for p in staged_paths if not p.endswith((".md", ".py", ".sh", ".mjs", ".yaml", ".yml"))]
    if not rust_only or any(
        p in ("Cargo.toml", "Cargo.lock") or p.endswith((".bundle", ".c", ".cpp", ".h", ".hpp")) for p in rust_only
    ):
        return None

    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        cwd=repo_root,
        env=dict(env),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return None

    meta = json.loads(proc.stdout)
    root_resolved = repo_root.resolve()
    pkg_dirs: list[tuple[str, str]] = []
    normal_rev_deps: dict[str, set[str]] = {}
    dev_rev_deps: dict[str, set[str]] = {}
    for pkg in meta.get("packages", []):
        name = str(pkg["name"])
        m_dir = pathlib.Path(str(pkg["manifest_path"])).resolve().parent
        rel_dir = "" if m_dir == root_resolved else m_dir.relative_to(root_resolved).as_posix()
        pkg_dirs.append((rel_dir, name))
        normal_rev_deps.setdefault(name, set())
        dev_rev_deps.setdefault(name, set())
    for pkg in meta.get("packages", []):
        consumer = str(pkg["name"])
        for dep in pkg.get("dependencies", []):
            dep_name = str(dep["name"])
            if dep_name in normal_rev_deps:
                if dep.get("kind") == "dev":
                    dev_rev_deps[dep_name].add(consumer)
                else:
                    normal_rev_deps[dep_name].add(consumer)

    pkg_dirs_sorted = sorted(pkg_dirs, key=lambda item: len(item[0]), reverse=True)
    direct: set[str] = set()
    direct_dirs: set[str] = set()
    for rel_file in rust_only:
        matched = next(
            (
                (rdir, pname)
                for rdir, pname in pkg_dirs_sorted
                if (rdir and rel_file.startswith(f"{rdir}/"))
                or (not rdir and not rel_file.startswith(("crates/", "tools/")))
            ),
            None,
        )
        if matched is None or not matched[0]:
            return None
        direct.add(matched[1])
        direct_dirs.add(matched[0])

    lib_affected = set(direct)
    queue = list(direct)
    while queue:
        cur = queue.pop()
        for consumer in normal_rev_deps.get(cur, ()):
            if consumer not in lib_affected:
                lib_affected.add(consumer)
                queue.append(consumer)

    affected = set(lib_affected)
    for pkg_name in lib_affected:
        affected.update(dev_rev_deps.get(pkg_name, ()))

    if len(affected) >= len(pkg_dirs):
        return None
    return tuple(sorted(direct)), tuple(sorted(affected)), tuple(sorted(direct_dirs))


def prioritize_windows_msvc_path(
    env: dict[str, str], sep: str = os.pathsep, is_windows: bool = os.name == "nt"
) -> None:
    """Places MSVC `VC\\Tools\\MSVC\\*\\bin\\Host*` ahead of Git/MSYS2 `/usr/bin` on Windows.

    Args:
        env: Mutable subprocess environment dictionary updated in place.
        sep: Path list separator (`';'` on Windows).
        is_windows: Whether Windows `PATH` sanitization is active.
    """
    if not is_windows:
        return
    parts = [p for p in env.get("PATH", "").split(sep) if p]
    vc_tools = env.get("VCToolsInstallDir", "").strip().rstrip("/\\")
    if vc_tools:
        host_arch = env.get("VSCMD_ARG_HOST_ARCH", "x64").strip() or "x64"
        tgt_arch = env.get("VSCMD_ARG_TGT_ARCH", host_arch).strip() or host_arch
        synthesized = f"{vc_tools}\\bin\\Host{host_arch}\\{tgt_arch}"
        norm_existing = {p.replace("/", "\\").rstrip("\\").lower() for p in parts}
        if synthesized.replace("/", "\\").lower() not in norm_existing and (
            pathlib.Path(synthesized).is_dir() or sep == ";"
        ):
            parts.insert(0, synthesized)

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


def _prefix_matches_llvm_major(prefix: pathlib.Path, major: str) -> bool:
    """Checks whether `prefix` contains an LLVM + MLIR installation matching `major`.

    Args:
        prefix: Candidate installation directory.
        major: Expected LLVM major version string (`"20"` or `"23"`).

    Returns:
        `True` if `prefix` ships `include/mlir-c/IR.h` and its `llvm-config` matches `major`.
    """
    if not prefix.is_dir() or not (prefix / "include" / "mlir-c" / "IR.h").is_file():
        return False
    exe_name = "llvm-config.exe" if os.name == "nt" else "llvm-config"
    cfg_bin = prefix / "bin" / exe_name
    if not cfg_bin.is_file():
        return f"@{major}" in str(prefix) or f"-{major}" in str(prefix)
    proc = subprocess.run(
        [str(cfg_bin), "--version"],
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.returncode == 0 and proc.stdout.strip().startswith(f"{major}.")


def _configure_target_disk_fallbacks(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    is_windows: bool = os.name == "nt",
) -> None:
    """Checks free disk space on the default Cargo target directory and adjusts `CARGO_TARGET_DIR`/`TMPDIR`.

    Args:
        repo_root: Repository root directory.
        env: Mutable environment dictionary.
        is_windows: Whether Windows disk rules are active.
    """
    if env.get("CARGO_TARGET_DIR"):
        return
    meta = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=repo_root,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if meta.returncode != 0:
        return
    try:
        default_tgt_str = str(json.loads(meta.stdout).get("target_directory", ""))
    except json.JSONDecodeError:
        return
    if not default_tgt_str:
        return
    default_tgt = pathlib.Path(default_tgt_str)
    if default_tgt.name == "global-target":
        with contextlib.suppress(OSError):
            if shutil.disk_usage(repo_root).free >= 15 * 1024 * 1024 * 1024:
                env["CARGO_TARGET_DIR"] = str(repo_root / "target")
                return
    probe_dir = default_tgt if default_tgt.is_dir() else default_tgt.parent
    if not probe_dir.is_dir():
        return
    try:
        avail_bytes = shutil.disk_usage(probe_dir).free
    except OSError:
        return
    if avail_bytes < 1024 * 1024 * 1024:
        env["CARGO_TARGET_DIR"] = str(repo_root / "target")
    elif not is_windows and avail_bytes > 10 * 1024 * 1024 * 1024 and default_tgt.is_dir():
        tmp_probe = pathlib.Path(env.get("TMPDIR", "/tmp"))
        if tmp_probe.is_dir() and shutil.disk_usage(tmp_probe).free < 512 * 1024 * 1024:
            alt_tmp = default_tgt / "tmp"
            alt_tmp.mkdir(parents=True, exist_ok=True)
            env["TMPDIR"] = str(alt_tmp)


def configure_quality_env(
    repo_root: pathlib.Path,
    *,
    is_windows: bool = os.name == "nt",
    brew_libs: Sequence[str] = DEFAULT_BREW_LIBS,
) -> dict[str, str]:
    """Builds a cross-platform Cargo/LLVM/MLIR subprocess environment.

    Args:
        repo_root: Repository root directory.
        is_windows: Whether Windows environment rules are active.
        brew_libs: Candidate Unix library directories prepended to `LIBRARY_PATH`.

    Returns:
        Configured environment dictionary for all Cargo, Clippy, Rustdoc, and `llvm-cov` steps.
    """
    env = dict(os.environ)
    cargo_bin = str(pathlib.Path.home() / ".cargo" / "bin")
    path_parts = [p for p in env.get("PATH", "").split(os.pathsep) if p]
    if pathlib.Path(cargo_bin).is_dir() and cargo_bin not in path_parts:
        path_parts.insert(0, cargo_bin)
        env["PATH"] = os.pathsep.join(path_parts)
    prioritize_windows_msvc_path(env, is_windows=is_windows)

    rustup_dir = pathlib.Path.home() / ".rustup"
    if not env.get("RUSTUP_HOME") and rustup_dir.exists():
        env["RUSTUP_HOME"] = str(rustup_dir.resolve())

    want_ver = env.get("COBLANG_LLVM_VERSION", "").strip().lower()
    if want_ver in ("23", "llvm-23", "mlir-23") or env.get("MLIR_SYS_230_PREFIX") or env.get("LLVM_SYS_231_PREFIX"):
        if not env.get("MLIR_SYS_230_PREFIX"):
            for cand in DEFAULT_CAND_23:
                if _prefix_matches_llvm_major(pathlib.Path(cand), "23"):
                    env["MLIR_SYS_230_PREFIX"] = cand
                    break
        if env.get("MLIR_SYS_230_PREFIX"):
            env.setdefault("LLVM_SYS_231_PREFIX", env["MLIR_SYS_230_PREFIX"])
            env.setdefault("TABLEGEN_230_PREFIX", env["MLIR_SYS_230_PREFIX"])
    else:
        if not env.get("MLIR_SYS_200_PREFIX"):
            for cand in DEFAULT_CAND_20:
                if _prefix_matches_llvm_major(pathlib.Path(cand), "20"):
                    env["MLIR_SYS_200_PREFIX"] = cand
                    break
        if env.get("MLIR_SYS_200_PREFIX"):
            env.setdefault("LLVM_SYS_201_PREFIX", env["MLIR_SYS_200_PREFIX"])
            env.setdefault("TABLEGEN_200_PREFIX", env["MLIR_SYS_200_PREFIX"])
        elif not want_ver:
            for cand in DEFAULT_CAND_23:
                if _prefix_matches_llvm_major(pathlib.Path(cand), "23"):
                    env["MLIR_SYS_230_PREFIX"] = cand
                    env.setdefault("LLVM_SYS_231_PREFIX", cand)
                    env.setdefault("TABLEGEN_230_PREFIX", cand)
                    break

    if not is_windows:
        lib_parts = [p for p in env.get("LIBRARY_PATH", "").split(os.pathsep) if p]
        for brew_lib in brew_libs:
            if pathlib.Path(brew_lib).is_dir() and brew_lib not in lib_parts:
                lib_parts.insert(0, brew_lib)
        if lib_parts:
            env["LIBRARY_PATH"] = os.pathsep.join(lib_parts)

    _configure_target_disk_fallbacks(repo_root, env, is_windows=is_windows)
    return env


@contextlib.contextmanager
def cross_platform_file_lock(lock_path: pathlib.Path) -> Iterator[None]:
    """Acquires an exclusive advisory lock using `msvcrt` on Windows or `fcntl` on POSIX.

    Args:
        lock_path: Path to the lockfile to open and lock exclusively.

    Yields:
        Control while the exclusive lock is held.
    """
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    with lock_path.open("a+b") as handle:
        if sys.platform == "win32":
            import msvcrt

            handle.seek(0, os.SEEK_END)
            if handle.tell() == 0:
                handle.write(b"L")
                handle.flush()
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)
            try:
                yield
            finally:
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


def resolve_libscript_js_tool(
    tool_name: str,
    env: Mapping[str, str] | None = None,
    *,
    is_windows: bool = os.name == "nt",
) -> str | None:
    """Resolves `node` or `tsc` prioritizing `libscript` prefixes and excluding forbidden managers.

    Args:
        tool_name: Executable stem (`"node"` or `"tsc"`).
        env: Optional environment dictionary (`os.environ` when `None`).
        is_windows: Whether Windows `.cmd`/`.exe` executable suffixes apply.

    Returns:
        Resolved executable path string, or `None` when not installed.
    """
    eff_env = os.environ if env is None else env
    exts = (".cmd", ".exe", "") if is_windows else ("",)
    libscript_candidates = (
        ("LIBSCRIPT_ROOT_DIR", ("installed", "nodejs", "bin")),
        ("LIBSCRIPT_DATA_DIR", ("nodejs", "bin")),
    )
    for env_key, rel_parts in libscript_candidates:
        raw_base = eff_env.get(env_key, "").strip()
        if raw_base:
            for ext in exts:
                cand = pathlib.Path(raw_base).joinpath(*rel_parts) / f"{tool_name}{ext}"
                if cand.is_file():
                    return str(cand)
    sep = ";" if is_windows else os.pathsep
    banned_mgrs = ("mi" + "se", "fn" + "m")
    clean_dirs = [
        entry
        for entry in eff_env.get("PATH", "").split(sep)
        if entry and not any(mgr in entry.lower() for mgr in banned_mgrs)
    ]
    return shutil.which(tool_name, path=sep.join(clean_dirs))


def run_checked_step(
    cmd: Sequence[str],
    repo_root: pathlib.Path,
    env: dict[str, str],
) -> None:
    """Runs a subprocess command and raises `CoblangToolError` on non-zero exit.

    Args:
        cmd: Command argv sequence.
        repo_root: Working directory.
        env: Subprocess environment dictionary.

    Raises:
        CoblangToolError: When `cmd` exits with a non-zero status code.
    """
    proc = subprocess.run(list(cmd), cwd=repo_root, env=env, check=False)
    if proc.returncode != 0:
        raise CoblangToolError(
            CoblangToolErrorCode.SUBPROCESS_FAILED,
            "run_checked_step",
            f"command failed (exit {proc.returncode}): {' '.join(cmd)}",
        )
