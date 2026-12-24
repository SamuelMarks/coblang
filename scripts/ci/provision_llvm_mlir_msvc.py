#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Provisions cached MSVC-compatible (`/MD` `MultiThreadedDLL`) LLVM + MLIR 20 / 23 SDKs.

Designed for GitHub Actions Windows runners (`windows-latest` `x64` and `windows-11-arm`
`arm64`) as well as local Windows MSVC workstations:
1. Checks whether `<prefix>` (default `C:/llvm-mlir-<ver>-<arch>`) already contains a
   verified SDK (`bin/llvm-config.exe`, `include/mlir-c/IR.h`, and `lib/MLIRIR.lib` or
   `lib/LLVM-C.lib`) restored via `actions/cache`.
2. On cache miss, downloads a prebuilt archive when `COBLANG_MSVC_LLVM_SDK_URL` is set,
   or builds a minimal `llvm-project` CMake + Ninja configuration (`LLVM_ENABLE_PROJECTS=mlir;lld`,
   `LLVM_TARGETS_TO_BUILD=X86;AArch64;WebAssembly`, `CMAKE_BUILD_TYPE=Release`,
   `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL`, `LLVM_ENABLE_DIA_SDK=OFF`,
   `LLVM_ENABLE_ZLIB=OFF`, `LLVM_ENABLE_ZSTD=OFF`, tests/examples/benchmarks disabled)
   and stages only `bin/`, `include/{llvm,llvm-c,mlir,mlir-c}`, and `lib/{LLVM*,MLIR*}.lib`.
3. Exports `COBLANG_LLVM_VERSION`, `MLIR_SYS_<VER>0_PREFIX`, `LLVM_SYS_<VER>1_PREFIX`,
   `TABLEGEN_<VER>0_PREFIX`, and `PATH` into `$GITHUB_ENV` and `$GITHUB_PATH`.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import os
import pathlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile
from collections.abc import Sequence

LLVM_GIT_REFS: dict[str, str] = {
    "20": "llvmorg-20.1.8",
    "23": "llvmorg-23.1.7",
}

CMAKE_BUILD_TARGETS: tuple[str, ...] = (
    "install-llvm-headers",
    "install-mlir-headers",
    "llvm-config",
    "llvm-ar",
    "lld",
    # Required MLIR C-API, dialects, extensions, passes, and LLVM IR translation targets:
    "MLIRCAPIIR",
    "MLIRCAPIArith",
    "MLIRCAPIControlFlow",
    "MLIRCAPIFunc",
    "MLIRCAPILLVM",
    "MLIRCAPIMemRef",
    "MLIRCAPISCF",
    "MLIRCAPITarget",
    "MLIRCAPITransforms",
    "MLIRUBDialect",
    "MLIRIndexDialect",
    "MLIRDLTIDialect",
    "MLIRFuncAllExtensions",
    "MLIRSCFToControlFlow",
    "MLIRArithToLLVM",
    "MLIRControlFlowToLLVM",
    "MLIRFuncToLLVM",
    "MLIRMemRefToLLVM",
    "MLIRUBToLLVM",
    "MLIRIndexToLLVM",
    "MLIRReconcileUnrealizedCasts",
    "MLIRTargetLLVMIRExport",
    "MLIRTargetLLVMIRImport",
    "MLIRBuiltinToLLVMIRTranslation",
    "MLIRLLVMToLLVMIRTranslation",
    # Required LLVM middle-end, LTO, debug-info, and X86/AArch64 backend targets:
    "LLVMPasses",
    "LLVMLTO",
    "LLVMDebugInfoPDB",
    "LLVMDebugInfoDWARF",
    "LLVMDebugInfoCodeView",
    "LLVMSymbolize",
    "LLVMOption",
    "LLVMWindowsManifest",
    "LLVMX86CodeGen",
    "LLVMX86AsmParser",
    "LLVMX86Desc",
    "LLVMX86Disassembler",
    "LLVMX86Info",
    "LLVMX86TargetMCA",
    "LLVMAArch64CodeGen",
    "LLVMAArch64AsmParser",
    "LLVMAArch64Desc",
    "LLVMAArch64Disassembler",
    "LLVMAArch64Info",
    "LLVMAArch64Utils",
    "LLVMWebAssemblyCodeGen",
    "LLVMWebAssemblyAsmParser",
    "LLVMWebAssemblyDesc",
    "LLVMWebAssemblyDisassembler",
    "LLVMWebAssemblyInfo",
    "LLVMWebAssemblyUtils",
    "LLVMMCA",
)

REQUIRED_LLVM_COMPONENTS: tuple[str, ...] = (
    "all-targets",
    "core",
    "target",
    "targetparser",
    "analysis",
    "bitreader",
    "bitwriter",
    "irreader",
    "irprinter",
    "linker",
    "ipo",
    "instrumentation",
    "passes",
    "lto",
    "mc",
    "mcparser",
    "mcdisassembler",
    "asmprinter",
    "codegen",
    "selectiondag",
    "globalisel",
    "debuginfodwarf",
    "debuginfocodeview",
    "debuginfopdb",
    "object",
    "option",
    "remarks",
    "support",
    "demangle",
    "binaryformat",
    "profiledata",
)

