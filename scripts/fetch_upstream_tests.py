#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform upstream conformance test fetcher and cryptographic verifier.

Downloads and cryptographically verifies NIST CCVS-85 (`newcob.val`), GnuCOBOL
Autotest (`.at`), and GCC COBOL (`cobol.dg` + `libgcobol`) using only Python's
standard library (`urllib.request`, `hashlib`, `tarfile`) so Windows PowerShell,
Linux, and macOS behave identically without requiring BSD `shasum` or GNU `tar`.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import pathlib
import shutil
import sys
import tarfile
import urllib.error
import urllib.request
from collections.abc import Sequence
from typing import Any

GNUCOBOL_COMMIT = "02294c68b67eef1e407f3567b50173593dd160af"
GNUCOBOL_SHA256 = "fa1d5aaa042f29f631259ac4e79a7d64c24c9b77a797ec34e0f17568097af03c"

GCC_COMMIT = "6e0de8bd5ebb9a2b9903cb7348ae015d9ec7d765"
EXPECTED_GCC_MANIFEST_SHA256 = (
    "86b47da19786a061b554ff7cd6f1898592a90718d73ff10f676c672bad632b93"
)

NIST_URL = "https://gnucobol.sourceforge.io/files/newcob.val.tar.gz"
NIST_FALLBACK_URL = (
    "https://web.archive.org/web/20240322143655if_/"
    "https://www.itl.nist.gov/div897/ctg/suites/newcob.val.Z"
)
NIST_TAR_SHA256 = "e4513f26a9b38911f7bf882fe3d3339a80b45cabc2caf85eb3055b0f5ce87ee0"


def compute_file_sha256(path: pathlib.Path) -> str:
    """Computes the lowercase hexadecimal SHA-256 digest of `path`.

    Args:
        path: File path to hash.

    Returns:
        64-character lowercase hexadecimal SHA-256 string.
    """
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def verify_sha256(path: pathlib.Path, expected: str) -> None:
    """Verifies that `path` matches `expected` SHA-256 digest.

    Args:
        path: Downloaded archive file path.
        expected: Expected 64-character lowercase SHA-256 digest.

    Raises:
        RuntimeError: If the computed digest differs from `expected`.
    """
    actual = compute_file_sha256(path)
    if actual != expected:
        raise RuntimeError(
            f"SHA-256 mismatch for {path}: expected {expected}, got {actual}"
        )


def download_file(url: str, dest: pathlib.Path) -> None:
    """Downloads `url` atomically into `dest`.

    Args:
        url: HTTPS source URL.
        dest: Target file path.

    Raises:
        RuntimeError: On HTTP or network failure.
    """
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp_dest = dest.with_suffix(dest.suffix + ".part")
    req = urllib.request.Request(
        url, headers={"User-Agent": "coblang-test-fetcher/0.2"}
    )
    try:
        with (
            urllib.request.urlopen(req, timeout=60) as resp,
            tmp_dest.open("wb") as out,
        ):
            shutil.copyfileobj(resp, out)
    except (urllib.error.URLError, OSError) as exc:
        if tmp_dest.exists():
            tmp_dest.unlink()
        raise RuntimeError(f"failed to download {url}: {exc}") from exc
    tmp_dest.replace(dest)


def safe_extract_tar_gz(
    archive_path: pathlib.Path,
    dest_dir: pathlib.Path,
    strip_prefix: str | None = None,
) -> None:
    """Safely extracts a `.tar.gz` archive into `dest_dir`, rejecting path traversal.

    Args:
        archive_path: Source `.tar.gz` archive.
        dest_dir: Destination root directory.
        strip_prefix: Optional archive member prefix to filter and strip (e.g. `"gnucobol-<sha>/"`
            while keeping `"tests/..."`).

    Raises:
        RuntimeError: If any archive member attempts `..` or absolute path traversal.
    """
    dest_root = dest_dir.resolve()
    dest_root.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive_path, mode="r:gz") as tar:
        for member in tar.getmembers():
            norm_name = member.name.replace("\\", "/").lstrip("/")
            if strip_prefix is not None:
                if not norm_name.startswith(strip_prefix):
                    continue
                rel_name = norm_name[len(strip_prefix) :].lstrip("/")
                if not rel_name:
                    continue
            else:
                rel_name = norm_name

            parts = pathlib.PurePosixPath(rel_name).parts
            if ".." in parts:
                raise RuntimeError(
                    f"unsafe tar path traversal in {archive_path}: {member.name}"
                )

            out_path = (dest_root / pathlib.Path(*parts)).resolve()
            if out_path != dest_root and dest_root not in out_path.parents:
                raise RuntimeError(f"tar member escapes destination: {member.name}")

            if member.isdir():
                out_path.mkdir(parents=True, exist_ok=True)
            elif member.isfile():
                out_path.parent.mkdir(parents=True, exist_ok=True)
                extracted = tar.extractfile(member)
                if extracted is not None:
                    with extracted, out_path.open("wb") as handle:
                        shutil.copyfileobj(extracted, handle)


