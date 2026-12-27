#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform upstream conformance test fetcher and cryptographic verifier.

Downloads and cryptographically verifies NIST CCVS-85 (`newcob.val`), GnuCOBOL
Autotest (`.at`), and GCC COBOL (`cobol.dg` + `libgcobol`) using only Python's
standard library (`urllib.request`, `hashlib`, `tarfile`) with bounded retries
and exponential backoff across transient CDN/HTTP 5xx/429 timeouts so Windows
PowerShell, Linux, and macOS behave identically without BSD `shasum` or GNU `tar`.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import contextlib
import email.message
import hashlib
import http.client
import io
import json
import os
import pathlib
import shutil
import sys
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.request
from collections.abc import Callable, Sequence
from typing import Protocol, cast, final


class _SupportsReadBytes(Protocol):
    """Protocol for HTTP response streams providing a `.read() -> bytes` method."""

    def read(self) -> bytes:
        """Reads and returns the complete HTTP response body bytes.

        Returns:
            Raw response body bytes.
        """
        ...


HttpResponseProtocol = contextlib.AbstractContextManager[_SupportsReadBytes]


class HttpOpenerProtocol(Protocol):
    """Callable protocol matching `urllib.request.urlopen(req, timeout=...)`."""

    def __call__(self, req: urllib.request.Request, timeout: float = ...) -> HttpResponseProtocol:
        """Opens `req` with `timeout` seconds.

        Args:
            req: Outbound HTTP request.
            timeout: Socket timeout in seconds.

        Returns:
            Context-managed HTTP response handle.
        """
        ...


GNUCOBOL_COMMIT = "02294c68b67eef1e407f3567b50173593dd160af"
GNUCOBOL_SHA256 = "fa1d5aaa042f29f631259ac4e79a7d64c24c9b77a797ec34e0f17568097af03c"

GCC_COMMIT = "6e0de8bd5ebb9a2b9903cb7348ae015d9ec7d765"
EXPECTED_GCC_MANIFEST_SHA256 = "86b47da19786a061b554ff7cd6f1898592a90718d73ff10f676c672bad632b93"

NIST_URL = "https://gnucobol.sourceforge.io/files/newcob.val.tar.gz"
NIST_FALLBACK_URL = (
    "https://web.archive.org/web/20240322143655if_/https://gnucobol.sourceforge.io/files/newcob.val.tar.gz"
)
NIST_TAR_SHA256 = "e4513f26a9b38911f7bf882fe3d3339a80b45cabc2caf85eb3055b0f5ce87ee0"

TRANSIENT_HTTP_STATUS_CODES: frozenset[int] = frozenset({408, 425, 429, 500, 502, 503, 504})
DEFAULT_HTTP_MAX_ATTEMPTS = 8
DEFAULT_GCC_FETCH_WORKERS = 4
USER_AGENT = "coblang-test-fetcher/0.3"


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
        raise RuntimeError(f"SHA-256 mismatch for {path}: expected {expected}, got {actual}")


def compute_retry_delay_seconds(
    attempt: int,
    retry_after_header: str | None = None,
    base_delay: float = 0.75,
    max_delay: float = 15.0,
) -> float:
    """Computes exponential backoff delay in seconds, honoring numeric `Retry-After` headers.

    Args:
        attempt: 1-based failed attempt counter (`1`, `2`, ...).
        retry_after_header: Optional HTTP `Retry-After` header value.
        base_delay: Initial backoff multiplier in seconds.
        max_delay: Upper bound on a single retry sleep duration in seconds.

    Returns:
        Bounded non-negative retry delay in seconds.
    """
    if retry_after_header is not None:
        try:
            parsed = float(retry_after_header.strip())
            if parsed > 0.0:
                return min(max_delay, parsed)
        except ValueError:
            pass
    exponent = max(0, attempt - 1)
    return min(max_delay, base_delay * (2.0**exponent))


def _default_urlopen(req: urllib.request.Request, timeout: float = 45.0) -> HttpResponseProtocol:
    """Typed wrapper around `urllib.request.urlopen` returning [`HttpResponseProtocol`].

    Args:
        req: Outbound HTTP request.
        timeout: Per-attempt socket timeout in seconds.

    Returns:
        Context-managed HTTP response handle.
    """
    return cast("HttpResponseProtocol", urllib.request.urlopen(req, timeout=timeout))