STAGED_TOOL_NAMES: tuple[str, ...] = (
    "llvm-config.exe",
    "llvm-ar.exe",
    "mlir-tblgen.exe",
    "llvm-tblgen.exe",
    "lld-link.exe",
    "wasm-ld.exe",
)

STAGED_HEADER_SUBDIRS: tuple[str, ...] = (
    "llvm",
    "llvm-c",
    "mlir",
    "mlir-c",
)


@dataclasses.dataclass(frozen=True)
class ProvisionSpec:
    """Strongly-typed specification for an MSVC LLVM + MLIR SDK provisioning run.

    Attributes:
        llvm_version: Major LLVM/MLIR version (`"20"` or `"23"`).
        arch: Target Windows architecture (`"x64"` or `"arm64"`).
        prefix: Destination installation prefix directory.
        sdk_url: Optional HTTPS URL to a prebuilt `.zip` or `.tar.gz` SDK archive.
        sdk_sha256: Optional expected SHA-256 hex digest for `sdk_url`.
        dry_run: When `True`, prints planned actions without cloning or building.
    """

    llvm_version: str
    arch: str
    prefix: pathlib.Path
    sdk_url: str | None
    sdk_sha256: str | None
    dry_run: bool


def default_prefix_for(
    llvm_version: str, arch: str, is_windows: bool = os.name == "nt"
) -> pathlib.Path:
    """Computes the canonical installation prefix for `(llvm_version, arch)`.

    Args:
        llvm_version: Major LLVM version (`"20"` or `"23"`).
        arch: Architecture token (`"x64"` or `"arm64"`).
        is_windows: Whether Windows `C:/llvm-mlir-...` path convention is used.

    Returns:
        `C:/llvm-mlir-<ver>-<arch>` on Windows or `<temp>/llvm-mlir-<ver>-<arch>` on POSIX.
    """
    if is_windows:
        return pathlib.Path(f"C:/llvm-mlir-{llvm_version}-{arch}")
    return pathlib.Path(tempfile.gettempdir()) / f"llvm-mlir-{llvm_version}-{arch}"


def is_valid_staged_sdk(prefix: pathlib.Path) -> bool:
    """Checks whether `prefix` already holds a complete staged LLVM + MLIR SDK.

    Args:
        prefix: Installation prefix directory to inspect.

    Returns:
        `True` if `llvm-config.exe`, `mlir-c/IR.h`, and MLIR/LLVM `.lib` files exist.
    """
    llvm_cfg = prefix / "bin" / "llvm-config.exe"
    wasm_ld = prefix / "bin" / "wasm-ld.exe"
    mlir_hdr = prefix / "include" / "mlir-c" / "IR.h"
    llvm_hdr = prefix / "include" / "llvm-c" / "Core.h"
    lib_dir = prefix / "lib"
    if not (
        llvm_cfg.is_file()
        and wasm_ld.is_file()
        and mlir_hdr.is_file()
        and llvm_hdr.is_file()
        and lib_dir.is_dir()
    ):
        return False
    has_mlir_lib = (
        (lib_dir / "MLIRIR.lib").is_file()
        and (lib_dir / "MLIRCAPITarget.lib").is_file()
    ) or (lib_dir / "MLIRPublicAPI.lib").is_file()
    has_llvm_lib = (
        (lib_dir / "LLVMCore.lib").is_file()
        and (lib_dir / "LLVMWebAssemblyCodeGen.lib").is_file()
    ) or (lib_dir / "LLVM-C.lib").is_file()
    return has_mlir_lib and has_llvm_lib