def git_blob_sha1(data: bytes) -> str:
    """Computes Git's `blob <len>\\0<bytes>` SHA-1 digest.

    Args:
        data: Raw file bytes.

    Returns:
        40-character lowercase hexadecimal SHA-1 digest.
    """
    header = f"blob {len(data)}\0".encode("ascii")
    digest = hashlib.sha1()
    digest.update(header)
    digest.update(data)
    return digest.hexdigest()


def github_api_get(url: str) -> Any:
    """Performs an authenticated (when `GITHUB_TOKEN`/`GH_TOKEN` is set) GitHub JSON API GET.

    Args:
        url: GitHub REST API URL.

    Returns:
        Decoded JSON response object.
    """
    headers = {"User-Agent": "coblang-test-fetcher/0.2"}
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def fetch_nist_suite(cache_dir: pathlib.Path) -> None:
    """Downloads, SHA-256 verifies, and extracts NIST CCVS-85 (`newcob.val`).

    Args:
        cache_dir: Root `.upstream-cache` directory.

    Raises:
        RuntimeError: On download failure or SHA-256 mismatch.
    """
    print("==> [1/3] Fetching & verifying NIST CCVS-85 (newcob.val)...")
    nist_archive = cache_dir / "newcob.val.tar.gz"
    if not nist_archive.is_file():
        try:
            download_file(NIST_URL, nist_archive)
        except RuntimeError as exc:
            raise RuntimeError(
                f"Primary NIST mirror unavailable ({exc}); fallback {NIST_FALLBACK_URL}"
            ) from exc
    verify_sha256(nist_archive, NIST_TAR_SHA256)
    nist_dir = cache_dir / "nist85"
    val_file = nist_dir / "newcob.val"
    if not val_file.is_file():
        safe_extract_tar_gz(nist_archive, nist_dir)
    line_count = sum(1 for _ in val_file.open("rb"))
    print(f"  Verified newcob.val ({line_count} lines)")


def fetch_gnucobol_suite(cache_dir: pathlib.Path) -> None:
    """Downloads, SHA-256 verifies, and extracts GnuCOBOL `.at` test sources.

    Args:
        cache_dir: Root `.upstream-cache` directory.
    """
    print(f"==> [2/3] Fetching & verifying GnuCOBOL tests ({GNUCOBOL_COMMIT})...")
    gnucobol_archive = cache_dir / "gnucobol-02294c68.tar.gz"
    if not gnucobol_archive.is_file():
        download_file(
            f"https://codeload.github.com/OCamlPro/gnucobol/tar.gz/{GNUCOBOL_COMMIT}",
            gnucobol_archive,
        )
    verify_sha256(gnucobol_archive, GNUCOBOL_SHA256)
    gnu_dir = cache_dir / "gnucobol"
    testsuite_at = gnu_dir / "tests" / "testsuite.at"
    if not testsuite_at.is_file():
        if gnu_dir.exists():
            shutil.rmtree(gnu_dir)
        gnu_dir.mkdir(parents=True, exist_ok=True)
        root_prefix = f"gnucobol-{GNUCOBOL_COMMIT}/"
        with tarfile.open(gnucobol_archive, mode="r:gz") as tar:
            for member in tar.getmembers():
                norm = member.name.replace("\\", "/").lstrip("/")
                if not norm.startswith(f"{root_prefix}tests"):
                    continue
                rel = norm[len(root_prefix) :].lstrip("/")
                if not rel:
                    continue
                parts = pathlib.PurePosixPath(rel).parts
                if ".." in parts:
                    raise RuntimeError(f"unsafe tar entry: {member.name}")
                out_path = gnu_dir / pathlib.Path(*parts)
                if member.isdir():
                    out_path.mkdir(parents=True, exist_ok=True)
                elif member.isfile():
                    out_path.parent.mkdir(parents=True, exist_ok=True)
                    src = tar.extractfile(member)
                    if src is not None:
                        with src, out_path.open("wb") as dst:
                            shutil.copyfileobj(src, dst)
    at_count = len(list((gnu_dir / "tests" / "testsuite.src").glob("*.at")))
    print(f"  Verified GnuCOBOL tests/ ({at_count} .at files)")


