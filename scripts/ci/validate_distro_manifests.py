#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Validates OS distribution packaging manifests against workspace `Cargo.toml` metadata.

Audits all six clean-room distribution recipes under `packaging/`:
1. Homebrew (`packaging/homebrew/coblang.rb`)
2. Debian / Ubuntu (`packaging/debian/{control,rules,copyright}`)
3. Fedora / RHEL RPM (`packaging/rpm/coblang.spec`)
4. Arch Linux (`packaging/arch/PKGBUILD`)
5. Nix Flake (`packaging/nix/flake.nix`)
6. Windows WinGet (`packaging/winget/SamuelMarks.coblang.yaml`)
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import io
import pathlib
import re
import sys
import tempfile
from collections.abc import Sequence


@dataclasses.dataclass(frozen=True)
class DistroManifestSpec:
    """Validation rules for a single distribution packaging recipe file.

    Attributes:
        rel_path: Repository-relative path to the packaging manifest file.
        version_pattern: Regex template where `{version}` must match `Cargo.toml`'s workspace version.
        required_tokens: Substrings that must appear inside the manifest text.
    """

    rel_path: str
    version_pattern: str | None
    required_tokens: tuple[str, ...]


MANIFEST_SPECS: tuple[DistroManifestSpec, ...] = (
    DistroManifestSpec(
        rel_path="packaging/homebrew/coblang.rb",
        version_pattern=r'version\s+"{version}"',
        required_tokens=(
            "SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception",
            "coblang_gdb.py",
            "coblang_lldb.py",
            "cobc-shim",
            "gcobol-shim",
        ),
    ),
    DistroManifestSpec(
        rel_path="packaging/debian/control",
        version_pattern=r"Version:\s+{version}",
        required_tokens=(
            "SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception",
            "Package: coblang",
            "s390x",
            "ppc64el",
            "riscv64",
        ),
    ),
    DistroManifestSpec(
        rel_path="packaging/debian/rules",
        version_pattern=None,
        required_tokens=(
            "SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception",
            "libcoblang_rt.so",
            "coblang_gdb.py",
        ),
    ),
    DistroManifestSpec(
        rel_path="packaging/debian/copyright",
        version_pattern=None,
        required_tokens=("License: Apache-2.0 WITH LLVM-exception",),
    ),
    DistroManifestSpec(
        rel_path="packaging/rpm/coblang.spec",
        version_pattern=r"Version:\s+{version}",
        required_tokens=(
            "SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception",
            "License:        Apache-2.0 WITH LLVM-exception",
            "coblang_gdb.py",
            "libcob.h",
        ),
    ),
    DistroManifestSpec(
        rel_path="packaging/arch/PKGBUILD",
        version_pattern=r"pkgver={version}",
        required_tokens=(
            "SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception",
            "Apache-2.0 WITH LLVM-exception",
            "coblang_gdb.py",
        ),
    ),
    DistroManifestSpec(
        rel_path="packaging/nix/flake.nix",
        version_pattern=r'version\s*=\s*"{version}";',
        required_tokens=(
            "SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception",
            "asl20LLVM",
            "coblang_gdb.py",
        ),
    ),
    DistroManifestSpec(
        rel_path="packaging/winget/SamuelMarks.coblang.yaml",
        version_pattern=r"PackageVersion:\s+{version}",
        required_tokens=(
            "SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception",
            "PackageIdentifier: SamuelMarks.coblang",
            "License: Apache-2.0 WITH LLVM-exception",
        ),
    ),
)


def read_workspace_version(cargo_toml_path: pathlib.Path) -> str:
    """Extracts `[workspace.package] version = "..."` from `Cargo.toml`.

    Args:
        cargo_toml_path: Path to the root `Cargo.toml` file.

    Returns:
        Workspace package semver string (e.g. `"0.0.2"`).

    Raises:
        ValueError: If `[workspace.package] version` cannot be parsed.
    """
    text = cargo_toml_path.read_text(encoding="utf-8")
    match = re.search(
        r'(?ms)^\[workspace\.package\]\s.*?^version\s*=\s*"([^"]+)"', text
    )
    if match is None:
        raise ValueError(f"missing [workspace.package] version in {cargo_toml_path}")
    return match.group(1).strip()