def build_cmake_configure_args(
    source_llvm_dir: pathlib.Path,
    build_dir: pathlib.Path,
    install_dir: pathlib.Path,
    which_fn: object = None,
) -> list[str]:
    """Constructs minimal Release `/MD` CMake configuration arguments for `llvm-project/llvm`.

    Prefers `clang-cl.exe` (passing `/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH` for VS 18 STL
    compatibility and avoiding MSVC `HostARM64\\ARM64\\cl.exe` `C1001` backend ICEs on
    `OpDefinitionsGen.cpp` while compiling LLVM/MLIR templates ~2.5x faster than `cl.exe`).
    Falls back to `cl.exe` only when `clang-cl` is absent.

    Args:
        source_llvm_dir: Path to `llvm-project/llvm`.
        build_dir: CMake Ninja build directory.
        install_dir: Staging install directory (`CMAKE_INSTALL_PREFIX`).
        which_fn: Optional `shutil.which`-compatible callable for deterministic unit testing.

    Returns:
        Complete `cmake` CLI argument list.
    """
    lookup = shutil.which if which_fn is None else which_fn
    args = [
        "cmake",
        "-G",
        "Ninja",
        "-S",
        str(source_llvm_dir),
        "-B",
        str(build_dir),
        f"-DCMAKE_INSTALL_PREFIX={install_dir}",
        "-DCMAKE_BUILD_TYPE=Release",
        "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL",
        "-DLLVM_USE_CRT_RELEASE=MD",
        "-DLLVM_ENABLE_PROJECTS=mlir;lld",
        "-DLLVM_TARGETS_TO_BUILD=X86;AArch64;WebAssembly",
        "-DLLVM_ENABLE_DIA_SDK=OFF",
        "-DLLVM_ENABLE_ZLIB=OFF",
        "-DLLVM_ENABLE_ZSTD=OFF",
        "-DLLVM_ENABLE_TERMINFO=OFF",
        "-DLLVM_ENABLE_LIBXML2=OFF",
        "-DLLVM_ENABLE_ASSERTIONS=OFF",
        "-DLLVM_OPTIMIZED_TABLEGEN=OFF",
        "-DLLVM_INCLUDE_TESTS=OFF",
        "-DLLVM_INCLUDE_EXAMPLES=OFF",
        "-DLLVM_INCLUDE_BENCHMARKS=OFF",
        "-DLLVM_INCLUDE_DOCS=OFF",
        "-DLLVM_INCLUDE_UTILS=OFF",
        "-DLLVM_BUILD_UTILS=OFF",
        "-DLLVM_BUILD_TOOLS=OFF",
        "-DMLIR_INCLUDE_TESTS=OFF",
        "-DMLIR_INCLUDE_INTEGRATION_TESTS=OFF",
        "-DMLIR_INCLUDE_DOCS=OFF",
        "-DMLIR_ENABLE_EXECUTION_ENGINE=OFF",
        "-DMLIR_ENABLE_BINDINGS_PYTHON=OFF",
    ]
    clang_cl = lookup("clang-cl")  # type: ignore[operator]
    if clang_cl:
        args.append(f"-DCMAKE_C_COMPILER={clang_cl}")
        args.append(f"-DCMAKE_CXX_COMPILER={clang_cl}")
        args.append("-DCMAKE_C_FLAGS=/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH")
        args.append(
            "-DCMAKE_CXX_FLAGS=/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH "
            "/D_SILENCE_NONFLOATING_COMPLEX_DEPRECATION_WARNING"
        )
        lld_link = lookup("lld-link")  # type: ignore[operator]
        if lld_link:
            args.append(f"-DCMAKE_LINKER={lld_link}")
    else:
        cl_bin = lookup("cl")  # type: ignore[operator]
        if cl_bin:
            args.append(f"-DCMAKE_C_COMPILER={cl_bin}")
            args.append(f"-DCMAKE_CXX_COMPILER={cl_bin}")
            args.append(
                "-DCMAKE_CXX_FLAGS=/D_SILENCE_NONFLOATING_COMPLEX_DEPRECATION_WARNING"
            )
    return args


def compute_env_exports(spec: ProvisionSpec) -> dict[str, str]:
    """Builds the environment variable map required by `coblang-mlir-ffi` and Cargo.

    Args:
        spec: Active `ProvisionSpec`.

    Returns:
        Dictionary of exported environment key-value pairs.
    """
    ver = spec.llvm_version
    prefix_str = str(spec.prefix)
    return {
        "COBLANG_LLVM_VERSION": ver,
        f"MLIR_SYS_{ver}0_PREFIX": prefix_str,
        f"LLVM_SYS_{ver}1_PREFIX": prefix_str,
        f"TABLEGEN_{ver}0_PREFIX": prefix_str,
    }


def write_github_actions_exports(spec: ProvisionSpec) -> None:
    """Appends toolchain environment variables and `bin` path to `$GITHUB_ENV` / `$GITHUB_PATH`.

    Args:
        spec: Completed `ProvisionSpec`.
    """
    exports = compute_env_exports(spec)
    bin_dir = str(spec.prefix / "bin")
    gh_env = os.environ.get("GITHUB_ENV")
    if gh_env:
        with pathlib.Path(gh_env).open("a", encoding="utf-8") as handle:
            handle.writelines(f"{key}={val}\n" for key, val in exports.items())
    gh_path = os.environ.get("GITHUB_PATH")
    if gh_path:
        with pathlib.Path(gh_path).open("a", encoding="utf-8") as handle:
            handle.write(f"{bin_dir}\n")
    for key, val in exports.items():
        print(f"  export {key}={val}")
    print(f"  prepend PATH += {bin_dir}")


from typing import Literal, Protocol


class _TarSdkExtractable(Protocol):
    """Protocol for `TarFile`-like objects supporting `extractall`."""

    def extractall(
        self, path: pathlib.Path, *, filter: Literal["data"] | None = None
    ) -> None:
        """Extracts archive contents into `path`.

        Args:
            path: Destination directory.
            filter: Optional Python 3.12+ extraction safety filter (`"data"`).
        """


