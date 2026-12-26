# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Content-addressed SHA-256 per-file cache for workspace documentation audits."""

from __future__ import annotations

import contextlib
import dataclasses
import hashlib
import json
import os
import pathlib
from collections.abc import Callable
from typing import TypedDict, cast


def _compute_package_code_digest() -> str:
    """Computes a combined SHA-256 digest of `coblang_doc_audit` Python module sources.

    Automatically invalidates cached audit outcomes whenever auditor rules change.

    Returns:
        First 16 hex characters of the package source SHA-256 digest.
    """
    pkg_dir = pathlib.Path(__file__).resolve().parent
    hasher = hashlib.sha256()
    for py_file in sorted(pkg_dir.glob("*.py")):
        hasher.update(py_file.name.encode("utf-8"))
        hasher.update(py_file.read_bytes())
    return hasher.hexdigest()[:16]


CACHE_SCHEMA_VERSION = f"coblang-doc-audit-v2-{_compute_package_code_digest()}"


class _CachedRecordDict(TypedDict):
    """Serialized JSON structure for a single cached file audit outcome.

    Attributes:
        sha256: Hexadecimal SHA-256 digest of the raw file contents.
        documented: Documented unit count for the file.
        total: Total auditable unit count for the file.
        errors: Deterministic violation strings for the file.
    """

    sha256: str
    documented: int
    total: int
    errors: list[str]


class _CachePayloadDict(TypedDict):
    """Serialized root JSON dictionary persisted on disk by `DocAuditCache`.

    Attributes:
        schema: Cache schema version identifier.
        entries: Mapping of `"<domain>:<rel_posix_path>"` keys to `_CachedRecordDict`.
    """

    schema: str
    entries: dict[str, _CachedRecordDict]


@dataclasses.dataclass(frozen=True)
class FileAuditOutcome:
    """Immutable documentation audit result for a single repository source file.

    Attributes:
        documented: Count of documented items/arguments in the file.
        total: Count of all auditable items/arguments in the file.
        errors: Tuple of human-readable violation strings (`()` when 100% compliant).
    """

    documented: int
    total: int
    errors: tuple[str, ...]


def resolve_default_doc_cache_path(repo_root: pathlib.Path) -> pathlib.Path | None:
    """Resolves the `.git`-scoped cache path when `repo_root` is a real Git worktree.

    Synthetic temporary workspaces created inside unit tests lack `.git/` and therefore
    return `None`, avoiding unexpected cache files inside test fixture directories. Also
    returns `None` when `COBLANG_NO_QUALITY_CACHE=1` disables cached audit shortcuts.

    Args:
        repo_root: Candidate repository root directory.

    Returns:
        Path to `.git/coblang-quality-cache/doc-audit-v1.json`, or `None` when disabled/absent.
    """
    if os.environ.get("COBLANG_NO_QUALITY_CACHE") == "1":
        return None
    git_dir = repo_root / ".git"
    if git_dir.is_dir():
        return git_dir / "coblang-quality-cache" / "doc-audit-v1.json"
    return None


class DocAuditCache:
    """Content-addressed per-file documentation coverage audit cache.

    Attributes:
        _cache_path: Backing JSON file path (`None` disables disk persistence).
        _entries: In-memory map of `"<domain>:<rel_path>"` to `_CachedRecordDict`.
        _dirty: Whether `_entries` has unsaved mutations.
    """

    def __init__(self, cache_path: pathlib.Path | None) -> None:
        """Initializes `DocAuditCache` and loads existing entries when `cache_path` is valid.

        Args:
            cache_path: Optional JSON file path used to load and persist cached outcomes.
        """
        self._cache_path = cache_path
        self._entries: dict[str, _CachedRecordDict] = {}
        self._dirty = False
        if cache_path is not None and cache_path.is_file():
            self._load_from_disk(cache_path)

    def _load_from_disk(self, path: pathlib.Path) -> None:
        """Reads and validates serialized cache entries from `path`, ignoring corrupt files.

        Args:
            path: Existing cache JSON file on disk.
        """
        try:
            raw = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return
        if not isinstance(raw, dict) or raw.get("schema") != CACHE_SCHEMA_VERSION:
            return
        entries_obj = raw.get("entries")
        if isinstance(entries_obj, dict):
            self._entries = cast("dict[str, _CachedRecordDict]", dict(entries_obj))

    def audit_or_get(
        self,
        domain: str,
        rel_label: str,
        source_text: str,
        compute_fn: Callable[[str, str], tuple[int, int, list[str]]],
    ) -> FileAuditOutcome:
        """Returns the cached `FileAuditOutcome` on SHA-256 match, or invokes `compute_fn`.

        Args:
            domain: Language/auditor namespace tag (`"rust"`, `"c_cpp"`, `"shell"`).
            rel_label: Normalized repository-relative path string.
            source_text: Full UTF-8 text of the source file.
            compute_fn: Pure `(source_text, rel_label) -> (documented, total, errors)` callback.

        Returns:
            Verified `FileAuditOutcome` for `(rel_label, source_text)`.
        """
        digest = hashlib.sha256(source_text.encode("utf-8")).hexdigest()
        key = f"{domain}:{rel_label}"
        hit = self._entries.get(key)
        if hit is not None and hit.get("sha256") == digest:
            return FileAuditOutcome(
                documented=int(hit["documented"]),
                total=int(hit["total"]),
                errors=tuple(str(e) for e in hit["errors"]),
            )
        doc_c, tot_c, errs = compute_fn(source_text, rel_label)
        self._entries[key] = {
            "sha256": digest,
            "documented": doc_c,
            "total": tot_c,
            "errors": list(errs),
        }
        self._dirty = True
        return FileAuditOutcome(documented=doc_c, total=tot_c, errors=tuple(errs))

    def save(self) -> None:
        """Atomically writes updated cache entries to `self._cache_path` when dirty."""
        if self._cache_path is None or not self._dirty:
            return
        payload: _CachePayloadDict = {
            "schema": CACHE_SCHEMA_VERSION,
            "entries": self._entries,
        }
        with contextlib.suppress(OSError):
            self._cache_path.parent.mkdir(parents=True, exist_ok=True)
            tmp_path = self._cache_path.with_name(f"{self._cache_path.name}.{os.getpid()}.tmp")
            tmp_path.write_text(json.dumps(payload), encoding="utf-8")
            tmp_path.replace(self._cache_path)
            self._dirty = False