def http_get_bytes_with_retry(
    url: str,
    headers: dict[str, str],
    timeout: float = 45.0,
    max_attempts: int = DEFAULT_HTTP_MAX_ATTEMPTS,
    opener: HttpOpenerProtocol | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> bytes:
    """Fetches `url` into memory with bounded retries across transient HTTP/CDN/socket failures.

    Args:
        url: HTTPS source URL to retrieve.
        headers: Request HTTP headers dictionary.
        timeout: Per-attempt socket timeout in seconds.
        max_attempts: Maximum number of attempts (`>= 1`).
        opener: Optional `urllib.request.urlopen`-compatible callable for deterministic testing.
        sleep_fn: Sleep callable invoked between retry attempts.

    Returns:
        Complete response body bytes.

    Raises:
        RuntimeError: On non-retryable HTTP status or after exhausting `max_attempts`.
    """
    open_fn: HttpOpenerProtocol = _default_urlopen if opener is None else opener
    attempts = max(1, max_attempts)
    attempt = 1
    while True:
        req = urllib.request.Request(url, headers=headers)
        try:
            with open_fn(req, timeout=timeout) as resp:
                return bytes(resp.read())
        except urllib.error.HTTPError as exc:
            retry_after = exc.headers.get("Retry-After") if exc.headers else None
            with contextlib.suppress(Exception):
                exc.close()
            if exc.code in TRANSIENT_HTTP_STATUS_CODES and attempt < attempts:
                sleep_fn(compute_retry_delay_seconds(attempt, retry_after))
                attempt += 1
                continue
            raise RuntimeError(f"HTTP {exc.code} fetching {url} (attempt {attempt}/{attempts}): {exc.reason}") from exc
        except (
            urllib.error.URLError,
            TimeoutError,
            http.client.HTTPException,
            OSError,
        ) as exc:
            if attempt < attempts:
                sleep_fn(compute_retry_delay_seconds(attempt))
                attempt += 1
                continue
            raise RuntimeError(f"failed to fetch {url} after {attempts} attempts: {exc}") from exc


def atomic_write_bytes(dest: pathlib.Path, data: bytes) -> None:
    """Writes `data` atomically to `dest` via a thread-unique `.part` sibling file.

    Args:
        dest: Target file path.
        data: Raw bytes to persist.

    Raises:
        OSError: If creating, writing, or replacing `dest` fails.
    """
    dest.parent.mkdir(parents=True, exist_ok=True)
    tid = threading.get_ident()
    tmp_dest = dest.with_name(f"{dest.name}.{os.getpid()}.{tid}.part")
    try:
        tmp_dest.write_bytes(data)
        tmp_dest.replace(dest)
    except OSError:
        with contextlib.suppress(OSError):
            tmp_dest.unlink()
        raise


def download_file(
    url: str,
    dest: pathlib.Path,
    opener: HttpOpenerProtocol | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> None:
    """Downloads `url` atomically into `dest` with retry/backoff resilience.

    Args:
        url: HTTPS source URL.
        dest: Target file path.
        opener: Optional `urllib.request.urlopen`-compatible callable for deterministic testing.
        sleep_fn: Sleep callable invoked between retry attempts.

    Raises:
        RuntimeError: On HTTP, network, or filesystem failure.
    """
    payload = http_get_bytes_with_retry(
        url,
        headers={"User-Agent": USER_AGENT},
        timeout=60.0,
        opener=opener,
        sleep_fn=sleep_fn,
    )
    try:
        atomic_write_bytes(dest, payload)
    except OSError as exc:
        raise RuntimeError(f"failed writing {dest} from {url}: {exc}") from exc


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
                raise RuntimeError(f"unsafe tar path traversal in {archive_path}: {member.name}")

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


def github_api_get(
    url: str,
    opener: HttpOpenerProtocol | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> object:
    """Performs an authenticated (when `GITHUB_TOKEN`/`GH_TOKEN` is set) GitHub JSON API GET with retries.

    Args:
        url: GitHub REST API URL.
        opener: Optional `urllib.request.urlopen`-compatible callable for deterministic testing.
        sleep_fn: Sleep callable invoked between retry attempts.

    Returns:
        Decoded JSON response object.

    Raises:
        RuntimeError: On HTTP/network error or invalid JSON response payload.
    """
    headers = {
        "User-Agent": USER_AGENT,
        "Accept": "application/vnd.github+json",
    }
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    raw = http_get_bytes_with_retry(
        url,
        headers=headers,
        timeout=30.0,
        opener=opener,
        sleep_fn=sleep_fn,
    )
    try:
        decoded: object = json.loads(raw.decode("utf-8"))
        return decoded
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise RuntimeError(f"invalid JSON from {url}: {exc}") from exc


def fetch_github_raw_blob(
    blob_sha: str,
    opener: HttpOpenerProtocol | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> bytes:
    """Fetches raw Git blob bytes by `blob_sha` from GitHub's REST Git Blobs API.

    Used as an authenticated fallback when Fastly's `raw.githubusercontent.com` CDN
    throttles parallel CI jobs with `HTTP 503 Backend.max_conn reached`.

    Args:
        blob_sha: Expected 40-character Git blob SHA-1 digest.
        opener: Optional `urllib.request.urlopen`-compatible callable for deterministic testing.
        sleep_fn: Sleep callable invoked between retry attempts.

    Returns:
        Raw Git blob content bytes.

    Raises:
        RuntimeError: On HTTP or network failure after retries.
    """
    headers = {
        "User-Agent": USER_AGENT,
        "Accept": "application/vnd.github.raw+json",
    }
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    return http_get_bytes_with_retry(
        f"https://api.github.com/repos/gcc-mirror/gcc/git/blobs/{blob_sha}",
        headers=headers,
        timeout=30.0,
        opener=opener,
        sleep_fn=sleep_fn,
    )


def fetch_nist_suite(
    cache_dir: pathlib.Path,
    opener: HttpOpenerProtocol | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> None:
    """Downloads, SHA-256 verifies, and extracts NIST CCVS-85 (`newcob.val`).

    Falls back to `NIST_FALLBACK_URL` (`newcob.val.tar.gz` mirror) if `NIST_URL` fails.

    Args:
        cache_dir: Root `.upstream-cache` directory.
        opener: Optional `urllib.request.urlopen`-compatible callable for deterministic testing.
        sleep_fn: Sleep callable invoked between retry attempts.

    Raises:
        RuntimeError: On primary + fallback download failure or SHA-256 mismatch.
    """
    print("==> [1/3] Fetching & verifying NIST CCVS-85 (newcob.val)...")
    nist_archive = cache_dir / "newcob.val.tar.gz"
    if not nist_archive.is_file():
        try:
            download_file(NIST_URL, nist_archive, opener=opener, sleep_fn=sleep_fn)
        except RuntimeError as primary_exc:
            try:
                download_file(NIST_FALLBACK_URL, nist_archive, opener=opener, sleep_fn=sleep_fn)
            except RuntimeError as fallback_exc:
                raise RuntimeError(
                    f"Primary NIST mirror failed ({primary_exc}) and fallback failed ({fallback_exc})"
                ) from fallback_exc
    verify_sha256(nist_archive, NIST_TAR_SHA256)
    nist_dir = cache_dir / "nist85"
    val_file = nist_dir / "newcob.val"
    if not val_file.is_file():
        safe_extract_tar_gz(nist_archive, nist_dir)
    with val_file.open("rb") as val_handle:
        line_count = sum(1 for _ in val_handle)
    print(f"  Verified newcob.val ({line_count} lines)")


def fetch_gnucobol_suite(
    cache_dir: pathlib.Path,
    opener: HttpOpenerProtocol | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> None:
    """Downloads, SHA-256 verifies, and extracts GnuCOBOL `.at` test sources.

    Args:
        cache_dir: Root `.upstream-cache` directory.
        opener: Optional `urllib.request.urlopen`-compatible callable for deterministic testing.
        sleep_fn: Sleep callable invoked between retry attempts.

    Raises:
        RuntimeError: On HTTP failure, SHA-256 mismatch, or unsafe tar archive member paths.
    """
    print(f"==> [2/3] Fetching & verifying GnuCOBOL tests ({GNUCOBOL_COMMIT})...")
    gnucobol_archive = cache_dir / "gnucobol-02294c68.tar.gz"
    if not gnucobol_archive.is_file():
        download_file(
            f"https://codeload.github.com/OCamlPro/gnucobol/tar.gz/{GNUCOBOL_COMMIT}",
            gnucobol_archive,
            opener=opener,
            sleep_fn=sleep_fn,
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


def fetch_gcc_cobol_suite(
    cache_dir: pathlib.Path,
    max_workers: int = DEFAULT_GCC_FETCH_WORKERS,
    opener: HttpOpenerProtocol | None = None,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> None:
    """Fetches and Git-blob-verifies GCC COBOL `cobol.dg` and `libgcobol` test files.

    Args:
        cache_dir: Root `.upstream-cache` directory.
        max_workers: Bounded thread-pool concurrency for `raw.githubusercontent.com` blob fetches.
        opener: Optional `urllib.request.urlopen`-compatible callable for deterministic testing.
        sleep_fn: Sleep callable invoked between retry attempts.

    Raises:
        RuntimeError: On HTTP failure, truncated tree, blob SHA-1 mismatch, or manifest SHA-256 mismatch.
        TypeError: If GitHub REST API JSON payloads do not match expected `dict`/`list` shapes.
    """
    print(f"==> [3/3] Fetching & blob-verifying GCC COBOL testsuite ({GCC_COMMIT})...")
    gcc_dir = cache_dir / "gcobol"
    stamp_file = gcc_dir / ".verified_commit"
    if stamp_file.is_file() and stamp_file.read_text(encoding="utf-8").strip() == GCC_COMMIT:
        cob_count = len(list((gcc_dir / "gcc" / "testsuite" / "cobol.dg").rglob("*.cob")))
        print(f"  Already verified GCC cobol.dg cache ({cob_count} .cob files)")
        return

    targets: list[tuple[str, str]] = []
    lib_item = github_api_get(
        f"https://api.github.com/repos/gcc-mirror/gcc/contents/gcc/testsuite/lib/cobol-dg.exp?ref={GCC_COMMIT}",
        opener=opener,
        sleep_fn=sleep_fn,
    )
    if not isinstance(lib_item, dict):
        raise TypeError("expected dict payload for cobol-dg.exp metadata")
    targets.append(("gcc/testsuite/lib/cobol-dg.exp", str(lib_item["sha"])))

    dg_items = github_api_get(
        f"https://api.github.com/repos/gcc-mirror/gcc/contents/gcc/testsuite/cobol.dg?ref={GCC_COMMIT}",
        opener=opener,
        sleep_fn=sleep_fn,
    )
    if not isinstance(dg_items, list):
        raise TypeError("expected list payload for cobol.dg directory")
    for item in dg_items:
        if not isinstance(item, dict):
            continue
        if item.get("type") == "file":
            targets.append((f"gcc/testsuite/cobol.dg/{item['name']}", str(item["sha"])))
        elif item.get("type") == "dir":
            sub_name = str(item["name"])
            tree_data = github_api_get(str(item["git_url"]), opener=opener, sleep_fn=sleep_fn)
            if not isinstance(tree_data, dict):
                raise TypeError(f"expected dict tree payload for {sub_name}")
            if tree_data.get("truncated"):
                raise RuntimeError(f"Tree truncated for {sub_name}")
            tree_entries = tree_data.get("tree")
            if isinstance(tree_entries, list):
                for entry in tree_entries:
                    if isinstance(entry, dict) and entry.get("type") == "blob":
                        targets.append(
                            (
                                f"gcc/testsuite/cobol.dg/{sub_name}/{entry['path']}",
                                str(entry["sha"]),
                            )
                        )

    for sub in ("compat/t", "compat/gnu/cpy", "posix/t", "posix/cpy", "posix/udf"):
        sub_items = github_api_get(
            f"https://api.github.com/repos/gcc-mirror/gcc/contents/libgcobol/{sub}?ref={GCC_COMMIT}",
            opener=opener,
            sleep_fn=sleep_fn,
        )
        if isinstance(sub_items, list):
            for item in sub_items:
                if isinstance(item, dict) and item.get("type") == "file":
                    targets.append((f"libgcobol/{sub}/{item['name']}", str(item["sha"])))

    def fetch_one(entry: tuple[str, str]) -> tuple[str, str]:
        """Downloads and SHA-1-verifies one GCC blob entry with retry/backoff resilience.

        Args:
            entry: `(relative_path, expected_git_blob_sha1)` tuple.

        Returns:
            Verified `(relative_path, actual_sha1)` tuple.

        Raises:
            RuntimeError: If HTTP fetch fails or downloaded blob SHA-1 mismatches `expected_git_blob_sha1`.
        """
        rel_path, expected_sha = entry
        dest = gcc_dir / rel_path
        if dest.is_file():
            existing = dest.read_bytes()
            if git_blob_sha1(existing) == expected_sha:
                return rel_path, expected_sha
        raw_url = f"https://raw.githubusercontent.com/gcc-mirror/gcc/{GCC_COMMIT}/{rel_path}"
        try:
            data = http_get_bytes_with_retry(
                raw_url,
                headers={"User-Agent": USER_AGENT},
                timeout=30.0,
                opener=opener,
                sleep_fn=sleep_fn,
            )
        except RuntimeError:
            data = fetch_github_raw_blob(
                expected_sha,
                opener=opener,
                sleep_fn=sleep_fn,
            )
        actual_sha = git_blob_sha1(data)
        if actual_sha != expected_sha:
            raise RuntimeError(f"Git blob SHA-1 mismatch for {rel_path}: expected {expected_sha}, got {actual_sha}")
        atomic_write_bytes(dest, data)
        return rel_path, actual_sha

    workers = max(1, max_workers)
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        results = list(pool.map(fetch_one, targets))

    manifest_lines = [f"{sha}  {path}" for path, sha in sorted(results)]
    manifest_bytes = ("\n".join(manifest_lines) + "\n").encode("utf-8")
    manifest_sha256 = hashlib.sha256(manifest_bytes).hexdigest()
    if manifest_sha256 != EXPECTED_GCC_MANIFEST_SHA256:
        raise RuntimeError(
            f"GCC manifest SHA-256 mismatch: expected {EXPECTED_GCC_MANIFEST_SHA256}, got {manifest_sha256}"
        )
    gcc_dir.mkdir(parents=True, exist_ok=True)
    atomic_write_bytes(gcc_dir / "MANIFEST.sha1", manifest_bytes)
    atomic_write_bytes(stamp_file, (GCC_COMMIT + "\n").encode("utf-8"))
    print(f"  Verified {len(results)} GCC COBOL files (tree manifest SHA-256: {manifest_sha256})")


@final
class _MockHttpResponse:
    """Minimal context-manager HTTP response stub for offline `run_self_test` checks."""

    def __init__(self, body: bytes) -> None:
        """Initializes the mock response with `body`.

        Args:
            body: Raw response payload bytes.
        """
        self._body = body

    def read(self) -> bytes:
        """Returns the buffered response payload.

        Returns:
            Stored response payload bytes.
        """
        return self._body

    def __enter__(self) -> _MockHttpResponse:
        """Enters response `with` context.

        Returns:
            Active `_MockHttpResponse` instance.
        """
        return self

    def __exit__(
        self,
        exc_type: object,
        exc_val: object,
        exc_tb: object,
    ) -> None:
        """Exits response `with` context.

        Args:
            exc_type: Optional exception class raised inside the `with` block.
            exc_val: Optional exception instance raised inside the `with` block.
            exc_tb: Optional traceback object raised inside the `with` block.
        """
        _ = (exc_type, exc_val, exc_tb)


def run_self_test() -> int:
    """Runs offline unit checks covering hashing, HTTP 503/429/IncompleteRead retries, and tar safety.

    Returns:
        Exit code `0` on success.

    Raises:
        AssertionError: If any offline unit check fails.
    """
    assert git_blob_sha1(b"hello\n") == "ce013625030ba8dba906f756967f9e9ca394464a"
    assert compute_retry_delay_seconds(1) == 0.75
    assert compute_retry_delay_seconds(3) == 3.0
    assert compute_retry_delay_seconds(2, "4.5") == 4.5
    assert compute_retry_delay_seconds(2, "999", max_delay=10.0) == 10.0
    assert compute_retry_delay_seconds(2, "not-a-number") == 1.5

    sleeps: list[float] = []
    hdrs_429 = email.message.Message()
    hdrs_429["Retry-After"] = "2.25"
    events: list[BaseException | _MockHttpResponse] = [
        urllib.error.HTTPError(
            "https://example.test/blob",
            503,
            "first byte timeout",
            email.message.Message(),
            None,
        ),
        urllib.error.HTTPError(
            "https://example.test/blob",
            429,
            "rate limit",
            hdrs_429,
            None,
        ),
        http.client.IncompleteRead(b"par", 10),
        urllib.error.URLError("connection reset"),
        _MockHttpResponse(b'{"ok": true}'),
    ]

    def flaky_opener(req: urllib.request.Request, timeout: float = 30.0) -> HttpResponseProtocol:
        """Pops the next synthetic failure or mock response for `req`.

        Args:
            req: Outbound `urllib.request.Request`.
            timeout: Per-attempt socket timeout.

        Returns:
            `_MockHttpResponse` once transient failures are consumed.

        Raises:
            BaseException: Synthetic HTTP/socket exception popped from `events`.
        """
        assert req.full_url.startswith("https://")
        assert timeout > 0
        item = events.pop(0)
        if isinstance(item, BaseException):
            raise item
        return item

    parsed = github_api_get(
        "https://example.test/api",
        opener=flaky_opener,
        sleep_fn=sleeps.append,
    )
    assert parsed == {"ok": True}
    assert sleeps == [0.75, 2.25, 3.0, 6.0]

    import unittest
    import unittest.mock

    tc = unittest.TestCase()
    assert compute_retry_delay_seconds(2, "0") == 1.5

    # Non-retryable 404 fails on attempt 1 without sleeping.
    sleeps_404: list[float] = []
    with tc.assertRaises(RuntimeError) as ctx_404:
        http_get_bytes_with_retry(
            "https://example.test/missing",
            headers={"User-Agent": USER_AGENT},
            max_attempts=4,
            opener=lambda req, timeout=30.0: (_ for _ in ()).throw(
                urllib.error.HTTPError(req.full_url, 404, "Not Found", email.message.Message(), None)
            ),
            sleep_fn=sleeps_404.append,
        )
    assert "HTTP 404" in str(ctx_404.exception)
    assert not sleeps_404

    with tc.assertRaises(RuntimeError):
        http_get_bytes_with_retry(
            "https://example.test/down",
            headers={"User-Agent": USER_AGENT},
            max_attempts=2,
            opener=lambda _req, timeout=30.0: (_ for _ in ()).throw(urllib.error.URLError(f"reset {timeout}")),
            sleep_fn=lambda _: None,
        )

    with unittest.mock.patch("urllib.request.urlopen", return_value=_MockHttpResponse(b"ok")):
        req_obj = urllib.request.Request("https://example.test/default")
        with _default_urlopen(req_obj) as default_resp:
            assert default_resp.read() == b"ok"

    with (
        unittest.mock.patch.dict(os.environ, {"GITHUB_TOKEN": "tok123"}),
        tc.assertRaises(RuntimeError),
    ):
        github_api_get(
            "https://example.test/bad-json",
            opener=lambda _r, timeout=30.0: _MockHttpResponse(b"{bad"),
            sleep_fn=lambda _: None,
        )

    with tempfile.TemporaryDirectory() as tmp_str:
        tmp = pathlib.Path(tmp_str)
        dl_target = tmp / "sample.bin"
        download_file(
            "https://example.test/sample.bin",
            dl_target,
            opener=lambda req, timeout=60.0: _MockHttpResponse(b"abc123"),
            sleep_fn=lambda _: None,
        )
        expected_sha = hashlib.sha256(b"abc123").hexdigest()
        verify_sha256(dl_target, expected_sha)
        with tc.assertRaises(RuntimeError):
            verify_sha256(dl_target, "0" * 64)

        # `download_file` -> `atomic_write_bytes` OSError cleanup branch:
        dir_clash = tmp / "dir_clash"
        dir_clash.mkdir()
        with tc.assertRaises(RuntimeError):
            download_file(
                "https://example.test/sample.bin",
                dir_clash,
                opener=lambda _r, timeout=60.0: _MockHttpResponse(b"abc"),
                sleep_fn=lambda _: None,
            )

        good_tar = tmp / "good.tar.gz"
        with tarfile.open(good_tar, mode="w:gz") as tf:
            skip_info = tarfile.TarInfo(name="other/ignored.txt")
            skip_info.size = 1
            tf.addfile(skip_info, io.BytesIO(b"i"))
            root_info = tarfile.TarInfo(name="pkg-1.0///")
            root_info.type = tarfile.DIRTYPE
            tf.addfile(root_info)
            sub_dir_info = tarfile.TarInfo(name="pkg-1.0/sub")
            sub_dir_info.type = tarfile.DIRTYPE
            tf.addfile(sub_dir_info)
            sym_info = tarfile.TarInfo(name="pkg-1.0/sub/sym")
            sym_info.type = tarfile.SYMTYPE
            sym_info.linkname = "hello.txt"
            tf.addfile(sym_info)
            info = tarfile.TarInfo(name="pkg-1.0/sub/hello.txt")
            payload = b"clean-tar"
            info.size = len(payload)
            tf.addfile(info, io.BytesIO(payload))
        out_dir = tmp / "extracted"
        safe_extract_tar_gz(good_tar, out_dir, strip_prefix="pkg-1.0")
        assert (out_dir / "sub" / "hello.txt").read_bytes() == b"clean-tar"

        with unittest.mock.patch.object(tarfile.TarFile, "extractfile", return_value=None):
            safe_extract_tar_gz(good_tar, tmp / "extracted_none", strip_prefix="pkg-1.0/")

        bad_tar = tmp / "bad.tar.gz"
        with tarfile.open(bad_tar, mode="w:gz") as tf:
            bad_info = tarfile.TarInfo(name="../escape.txt")
            bad_info.size = 1
            tf.addfile(bad_info, io.BytesIO(b"x"))
        with tc.assertRaises(RuntimeError):
            safe_extract_tar_gz(bad_tar, tmp / "bad_out")

        # Symlink directory escape guard (`dest_root not in out_path.parents`):
        link_tar = tmp / "link_escape.tar.gz"
        with tarfile.open(link_tar, mode="w:gz") as tf:
            linfo = tarfile.TarInfo(name="linkdir/outside.txt")
            linfo.size = 1
            tf.addfile(linfo, io.BytesIO(b"x"))
        escape_dst = tmp / "escape_dst"
        escape_dst.mkdir()
        (escape_dst / "linkdir").symlink_to(tmp)
        with tc.assertRaises(RuntimeError):
            safe_extract_tar_gz(link_tar, escape_dst)

        # `fetch_nist_suite`: primary fails -> fallback succeeds, cached hit, and dual-failure:
        nist_tar_buf = io.BytesIO()
        with tarfile.open(fileobj=nist_tar_buf, mode="w:gz") as tf:
            ni = tarfile.TarInfo(name="newcob.val")
            nb = b"LINE1\nLINE2\n"
            ni.size = len(nb)
            tf.addfile(ni, io.BytesIO(nb))
        nist_tar_bytes = nist_tar_buf.getvalue()
        nist_sha = hashlib.sha256(nist_tar_bytes).hexdigest()

        def nist_fallback_opener(req: urllib.request.Request, timeout: float = 30.0) -> HttpResponseProtocol:
            """Fails primary NIST URL and serves `nist_tar_bytes` on fallback URL.

            Args:
                req: Outbound HTTP request.
                timeout: Per-attempt timeout.

            Returns:
                Mock response on fallback URL.

            Raises:
                urllib.error.HTTPError: On primary NIST URL.
            """
            _ = timeout
            if req.full_url == NIST_URL:
                raise urllib.error.HTTPError(req.full_url, 404, "Primary Down", email.message.Message(), None)
            return _MockHttpResponse(nist_tar_bytes)

        nist_cache = tmp / "nist_cache"
        nist_cache.mkdir()
        with (
            unittest.mock.patch.object(sys.modules[__name__], "NIST_TAR_SHA256", nist_sha),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            fetch_nist_suite(nist_cache, opener=nist_fallback_opener, sleep_fn=lambda _: None)
            fetch_nist_suite(nist_cache, opener=nist_fallback_opener, sleep_fn=lambda _: None)
            with tc.assertRaises(RuntimeError):
                fetch_nist_suite(
                    tmp / "nist_fail",
                    opener=lambda r, timeout=30.0: (_ for _ in ()).throw(
                        urllib.error.HTTPError(r.full_url, 404, "Down", email.message.Message(), None)
                    ),
                    sleep_fn=lambda _: None,
                )

        # `fetch_gnucobol_suite`: download + filtered extract, cached hit, `extractfile` None, and `..` traversal:
        gnu_prefix = f"gnucobol-{GNUCOBOL_COMMIT}"
        gnu_tar_buf = io.BytesIO()
        with tarfile.open(fileobj=gnu_tar_buf, mode="w:gz") as tf:
            for m_name, m_type, m_body in (
                (f"{gnu_prefix}/README", tarfile.REGTYPE, b"r"),
                (f"{gnu_prefix}/", tarfile.DIRTYPE, b""),
                (f"{gnu_prefix}/tests", tarfile.DIRTYPE, b""),
                (f"{gnu_prefix}/tests/testsuite.src", tarfile.DIRTYPE, b""),
                (f"{gnu_prefix}/tests/sym", tarfile.SYMTYPE, b""),
                (f"{gnu_prefix}/tests/testsuite.at", tarfile.REGTYPE, b"AT_INIT\n"),
                (f"{gnu_prefix}/tests/testsuite.src/syn.at", tarfile.REGTYPE, b"AT\n"),
            ):
                ti = tarfile.TarInfo(name=m_name)
                ti.type = m_type
                if m_type == tarfile.SYMTYPE:
                    ti.linkname = "testsuite.at"
                elif m_type == tarfile.REGTYPE:
                    ti.size = len(m_body)
                    tf.addfile(ti, io.BytesIO(m_body))
                    continue
                tf.addfile(ti)
        gnu_bytes = gnu_tar_buf.getvalue()
        gnu_sha = hashlib.sha256(gnu_bytes).hexdigest()
        gnu_cache = tmp / "gnu_cache"
        (gnu_cache / "gnucobol").mkdir(parents=True)
        with (
            unittest.mock.patch.object(sys.modules[__name__], "GNUCOBOL_SHA256", gnu_sha),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            fetch_gnucobol_suite(
                gnu_cache,
                opener=lambda _r, timeout=60.0: _MockHttpResponse(gnu_bytes),
                sleep_fn=lambda _: None,
            )
            # Second call hits cached archive + existing `testsuite.at`:
            fetch_gnucobol_suite(
                gnu_cache,
                opener=lambda _r, timeout=60.0: _MockHttpResponse(gnu_bytes),
                sleep_fn=lambda _: None,
            )
            # `extractfile` returning `None` branch:
            gnu_none_cache = tmp / "gnu_none_cache"
            gnu_none_cache.mkdir()
            with unittest.mock.patch.object(tarfile.TarFile, "extractfile", return_value=None):
                fetch_gnucobol_suite(
                    gnu_none_cache,
                    opener=lambda _r, timeout=60.0: _MockHttpResponse(gnu_bytes),
                    sleep_fn=lambda _: None,
                )

        evil_gnu_buf = io.BytesIO()
        with tarfile.open(fileobj=evil_gnu_buf, mode="w:gz") as tf:
            eti = tarfile.TarInfo(name=f"{gnu_prefix}/tests/../../evil.at")
            eti.size = 1
            tf.addfile(eti, io.BytesIO(b"x"))
        evil_gnu_bytes = evil_gnu_buf.getvalue()
        evil_gnu_sha = hashlib.sha256(evil_gnu_bytes).hexdigest()
        with (
            unittest.mock.patch.object(sys.modules[__name__], "GNUCOBOL_SHA256", evil_gnu_sha),
            contextlib.redirect_stdout(io.StringIO()),
            tc.assertRaises(RuntimeError),
        ):
            fetch_gnucobol_suite(
                tmp / "evil_gnu",
                opener=lambda _r, timeout=60.0: _MockHttpResponse(evil_gnu_bytes),
                sleep_fn=lambda _: None,
            )

        # `fetch_gcc_cobol_suite` across full workflow + error guards:
        blob_bytes = b"IDENTIFICATION DIVISION.\n"
        blob_sha = git_blob_sha1(blob_bytes)
        expected_entries = [
            ("gcc/testsuite/lib/cobol-dg.exp", blob_sha),
            ("gcc/testsuite/cobol.dg/top.cob", blob_sha),
            ("gcc/testsuite/cobol.dg/group1/sub.cob", blob_sha),
            ("libgcobol/compat/t/c.cob", blob_sha),
        ]
        manifest_txt = ("\n".join(f"{s}  {p}" for p, s in sorted(expected_entries)) + "\n").encode("utf-8")
        manifest_sha = hashlib.sha256(manifest_txt).hexdigest()

        def gcc_opener(req: urllib.request.Request, timeout: float = 30.0) -> HttpResponseProtocol:
            """Serves deterministic GitHub Contents/Trees JSON and raw blob payloads.

            Args:
                req: Outbound HTTP request.
                timeout: Per-attempt timeout.

            Returns:
                `_MockHttpResponse` matching `req.full_url`.
            """
            _ = timeout
            u = req.full_url
            if "contents/gcc/testsuite/lib/cobol-dg.exp" in u:
                return _MockHttpResponse(json.dumps({"sha": blob_sha}).encode("utf-8"))
            if "contents/gcc/testsuite/cobol.dg?" in u:
                return _MockHttpResponse(
                    json.dumps(
                        [
                            "ignore-non-dict",
                            {"type": "symlink", "name": "ign"},
                            {"type": "file", "name": "top.cob", "sha": blob_sha},
                            {
                                "type": "dir",
                                "name": "group1",
                                "git_url": "https://api.github.com/tree/g1",
                            },
                            {
                                "type": "dir",
                                "name": "group_notree",
                                "git_url": "https://api.github.com/tree/g2",
                            },
                        ]
                    ).encode("utf-8")
                )
            if u == "https://api.github.com/tree/g1":
                return _MockHttpResponse(
                    json.dumps(
                        {
                            "truncated": False,
                            "tree": [
                                {"type": "tree", "path": "subdir"},
                                {"type": "blob", "path": "sub.cob", "sha": blob_sha},
                            ],
                        }
                    ).encode("utf-8")
                )
            if u == "https://api.github.com/tree/g2":
                return _MockHttpResponse(json.dumps({"truncated": False, "tree": None}).encode("utf-8"))
            if "contents/libgcobol/compat/t?" in u:
                return _MockHttpResponse(
                    json.dumps(
                        [
                            {"type": "dir", "name": "d"},
                            {"type": "file", "name": "c.cob", "sha": blob_sha},
                        ]
                    ).encode("utf-8")
                )
            if "contents/libgcobol/" in u:
                return _MockHttpResponse(b"{}")
            return _MockHttpResponse(blob_bytes)

        gcc_cache = tmp / "gcc_cache"
        pre_top = gcc_cache / "gcobol" / "gcc" / "testsuite" / "cobol.dg" / "top.cob"
        pre_top.parent.mkdir(parents=True)
        pre_top.write_bytes(blob_bytes)
        pre_sub = gcc_cache / "gcobol" / "gcc" / "testsuite" / "cobol.dg" / "group1" / "sub.cob"
        pre_sub.parent.mkdir(parents=True)
        pre_sub.write_bytes(b"STALE")

        with contextlib.redirect_stdout(io.StringIO()):
            # Manifest SHA-256 mismatch error:
            with tc.assertRaises(RuntimeError):
                fetch_gcc_cobol_suite(
                    tmp / "gcc_bad_manifest",
                    max_workers=1,
                    opener=gcc_opener,
                    sleep_fn=lambda _: None,
                )
            with unittest.mock.patch.object(sys.modules[__name__], "EXPECTED_GCC_MANIFEST_SHA256", manifest_sha):
                fetch_gcc_cobol_suite(
                    gcc_cache,
                    max_workers=2,
                    opener=gcc_opener,
                    sleep_fn=lambda _: None,
                )
                # Second call hits `.verified_commit` fast path:
                fetch_gcc_cobol_suite(
                    gcc_cache,
                    max_workers=1,
                    opener=gcc_opener,
                    sleep_fn=lambda _: None,
                )

                # Fastly `raw.githubusercontent.com` 503 fallback to `git/blobs/{sha}` (with & without token):
                def raw_503_fallback_opener(
                    req: urllib.request.Request,
                    timeout: float = 30.0,
                ) -> HttpResponseProtocol:
                    """Simulates `raw.githubusercontent.com` HTTP 503 while serving `git/blobs` normally.

                    Args:
                        req: Outbound HTTP request.
                        timeout: Per-attempt timeout.

                    Returns:
                        `_MockHttpResponse` for GitHub REST metadata and `git/blobs` endpoints.

                    Raises:
                        urllib.error.HTTPError: Always (`503`) for `raw.githubusercontent.com`.
                    """
                    if "raw.githubusercontent.com" in req.full_url:
                        raise urllib.error.HTTPError(
                            req.full_url,
                            503,
                            "Backend.max_conn reached",
                            email.message.Message(),
                            None,
                        )
                    return gcc_opener(req, timeout)

                with unittest.mock.patch.dict(os.environ, {"GITHUB_TOKEN": "tok"}, clear=True):
                    fetch_gcc_cobol_suite(
                        tmp / "gcc_blob_api_authed",
                        max_workers=2,
                        opener=raw_503_fallback_opener,
                        sleep_fn=lambda _: None,
                    )
                with unittest.mock.patch.dict(os.environ, {}, clear=True):
                    fetch_gcc_cobol_suite(
                        tmp / "gcc_blob_api_anon",
                        max_workers=1,
                        opener=raw_503_fallback_opener,
                        sleep_fn=lambda _: None,
                    )

            # Blob SHA-1 mismatch error:
            with tc.assertRaises(RuntimeError):
                fetch_gcc_cobol_suite(
                    tmp / "gcc_bad_blob",
                    max_workers=1,
                    opener=lambda r, timeout=30.0: (
                        _MockHttpResponse(b"CORRUPT")
                        if "raw.githubusercontent.com" in r.full_url
                        else gcc_opener(r, timeout)
                    ),
                    sleep_fn=lambda _: None,
                )

            # TypeError & truncated tree guards:
            with tc.assertRaises(TypeError):
                fetch_gcc_cobol_suite(
                    tmp / "gcc_t1",
                    opener=lambda _r, timeout=30.0: _MockHttpResponse(b"[]"),
                    sleep_fn=lambda _: None,
                )
            with tc.assertRaises(TypeError):
                fetch_gcc_cobol_suite(
                    tmp / "gcc_t2",
                    opener=lambda r, timeout=30.0: (
                        _MockHttpResponse(b'{"sha":"1"}') if "cobol-dg.exp" in r.full_url else _MockHttpResponse(b"{}")
                    ),
                    sleep_fn=lambda _: None,
                )
            with tc.assertRaises(TypeError):
                fetch_gcc_cobol_suite(
                    tmp / "gcc_t3",
                    opener=lambda r, timeout=30.0: (
                        _MockHttpResponse(b"[]") if "tree/g1" in r.full_url else gcc_opener(r, timeout)
                    ),
                    sleep_fn=lambda _: None,
                )
            with tc.assertRaises(RuntimeError):
                fetch_gcc_cobol_suite(
                    tmp / "gcc_trunc",
                    opener=lambda r, timeout=30.0: (
                        _MockHttpResponse(b'{"truncated":true}') if "tree/g1" in r.full_url else gcc_opener(r, timeout)
                    ),
                    sleep_fn=lambda _: None,
                )

        # `main()` CLI dispatch (explicit `--cache-dir`, default cache dir, and `RuntimeError` -> `1`):
        with (
            unittest.mock.patch.object(sys.modules[__name__], "fetch_nist_suite"),
            unittest.mock.patch.object(sys.modules[__name__], "fetch_gnucobol_suite"),
            unittest.mock.patch.object(sys.modules[__name__], "fetch_gcc_cobol_suite"),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            assert main(["--cache-dir", str(tmp / "cli_cache")]) == 0
            assert main([]) == 0

        with (
            unittest.mock.patch.object(
                sys.modules[__name__],
                "fetch_nist_suite",
                side_effect=RuntimeError("network offline"),
            ),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            assert main(["--cache-dir", str(tmp / "cli_fail")]) == 1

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
        help="Run offline cryptographic and HTTP-retry self-tests and exit.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    cache_dir = pathlib.Path(args.cache_dir).resolve() if args.cache_dir else repo_root / ".upstream-cache"
    cache_dir.mkdir(parents=True, exist_ok=True)

    try:
        fetch_nist_suite(cache_dir)
        fetch_gnucobol_suite(cache_dir)
        fetch_gcc_cobol_suite(cache_dir)
    except RuntimeError as exc:
        print(f"fetch_upstream_tests.py: error: {exc}", file=sys.stderr)
        return 1

    print(f"All upstream test suites fetched and cryptographically verified in {cache_dir}.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