def _extract_tar_sdk(
    tf: _TarSdkExtractable,
    prefix: pathlib.Path,
    use_data_filter: bool = sys.version_info >= (3, 12),
) -> None:
    """Extracts `tf` into `prefix`, passing `filter="data"` on Python 3.12+.

    Args:
        tf: Open `TarFile`-compatible archive object.
        prefix: Destination SDK directory.
        use_data_filter: Whether `extractall` supports `filter="data"`.
    """
    if use_data_filter:
        tf.extractall(prefix, filter="data")
    else:
        tf.extractall(prefix)


def download_and_extract_sdk(
    url: str,
    expected_sha256: str | None,
    prefix: pathlib.Path,
) -> None:
    """Downloads a prebuilt `.zip` or `.tar.gz` MSVC LLVM+MLIR archive into `prefix`.

    Args:
        url: HTTPS URL to the SDK archive.
        expected_sha256: Optional SHA-256 hex digest to verify before extraction.
        prefix: Destination SDK directory.

    Raises:
        RuntimeError: On download error, SHA-256 mismatch, or unsupported archive extension.
    """
    with tempfile.TemporaryDirectory() as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        archive_name = url.rsplit("/", 1)[-1] or "llvm-sdk.zip"
        archive_path = tmp_dir / archive_name
        req = urllib.request.Request(
            url, headers={"User-Agent": "coblang-msvc-llvm-provisioner/0.1"}
        )
        with (
            urllib.request.urlopen(req, timeout=300) as resp,
            archive_path.open("wb") as out,
        ):
            shutil.copyfileobj(resp, out)

        if expected_sha256:
            digest = hashlib.sha256(archive_path.read_bytes()).hexdigest()
            if digest.lower() != expected_sha256.lower():
                raise RuntimeError(
                    f"SDK SHA-256 mismatch: expected {expected_sha256}, got {digest}"
                )

        if prefix.exists():
            shutil.rmtree(prefix)
        prefix.mkdir(parents=True, exist_ok=True)
        lower_name = archive_name.lower()
        if lower_name.endswith(".zip"):
            with zipfile.ZipFile(archive_path, "r") as zf:
                zf.extractall(prefix)
        elif lower_name.endswith((".tar.gz", ".tgz")):
            with tarfile.open(archive_path, "r:gz") as tf:
                _extract_tar_sdk(tf, prefix)
        else:
            raise RuntimeError(f"unsupported SDK archive format: {archive_name}")


def build_and_stage_from_source(
    spec: ProvisionSpec, is_windows: bool = os.name == "nt"
) -> None:
    """Clones `llvm-project`, builds minimal LLVM + MLIR with Ninja, and stages compact artifacts.

    Args:
        spec: Provisioning specification (`llvm_version`, `arch`, `prefix`).
        is_windows: Whether post-build `llvm-config.exe` execution checks run.

    Raises:
        RuntimeError: If `git`, `cmake`, or `ninja` fails or staged SDK validation fails.
    """
    git_ref = os.environ.get(
        f"COBLANG_LLVM_{spec.llvm_version}_GIT_REF",
        LLVM_GIT_REFS[spec.llvm_version],
    )
    work_root = spec.prefix.parent / f"_build_llvm_{spec.llvm_version}_{spec.arch}"
    if work_root.exists():
        shutil.rmtree(work_root)
    work_root.mkdir(parents=True, exist_ok=True)

    src_dir = work_root / "llvm-project"
    build_dir = work_root / "build"
    raw_install_dir = work_root / "raw-install"

    try:
        print(f"==> Cloning llvm-project ({git_ref}, depth=1)...")
        subprocess.run(
            [
                "git",
                "clone",
                "--depth",
                "1",
                "--branch",
                git_ref,
                "https://github.com/llvm/llvm-project.git",
                str(src_dir),
            ],
            check=True,
        )

        cmake_cmd = build_cmake_configure_args(
            src_dir / "llvm", build_dir, raw_install_dir
        )
        print(
            "==> Configuring minimal MSVC Release (/MD) LLVM + MLIR via CMake + Ninja..."
        )
        subprocess.run(cmake_cmd, check=True)

        print("==> Building & installing LLVM + MLIR libraries, headers, and tools...")
        subprocess.run(
            ["cmake", "--build", str(build_dir), "--target", *CMAKE_BUILD_TARGETS],
            check=True,
        )

        stage_compact_sdk(raw_install_dir, build_dir, spec.prefix)
    finally:
        shutil.rmtree(work_root, ignore_errors=True)

    if not is_valid_staged_sdk(spec.prefix):
        raise RuntimeError(
            f"staged MSVC LLVM/MLIR SDK at {spec.prefix} failed post-build validation"
        )
    if is_windows:
        llvm_cfg_exe = str(spec.prefix / "bin" / "llvm-config.exe")
        ver_out = subprocess.check_output(
            [llvm_cfg_exe, "--version"], text=True
        ).strip()
        if not ver_out.startswith(f"{spec.llvm_version}."):
            raise RuntimeError(
                f"staged llvm-config reported `{ver_out}`, expected `{spec.llvm_version}.x`"
            )
        subprocess.run(
            [llvm_cfg_exe, "--link-static", "--libnames", *REQUIRED_LLVM_COMPONENTS],
            stdout=subprocess.DEVNULL,
            check=True,
        )