def validate_all_distro_manifests(repo_root: pathlib.Path) -> list[str]:
    """Audits all `MANIFEST_SPECS` under `repo_root` against `Cargo.toml`'s workspace version.

    Args:
        repo_root: Repository root directory containing `Cargo.toml` and `packaging/`.

    Returns:
        List of human-readable validation error strings (`[]` when all manifests are valid).
    """
    cargo_toml = repo_root / "Cargo.toml"
    if not cargo_toml.is_file():
        return [f"missing Cargo.toml at {cargo_toml}"]
    try:
        version = read_workspace_version(cargo_toml)
    except ValueError as exc:
        return [str(exc)]

    errors: list[str] = []
    escaped_ver = re.escape(version)
    for spec in MANIFEST_SPECS:
        manifest_path = repo_root / spec.rel_path
        if not manifest_path.is_file():
            errors.append(f"missing packaging manifest: {spec.rel_path}")
            continue
        content = manifest_path.read_text(encoding="utf-8")
        if spec.version_pattern is not None:
            pat = spec.version_pattern.format(version=escaped_ver)
            if re.search(pat, content) is None:
                errors.append(
                    f"version mismatch in {spec.rel_path}: expected `{version}` ({pat})"
                )
        for tok in spec.required_tokens:
            if tok not in content:
                errors.append(f"missing required token `{tok}` in {spec.rel_path}")
    return errors


def run_self_test(repo_root: pathlib.Path) -> int:
    """Runs branch-complete positive and negative validation tests plus live repository audit.

    Args:
        repo_root: Repository root directory.

    Returns:
        Exit code `0` when all self-tests and live checks succeed, `1` otherwise.
    """
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = pathlib.Path(tmp)
        assert validate_all_distro_manifests(tmp_path) == [
            f"missing Cargo.toml at {tmp_path / 'Cargo.toml'}"
        ]
        (tmp_path / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        bad_ver_errs = validate_all_distro_manifests(tmp_path)
        assert (
            len(bad_ver_errs) == 1
            and "missing [workspace.package] version" in bad_ver_errs[0]
        )

        (tmp_path / "Cargo.toml").write_text(
            '[workspace.package]\nversion = "9.9.9"\n', encoding="utf-8"
        )
        missing_file_errs = validate_all_distro_manifests(tmp_path)
        assert len(missing_file_errs) == len(MANIFEST_SPECS)

        brew_file = tmp_path / "packaging" / "homebrew" / "coblang.rb"
        brew_file.parent.mkdir(parents=True, exist_ok=True)
        brew_file.write_text('version "0.0.1"\n', encoding="utf-8")
        mismatch_errs = validate_all_distro_manifests(tmp_path)
        assert any(
            "version mismatch in packaging/homebrew/coblang.rb" in e
            for e in mismatch_errs
        )
        assert any("missing required token" in e for e in mismatch_errs)

        err_buf = io.StringIO()
        with contextlib.redirect_stderr(err_buf):
            assert main(["--repo-root", str(tmp_path)]) == 1
        assert "packaging/homebrew/coblang.rb" in err_buf.getvalue()

    out_buf = io.StringIO()
    with contextlib.redirect_stdout(out_buf):
        live_rc = main(["--repo-root", str(repo_root)])
    print("validate_distro_manifests.py: self-test and manifest audit passed.")
    return live_rc


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for validating distribution packaging recipes.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Process exit status (`0` on success, `1` on validation failure).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run negative/positive self-tests and audit live packaging manifests.",
    )
    parser.add_argument(
        "--repo-root",
        type=pathlib.Path,
        default=pathlib.Path(__file__).resolve().parent.parent.parent,
        help="Repository root directory containing Cargo.toml and packaging/.",
    )
    args = parser.parse_args(argv)
    repo_root = args.repo_root.resolve()
    if args.self_test:
        return run_self_test(repo_root)
    errors = validate_all_distro_manifests(repo_root)
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1
    print("All distribution packaging manifests validated.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