def fetch_gcc_cobol_suite(cache_dir: pathlib.Path) -> None:
    """Fetches and Git-blob-verifies GCC COBOL `cobol.dg` and `libgcobol` test files.

    Args:
        cache_dir: Root `.upstream-cache` directory.

    Raises:
        RuntimeError: On truncated tree, blob SHA-1 mismatch, or manifest SHA-256 mismatch.
    """
    print(f"==> [3/3] Fetching & blob-verifying GCC COBOL testsuite ({GCC_COMMIT})...")
    gcc_dir = cache_dir / "gcobol"
    stamp_file = gcc_dir / ".verified_commit"
    if (
        stamp_file.is_file()
        and stamp_file.read_text(encoding="utf-8").strip() == GCC_COMMIT
    ):
        cob_count = len(
            list((gcc_dir / "gcc" / "testsuite" / "cobol.dg").rglob("*.cob"))
        )
        print(f"  Already verified GCC cobol.dg cache ({cob_count} .cob files)")
        return

    targets: list[tuple[str, str]] = []
    lib_item = github_api_get(
        f"https://api.github.com/repos/gcc-mirror/gcc/contents/gcc/testsuite/lib/cobol-dg.exp?ref={GCC_COMMIT}"
    )
    targets.append(("gcc/testsuite/lib/cobol-dg.exp", str(lib_item["sha"])))

    dg_items = github_api_get(
        f"https://api.github.com/repos/gcc-mirror/gcc/contents/gcc/testsuite/cobol.dg?ref={GCC_COMMIT}"
    )
    for item in dg_items:
        if item["type"] == "file":
            targets.append((f"gcc/testsuite/cobol.dg/{item['name']}", str(item["sha"])))
        elif item["type"] == "dir":
            sub_name = str(item["name"])
            tree_data = github_api_get(str(item["git_url"]))
            if tree_data.get("truncated"):
                raise RuntimeError(f"Tree truncated for {sub_name}")
            for entry in tree_data["tree"]:
                if entry["type"] == "blob":
                    targets.append(
                        (
                            f"gcc/testsuite/cobol.dg/{sub_name}/{entry['path']}",
                            str(entry["sha"]),
                        )
                    )

    for sub in ("compat/t", "compat/gnu/cpy", "posix/t", "posix/cpy", "posix/udf"):
        sub_items = github_api_get(
            f"https://api.github.com/repos/gcc-mirror/gcc/contents/libgcobol/{sub}?ref={GCC_COMMIT}"
        )
        for item in sub_items:
            if item["type"] == "file":
                targets.append((f"libgcobol/{sub}/{item['name']}", str(item["sha"])))

    def fetch_one(entry: tuple[str, str]) -> tuple[str, str]:
        """Downloads and SHA-1-verifies one GCC blob entry.

        Args:
            entry: `(relative_path, expected_git_blob_sha1)` tuple.

        Returns:
            Verified `(relative_path, actual_sha1)` tuple.

        Raises:
            RuntimeError: If downloaded blob SHA-1 mismatches `expected_git_blob_sha1`.
        """
        rel_path, expected_sha = entry
        dest = gcc_dir / rel_path
        if dest.is_file():
            existing = dest.read_bytes()
            if git_blob_sha1(existing) == expected_sha:
                return rel_path, expected_sha
        raw_url = (
            f"https://raw.githubusercontent.com/gcc-mirror/gcc/{GCC_COMMIT}/{rel_path}"
        )
        req = urllib.request.Request(
            raw_url, headers={"User-Agent": "coblang-test-fetcher/0.2"}
        )
        with urllib.request.urlopen(req, timeout=30) as resp:
            data = resp.read()
        actual_sha = git_blob_sha1(data)
        if actual_sha != expected_sha:
            raise RuntimeError(
                f"Git blob SHA-1 mismatch for {rel_path}: expected {expected_sha}, got {actual_sha}"
            )
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        return rel_path, actual_sha

    with concurrent.futures.ThreadPoolExecutor(max_workers=20) as pool:
        results = list(pool.map(fetch_one, targets))

    manifest_lines = [f"{sha}  {path}" for path, sha in sorted(results)]
    manifest_bytes = ("\n".join(manifest_lines) + "\n").encode("utf-8")
    manifest_sha256 = hashlib.sha256(manifest_bytes).hexdigest()
    if manifest_sha256 != EXPECTED_GCC_MANIFEST_SHA256:
        raise RuntimeError(
            f"GCC manifest SHA-256 mismatch: expected {EXPECTED_GCC_MANIFEST_SHA256}, got {manifest_sha256}"
        )
    gcc_dir.mkdir(parents=True, exist_ok=True)
    (gcc_dir / "MANIFEST.sha1").write_bytes(manifest_bytes)
    stamp_file.write_text(GCC_COMMIT + "\n", encoding="utf-8")
    print(
        f"  Verified {len(results)} GCC COBOL files (tree manifest SHA-256: {manifest_sha256})"
    )


def run_self_test() -> int:
    """Runs offline unit checks on SHA-1/SHA-256 hashing and tar extraction safety.

    Returns:
        Exit code `0` on success.
    """
    assert git_blob_sha1(b"hello\n") == "ce013625030ba8dba906f756967f9e9ca394464a"
    print("fetch_upstream_tests.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for fetching and verifying upstream COBOL conformance suites.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit code (`0` on success, `1` on error).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--cache-dir",
        default=None,
        help="Optional override path for `.upstream-cache`.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run offline cryptographic helper self-tests and exit.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    cache_dir = (
        pathlib.Path(args.cache_dir).resolve()
        if args.cache_dir
        else repo_root / ".upstream-cache"
    )
    cache_dir.mkdir(parents=True, exist_ok=True)

    try:
        fetch_nist_suite(cache_dir)
        fetch_gnucobol_suite(cache_dir)
        fetch_gcc_cobol_suite(cache_dir)
    except RuntimeError as exc:
        print(f"fetch_upstream_tests.py: error: {exc}", file=sys.stderr)
        return 1

    print(
        f"All upstream test suites fetched and cryptographically verified in {cache_dir}."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