def stage_compact_sdk(
    raw_install_dir: pathlib.Path,
    build_dir: pathlib.Path,
    prefix: pathlib.Path,
) -> None:
    """Copies only required `bin/`, `include/`, and `lib/` artifacts into `prefix`.

    Args:
        raw_install_dir: CMake header install tree (`install-llvm-headers` + `install-mlir-headers`).
        build_dir: CMake Ninja build tree containing `bin/*.exe` and `lib/*.lib`.
        prefix: Compact cached destination directory.
    """
    if prefix.exists():
        shutil.rmtree(prefix)
    (prefix / "bin").mkdir(parents=True, exist_ok=True)
    (prefix / "include").mkdir(parents=True, exist_ok=True)
    (prefix / "lib").mkdir(parents=True, exist_ok=True)

    for tool_name in STAGED_TOOL_NAMES:
        candidates = [
            raw_install_dir / "bin" / tool_name,
            build_dir / "bin" / tool_name,
        ]
        if tool_name in ("lld-link.exe", "wasm-ld.exe"):
            candidates.extend(
                (
                    raw_install_dir / "bin" / "lld.exe",
                    build_dir / "bin" / "lld.exe",
                )
            )
        for cand in candidates:
            if cand.is_file():
                shutil.copy2(cand, prefix / "bin" / tool_name)
                break

    for hdr_sub in STAGED_HEADER_SUBDIRS:
        src_hdr = raw_install_dir / "include" / hdr_sub
        if src_hdr.is_dir():
            shutil.copytree(src_hdr, prefix / "include" / hdr_sub)

    for lib_source_dir in (build_dir / "lib", raw_install_dir / "lib"):
        if lib_source_dir.is_dir():
            for lib_file in sorted(lib_source_dir.glob("*.lib")):
                if lib_file.name.startswith(("LLVM", "MLIR", "Remarks", "LTO")):
                    shutil.copy2(lib_file, prefix / "lib" / lib_file.name)


