# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""`llvm-lit` suite configuration for `coblang` ported COBOL conformance wrappers."""

from __future__ import annotations

import argparse
import importlib
import os
import runpy
import sys
import types
import unittest.mock
from collections.abc import Sequence
from typing import Protocol, cast


class _LitTestingConfig(Protocol):
    """Typed protocol stub describing the ambient `config` object injected by `llvm-lit`."""

    name: str
    test_format: object
    suffixes: list[str]
    test_source_root: str
    test_exec_root: str
    substitutions: list[tuple[str, str]]


def _resolve_sh_test_format() -> object:
    """Resolves `lit.formats.ShTest()` when `llvm-lit` is available, or `"ShTest"` fallback.

    Returns:
        Configured `ShTest` test format instance or fallback marker string.
    """
    lit_formats = sys.modules.get("lit.formats")
    if lit_formats is None:
        try:
            lit_formats = importlib.import_module("lit.formats")
        except ImportError:
            return "ShTest"
    return cast("object", lit_formats.ShTest())


def configure_lit_suite(cfg: _LitTestingConfig, source_file: str) -> None:
    """Populates `llvm-lit` suite attributes and `%coblang_test` substitution on `cfg`.

    Args:
        cfg: Target `llvm-lit` `TestingConfig` object.
        source_file: Path to `lit.cfg.py` (`__file__`).
    """
    cfg.name = "coblang"
    cfg.test_format = _resolve_sh_test_format()
    cfg.suffixes = [".test", ".lit.test"]
    cfg.test_source_root = os.path.dirname(source_file)
    cfg.test_exec_root = os.environ.get(
        "COBLANG_LIT_EXEC_ROOT", os.path.join(cfg.test_source_root, ".tmp", "lit")
    )
    coblang_test_bin = os.environ.get("COBLANG_TEST_BIN", "coblang-test")
    cfg.substitutions.append(("%coblang_test", coblang_test_bin))


def run_self_test() -> int:
    """Runs branch-complete unit tests for `configure_lit_suite` and `lit` ambient loading.

    Returns:
        Exit code `0` when all assertions succeed.
    """

    class _FakeConfig:
        """Minimal `TestingConfig` test double."""

        def __init__(self) -> None:
            """Initializes empty config fields."""
            self.name = ""
            self.test_format: object = None
            self.suffixes: list[str] = []
            self.test_source_root = ""
            self.test_exec_root = ""
            self.substitutions: list[tuple[str, str]] = []

    fake_lit_pkg = types.ModuleType("lit")
    fake_formats_mod = types.ModuleType("lit.formats")

    class _FakeShTest:
        """Stub `lit.formats.ShTest` class."""

    fake_formats_mod.ShTest = _FakeShTest  # type: ignore[attr-defined]
    clean_mods = {
        k: v for k, v in sys.modules.items() if k not in ("lit", "lit.formats")
    }
    with (
        unittest.mock.patch.dict(sys.modules, clean_mods, clear=True),
        unittest.mock.patch.object(
            importlib, "import_module", side_effect=ImportError("lit.formats")
        ),
    ):
        cfg_no_lit = _FakeConfig()
        configure_lit_suite(cfg_no_lit, __file__)
        assert cfg_no_lit.name == "coblang"
        assert cfg_no_lit.test_format == "ShTest"
        assert (
            "%coblang_test",
            os.environ.get("COBLANG_TEST_BIN", "coblang-test"),
        ) in (cfg_no_lit.substitutions)

    with unittest.mock.patch.dict(
        sys.modules, {"lit": fake_lit_pkg, "lit.formats": fake_formats_mod}
    ):
        ambient_cfg = _FakeConfig()
        runpy.run_path(
            __file__, init_globals={"config": ambient_cfg}, run_name="lit_cfg_loaded"
        )
        assert ambient_cfg.name == "coblang"
        assert isinstance(ambient_cfg.test_format, _FakeShTest)

    assert main([]) == 0
    print("lit.cfg.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point supporting `--self-test`.

    Args:
        argv: Optional CLI arguments excluding `sys.argv[0]`.

    Returns:
        Exit status `0` on success.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run branch-complete unit self-tests for lit.cfg.py.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()
    return 0


if "config" in globals():
    configure_lit_suite(cast("_LitTestingConfig", globals()["config"]), __file__)
elif __name__ == "__main__":
    sys.exit(main())
