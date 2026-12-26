# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Unified tagged error hierarchy for `coblang` Python quality, coverage, and CI tooling.

Mirrors the workspace-wide Rust `CoblangError` (`derive_more`) design in Python so every
tool failure carries a strongly-typed `CoblangToolErrorCode` discriminant and structured
diagnostic context rather than ad-hoc untyped exception strings.
"""

from __future__ import annotations

import dataclasses
import enum


class CoblangToolErrorCode(enum.Enum):
    """Enumerated failure categories across `coblang` Python quality and build scripts.

    Attributes:
        POLICY_VIOLATION: Workspace, lint, doc, clean-room, or file-size policy failure.
        TOOLCHAIN_MISSING: Required compiler, linter, or coverage binary unavailable.
        SUBPROCESS_FAILED: External command exited with a non-zero status code.
        COVERAGE_INCOMPLETE: Rust, C FFI, Python, Shell, WASM, or ESM coverage below 100%.
        SELF_TEST_FAILED: Built-in `--self-test` unit suite reported a failure.
    """

    POLICY_VIOLATION = "policy_violation"
    TOOLCHAIN_MISSING = "toolchain_missing"
    SUBPROCESS_FAILED = "subprocess_failed"
    COVERAGE_INCOMPLETE = "coverage_incomplete"
    SELF_TEST_FAILED = "self_test_failed"


@dataclasses.dataclass(frozen=True)
class CoblangToolErrorContext:
    """Immutable structured payload attached to every `CoblangToolError`.

    Attributes:
        code: Strongly-typed `CoblangToolErrorCode` discriminant.
        component: Subsystem or gate name that raised the error.
        detail: Human-readable diagnostic explanation.
    """

    code: CoblangToolErrorCode
    component: str
    detail: str


class CoblangToolError(RuntimeError):
    """Single unified exception type raised across `coblang_quality` gates.

    Subclasses `RuntimeError` so callers catching `RuntimeError` remain compatible while
    exposing strongly-typed `context` metadata (`code`, `component`, `detail`).

    Attributes:
        context: Structured `CoblangToolErrorContext` describing the failure.
    """

    def __init__(
        self,
        code: CoblangToolErrorCode,
        component: str,
        detail: str,
    ) -> None:
        """Initializes `CoblangToolError` with a typed discriminant and component context.

        Args:
            code: `CoblangToolErrorCode` category.
            component: Gate or subsystem identifier (e.g. `"llvm_cov"`, `"c_ffi_cov"`).
            detail: Detailed failure message.
        """
        self.context = CoblangToolErrorContext(
            code=code,
            component=component,
            detail=detail,
        )
        super().__init__(f"[{code.value}:{component}] {detail}")