def run_self_test() -> int:
    """Executes offline unit tests covering prefix validation, CMake flags, and GitHub env exports.

    Returns:
        Exit code `0` on success.
    """
    with tempfile.TemporaryDirectory() as tmp_str:
        tmp = pathlib.Path(tmp_str)
        fake_prefix = tmp / "llvm-mlir-20-x64"
        assert not is_valid_staged_sdk(fake_prefix)

        (fake_prefix / "bin").mkdir(parents=True)
        (fake_prefix / "include" / "mlir-c").mkdir(parents=True)
        (fake_prefix / "include" / "llvm-c").mkdir(parents=True)
        (fake_prefix / "lib").mkdir(parents=True)
        (fake_prefix / "bin" / "llvm-config.exe").write_bytes(b"MZ")
        (fake_prefix / "bin" / "wasm-ld.exe").write_bytes(b"MZ")
        (fake_prefix / "include" / "mlir-c" / "IR.h").write_text(
            "/* ir */\n", encoding="utf-8"
        )
        (fake_prefix / "include" / "llvm-c" / "Core.h").write_text(
            "/* core */\n", encoding="utf-8"
        )
        (fake_prefix / "lib" / "MLIRIR.lib").write_bytes(b"LIB")
        (fake_prefix / "lib" / "LLVMCore.lib").write_bytes(b"LIB")
        (fake_prefix / "lib" / "LLVMWebAssemblyCodeGen.lib").write_bytes(b"LIB")
        assert not is_valid_staged_sdk(fake_prefix)
        (fake_prefix / "lib" / "MLIRCAPITarget.lib").write_bytes(b"LIB")
        assert is_valid_staged_sdk(fake_prefix)

        spec = ProvisionSpec(
            llvm_version="20",
            arch="x64",
            prefix=fake_prefix,
            sdk_url=None,
            sdk_sha256=None,
            dry_run=True,
        )
        exports = compute_env_exports(spec)
        assert exports["MLIR_SYS_200_PREFIX"] == str(fake_prefix)
        assert exports["LLVM_SYS_201_PREFIX"] == str(fake_prefix)
        assert exports["TABLEGEN_200_PREFIX"] == str(fake_prefix)

        cmake_both = build_cmake_configure_args(
            tmp / "src",
            tmp / "build",
            fake_prefix,
            which_fn=lambda name: {
                "cl": "C:/VC/cl.exe",
                "clang-cl": "C:/LLVM/clang-cl.exe",
                "lld-link": "C:/LLVM/lld-link.exe",
            }.get(name),
        )
        assert "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL" in cmake_both
        assert "-DLLVM_TARGETS_TO_BUILD=X86;AArch64;WebAssembly" in cmake_both
        assert "-DLLVM_BUILD_TOOLS=OFF" in cmake_both
        assert "-DLLVM_OPTIMIZED_TABLEGEN=OFF" in cmake_both
        assert "-DCMAKE_CXX_COMPILER=C:/LLVM/clang-cl.exe" in cmake_both
        assert "-DCMAKE_LINKER=C:/LLVM/lld-link.exe" in cmake_both
        assert (
            "-DCMAKE_C_FLAGS=/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH" in cmake_both
        )

        cmake_cl_only = build_cmake_configure_args(
            tmp / "src",
            tmp / "build",
            fake_prefix,
            which_fn=lambda name: "C:/VC/cl.exe" if name == "cl" else None,
        )
        assert "-DCMAKE_CXX_COMPILER=C:/VC/cl.exe" in cmake_cl_only
        assert (
            "-DCMAKE_C_FLAGS=/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH"
            not in cmake_cl_only
        )
        assert LLVM_GIT_REFS["20"] == "llvmorg-20.1.8"
        assert LLVM_GIT_REFS["23"] == "llvmorg-23.1.7"
        assert "install-mlir-libraries" not in CMAKE_BUILD_TARGETS
        assert "install-llvm-libraries" not in CMAKE_BUILD_TARGETS
        assert "MLIRArithToLLVM" in CMAKE_BUILD_TARGETS
        assert "MLIRCAPITarget" in CMAKE_BUILD_TARGETS
        assert "MLIRTargetLLVMIRImport" in CMAKE_BUILD_TARGETS
        assert "LLVMPasses" in CMAKE_BUILD_TARGETS
        assert "all-targets" in REQUIRED_LLVM_COMPONENTS

        raw_inst = tmp / "raw-inst"
        bld_dir = tmp / "bld-dir"
        (bld_dir / "bin").mkdir(parents=True)
        (bld_dir / "lib").mkdir(parents=True)
        (bld_dir / "bin" / "lld.exe").write_bytes(b"MZ")
        (bld_dir / "bin" / "llvm-ar.exe").write_bytes(b"MZ")
        (bld_dir / "bin" / "llvm-config.exe").write_bytes(b"MZ")
        (bld_dir / "lib" / "MLIRIR.lib").write_bytes(b"LIB")
        (bld_dir / "lib" / "MLIRCAPITarget.lib").write_bytes(b"LIB")
        (bld_dir / "lib" / "LLVMCore.lib").write_bytes(b"LIB")
        (bld_dir / "lib" / "LLVMWebAssemblyCodeGen.lib").write_bytes(b"LIB")
        (bld_dir / "lib" / "unrelated.lib").write_bytes(b"LIB")
        (raw_inst / "include" / "mlir-c").mkdir(parents=True)
        (raw_inst / "include" / "llvm-c").mkdir(parents=True)
        (raw_inst / "include" / "mlir-c" / "IR.h").write_text(
            "/* ir */\n", encoding="utf-8"
        )
        (raw_inst / "include" / "llvm-c" / "Core.h").write_text(
            "/* core */\n", encoding="utf-8"
        )
        staged_out = tmp / "staged-out"
        staged_out.mkdir()
        stage_compact_sdk(raw_inst, bld_dir, staged_out)
        assert is_valid_staged_sdk(staged_out)
        assert (staged_out / "bin" / "lld-link.exe").is_file()
        assert (staged_out / "bin" / "wasm-ld.exe").is_file()
        assert (staged_out / "bin" / "llvm-ar.exe").is_file()

        import contextlib
        import io
        import unittest
        import unittest.mock

        tc = unittest.TestCase()
        assert "llvm-mlir-20-x64" in str(
            default_prefix_for("20", "x64", is_windows=True)
        )
        assert "llvm-mlir-20-x64" in str(
            default_prefix_for("20", "x64", is_windows=False)
        )

        cmake_clang_no_lld = build_cmake_configure_args(
            tmp / "src",
            tmp / "build",
            fake_prefix,
            which_fn=lambda name: (
                "C:/LLVM/clang-cl.exe" if name == "clang-cl" else None
            ),
        )
        assert not any(a.startswith("-DCMAKE_LINKER=") for a in cmake_clang_no_lld)
        cmake_none = build_cmake_configure_args(
            tmp / "src", tmp / "build", fake_prefix, which_fn=lambda _name: None
        )
        assert not any(a.startswith("-DCMAKE_C_COMPILER=") for a in cmake_none)

        gh_env = tmp / "gh_env.txt"
        gh_path = tmp / "gh_path.txt"
        with contextlib.redirect_stdout(io.StringIO()):
            with unittest.mock.patch.dict(os.environ, {}, clear=True):
                write_github_actions_exports(spec)
            with unittest.mock.patch.dict(
                os.environ,
                {"GITHUB_ENV": str(gh_env), "GITHUB_PATH": str(gh_path)},
                clear=True,
            ):
                write_github_actions_exports(spec)
        assert "MLIR_SYS_200_PREFIX=" in gh_env.read_text(encoding="utf-8")
        assert str(fake_prefix / "bin") in gh_path.read_text(encoding="utf-8")

        # `download_and_extract_sdk` across `.zip`, `.tar.gz`, SHA mismatch, and unsupported ext:
        sdk_zip = tmp / "sdk.zip"
        with zipfile.ZipFile(sdk_zip, "w") as zf:
            for item in staged_out.rglob("*"):
                if item.is_file():
                    zf.write(item, arcname=item.relative_to(staged_out).as_posix())
        sdk_zip_bytes = sdk_zip.read_bytes()
        sdk_zip_sha = hashlib.sha256(sdk_zip_bytes).hexdigest()

        zip_dst = tmp / "zip-dst"
        zip_dst.mkdir()
        with unittest.mock.patch(
            "urllib.request.urlopen",
            return_value=contextlib.closing(io.BytesIO(sdk_zip_bytes)),
        ):
            download_and_extract_sdk("https://x.invalid/sdk.zip", sdk_zip_sha, zip_dst)
        assert is_valid_staged_sdk(zip_dst)

        with (
            unittest.mock.patch(
                "urllib.request.urlopen",
                return_value=contextlib.closing(io.BytesIO(sdk_zip_bytes)),
            ),
            tc.assertRaises(RuntimeError),
        ):
            download_and_extract_sdk(
                "https://x.invalid/sdk.zip", "0" * 64, tmp / "bad-sha"
            )

        sdk_tar = tmp / "sdk.tar.gz"
        with tarfile.open(sdk_tar, "w:gz") as tf:
            tf.add(
                staged_out / "bin" / "llvm-config.exe", arcname="bin/llvm-config.exe"
            )
        sdk_tar_bytes = sdk_tar.read_bytes()
        with unittest.mock.patch(
            "urllib.request.urlopen",
            return_value=contextlib.closing(io.BytesIO(sdk_tar_bytes)),
        ):
            download_and_extract_sdk(
                "https://x.invalid/sdk.tar.gz", None, tmp / "tar-dst"
            )
        assert (tmp / "tar-dst" / "bin" / "llvm-config.exe").is_file()

        with (
            unittest.mock.patch(
                "urllib.request.urlopen",
                return_value=contextlib.closing(io.BytesIO(b"7z")),
            ),
            tc.assertRaises(RuntimeError),
        ):
            download_and_extract_sdk("https://x.invalid/sdk.7z", None, tmp / "7z-dst")

        # `build_and_stage_from_source` across pre-existing work_root, invalid output, version mismatch, and success:
        src_dest = tmp / "from-src"
        (tmp / "_build_llvm_20_x64").mkdir()
        src_spec = ProvisionSpec("20", "x64", src_dest, None, None, False)
        with (
            contextlib.redirect_stdout(io.StringIO()),
            unittest.mock.patch("subprocess.run"),
            tc.assertRaises(RuntimeError),
        ):
            build_and_stage_from_source(src_spec, is_windows=False)

        def populate_stage(
            _raw: pathlib.Path, _bld: pathlib.Path, dst: pathlib.Path
        ) -> None:
            """Populates `dst` with `staged_out` for `build_and_stage_from_source` tests.

            Args:
                _raw: Ignored raw install dir.
                _bld: Ignored build dir.
                dst: Destination SDK prefix.
            """
            if dst.exists():
                shutil.rmtree(dst)
            shutil.copytree(staged_out, dst)

        with (
            contextlib.redirect_stdout(io.StringIO()),
            unittest.mock.patch("subprocess.run"),
            unittest.mock.patch.object(
                sys.modules[__name__], "stage_compact_sdk", populate_stage
            ),
        ):
            build_and_stage_from_source(src_spec, is_windows=False)
            with (
                unittest.mock.patch("subprocess.check_output", return_value="19.0.0\n"),
                tc.assertRaises(RuntimeError),
            ):
                build_and_stage_from_source(src_spec, is_windows=True)
            with unittest.mock.patch(
                "subprocess.check_output", return_value="20.1.8\n"
            ):
                build_and_stage_from_source(src_spec, is_windows=True)

        # `main()` across cache hit, dry-run, sdk_url ok, sdk_url bad layout, and source build:
        assert default_prefix_for("20", "x64", is_windows=True) == pathlib.Path(
            "C:/llvm-mlir-20-x64"
        )
        assert (
            default_prefix_for("20", "x64", is_windows=False)
            == pathlib.Path(tempfile.gettempdir()) / "llvm-mlir-20-x64"
        )
        with (
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(io.StringIO()),
            unittest.mock.patch.dict(os.environ, {}, clear=True),
        ):
            assert main(["--prefix", str(staged_out)]) == 0
            assert main(["--dry-run", "--prefix", str(tmp / "cli-dry")]) == 0
            with unittest.mock.patch.object(
                sys.modules[__name__],
                "default_prefix_for",
                return_value=tmp / "cli-default-dry",
            ):
                assert main(["--dry-run"]) == 0
            fake_tf = unittest.mock.Mock()
            _extract_tar_sdk(fake_tf, tmp, use_data_filter=True)
            _extract_tar_sdk(fake_tf, tmp, use_data_filter=False)
            assert fake_tf.extractall.call_count == 2

            with (
                unittest.mock.patch.dict(
                    os.environ,
                    {"COBLANG_MSVC_LLVM_SDK_URL": "https://x.invalid/sdk.zip"},
                ),
                unittest.mock.patch(
                    "urllib.request.urlopen",
                    return_value=contextlib.closing(io.BytesIO(sdk_zip_bytes)),
                ),
            ):
                assert main(["--prefix", str(tmp / "cli-url-ok")]) == 0
            with (
                unittest.mock.patch.dict(
                    os.environ,
                    {"COBLANG_MSVC_LLVM_SDK_URL": "https://x.invalid/sdk.tar.gz"},
                ),
                unittest.mock.patch(
                    "urllib.request.urlopen",
                    return_value=contextlib.closing(io.BytesIO(sdk_tar_bytes)),
                ),
            ):
                assert main(["--prefix", str(tmp / "cli-url-bad")]) == 1
            with unittest.mock.patch.object(
                sys.modules[__name__],
                "build_and_stage_from_source",
                lambda s: populate_stage(raw_inst, bld_dir, s.prefix),
            ):
                assert main(["--prefix", str(tmp / "cli-src-ok")]) == 0

    print("provision_llvm_mlir_msvc.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for provisioning MSVC LLVM + MLIR 20 / 23 SDKs.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit code (`0` on success, `1` on failure).

    Raises:
        RuntimeError: If provisioning or SDK layout verification fails.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--llvm-version",
        choices=("20", "23"),
        default="20",
        help="Major LLVM/MLIR toolchain version to provision.",
    )
    parser.add_argument(
        "--arch",
        choices=("x64", "arm64"),
        default="x64",
        help="Target Windows MSVC architecture.",
    )
    parser.add_argument(
        "--prefix",
        default=None,
        help="Explicit SDK installation prefix (defaults to C:/llvm-mlir-<ver>-<arch>).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned actions and exports without cloning or building.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic offline unit tests and exit.",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    prefix = (
        pathlib.Path(args.prefix).resolve()
        if args.prefix
        else default_prefix_for(args.llvm_version, args.arch)
    )
    ver_url_var = f"COBLANG_MSVC_LLVM_{args.llvm_version}_{args.arch.upper()}_URL"
    ver_sha_var = f"COBLANG_MSVC_LLVM_{args.llvm_version}_{args.arch.upper()}_SHA256"
    sdk_url = os.environ.get(ver_url_var) or os.environ.get("COBLANG_MSVC_LLVM_SDK_URL")
    sdk_sha256 = os.environ.get(ver_sha_var) or os.environ.get(
        "COBLANG_MSVC_LLVM_SDK_SHA256"
    )

    spec = ProvisionSpec(
        llvm_version=args.llvm_version,
        arch=args.arch,
        prefix=prefix,
        sdk_url=sdk_url,
        sdk_sha256=sdk_sha256,
        dry_run=args.dry_run,
    )

    if is_valid_staged_sdk(spec.prefix):
        print(
            f"==> Cache hit: verified MSVC LLVM/MLIR {spec.llvm_version} SDK at {spec.prefix}"
        )
        write_github_actions_exports(spec)
        return 0

    if spec.dry_run:
        print(
            f"[dry-run] Would provision MSVC LLVM/MLIR {spec.llvm_version} ({spec.arch}) -> {spec.prefix}"
        )
        write_github_actions_exports(spec)
        return 0

    try:
        if spec.sdk_url:
            print(f"==> Downloading prebuilt MSVC LLVM/MLIR SDK from {spec.sdk_url}...")
            download_and_extract_sdk(spec.sdk_url, spec.sdk_sha256, spec.prefix)
            if not is_valid_staged_sdk(spec.prefix):
                raise RuntimeError(
                    f"downloaded SDK archive did not populate {spec.prefix} with expected layout"
                )
        else:
            build_and_stage_from_source(spec)
    except (RuntimeError, subprocess.CalledProcessError, OSError) as exc:
        print(f"provision_llvm_mlir_msvc.py: error: {exc}", file=sys.stderr)
        return 1

    write_github_actions_exports(spec)
    return 0


if __name__ == "__main__":
    sys.exit(main())
