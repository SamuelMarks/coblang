# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Host & WebAssembly standalone SDK archive builders and post-package smoke verifiers."""

from __future__ import annotations

import os
import pathlib
import shutil
import stat
import subprocess
import tarfile
import tempfile
import zipfile

from sdk_packager.manifest_checksums import (
    SDK_BINARY_STEMS,
    ReleasePackageSpec,
    WasmStandalonePackageSpec,
    copy_common_sdk_metadata,
    embed_wasm_cross_sysroots,
    extract_tar_safely,
    find_optional_tool,
    is_windows_target,
    prioritize_windows_msvc_path,
    write_sha256_sidecar,
)


def stage_sdk_directory(spec: ReleasePackageSpec) -> pathlib.Path:
    """Populates `dist/coblang-<tag>-<target>/` with binaries, runtime libs, headers, copybooks, and docs.

    Args:
        spec: Release packaging specification.

    Returns:
        Path to the staged SDK directory.

    Raises:
        FileNotFoundError: If a required binary or runtime library is missing.
    """
    pkg_name = f"coblang-{spec.tag}-{spec.target_triple}"
    stage_dir = spec.dist_dir / pkg_name
    if stage_dir.exists():
        shutil.rmtree(stage_dir)

    bin_dir = stage_dir / "bin"
    lib_dir = stage_dir / "lib"
    inc_dir = stage_dir / "include"
    copy_dir = stage_dir / "share" / "coblang" / "copy"
    for directory in (bin_dir, lib_dir, inc_dir, copy_dir):
        directory.mkdir(parents=True, exist_ok=True)

    win_tgt = is_windows_target(spec.target_triple)
    exe_ext = ".exe" if win_tgt else ""

    for stem in SDK_BINARY_STEMS:
        src_bin = spec.release_dir / f"{stem}{exe_ext}"
        if not src_bin.is_file():
            raise FileNotFoundError(f"missing release binary: {src_bin}")
        dst_bin = bin_dir / src_bin.name
        shutil.copy2(src_bin, dst_bin)
        if not win_tgt:
            dst_bin.chmod(dst_bin.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    if win_tgt:
        rt_dll = spec.release_dir / "coblang_rt.dll"
        if not rt_dll.is_file():
            raise FileNotFoundError(f"missing Windows runtime DLL: {rt_dll}")
        shutil.copy2(rt_dll, bin_dir / "coblang_rt.dll")

        copied_libs = 0
        for lib_name in ("coblang_rt.dll.lib", "coblang_rt.lib"):
            cand_lib = spec.release_dir / lib_name
            if cand_lib.is_file():
                shutil.copy2(cand_lib, lib_dir / lib_name)
                copied_libs += 1
        if copied_libs == 0:
            raise FileNotFoundError(f"missing coblang_rt import/static .lib in {spec.release_dir}")
    else:
        unix_libs = sorted(spec.release_dir.glob("libcoblang_rt.*"))
        copied_unix = 0
        for rt_file in unix_libs:
            if rt_file.is_file() and rt_file.suffix in (".so", ".dylib", ".a"):
                shutil.copy2(rt_file, lib_dir / rt_file.name)
                copied_unix += 1
        if copied_unix == 0:
            raise FileNotFoundError(f"missing libcoblang_rt.{{so,dylib,a}} in {spec.release_dir}")

    opt_wasm_cli = spec.release_dir / f"coblang-wasm{exe_ext}"
    if opt_wasm_cli.is_file():
        dst_wcli = bin_dir / opt_wasm_cli.name
        shutil.copy2(opt_wasm_cli, dst_wcli)
        if not win_tgt:
            dst_wcli.chmod(dst_wcli.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    copy_common_sdk_metadata(stage_dir, spec.repo_root)
    embed_wasm_cross_sysroots(stage_dir, spec.wasm_sysroot_dir, spec.wasm_ld_bin, win_tgt)

    return stage_dir


def create_sdk_archive(stage_dir: pathlib.Path, archive_format: str) -> pathlib.Path:
    """Packages `stage_dir` into `<stage_dir>.zip` or `<stage_dir>.tar.gz` plus `.sha256`.

    Args:
        stage_dir: Populated `dist/coblang-<tag>-<target>` directory.
        archive_format: Either `"zip"` or `"tar.gz"`.

    Returns:
        Path to the created archive file.

    Raises:
        ValueError: If `archive_format` is not `"zip"` or `"tar.gz"`.
    """
    pkg_name = stage_dir.name
    dist_dir = stage_dir.parent
    if archive_format == "zip":
        archive_path = dist_dir / f"{pkg_name}.zip"
        with zipfile.ZipFile(archive_path, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
            for item in sorted(stage_dir.rglob("*")):
                if item.is_file():
                    arcname = item.relative_to(dist_dir).as_posix()
                    zf.write(item, arcname=arcname)
    elif archive_format == "tar.gz":
        archive_path = dist_dir / f"{pkg_name}.tar.gz"
        with tarfile.open(archive_path, mode="w:gz") as tf:
            tf.add(stage_dir, arcname=pkg_name)
    else:
        raise ValueError(f"unsupported archive format: {archive_format}")

    write_sha256_sidecar(archive_path)
    return archive_path


def create_windows_pdb_archive(spec: ReleasePackageSpec) -> pathlib.Path:
    """Bundles CodeView `.pdb` symbol files into `coblang-<tag>-<target>-pdb.zip` + `.sha256`.

    Args:
        spec: Windows MSVC `ReleasePackageSpec`.

    Returns:
        Path to the generated `-pdb.zip` archive.

    Raises:
        FileNotFoundError: If no `.pdb` symbol files are found in `spec.release_dir`.
    """
    pdb_pkg_name = f"coblang-{spec.tag}-{spec.target_triple}-pdb"
    pdb_zip_path = spec.dist_dir / f"{pdb_pkg_name}.zip"
    pdb_files = [
        p
        for p in sorted(spec.release_dir.glob("*.pdb"))
        if p.is_file() and p.name.startswith(("coblang", "cobc", "gcobol"))
    ]
    if not pdb_files:
        deps_pdbs = [
            p
            for p in sorted((spec.release_dir / "deps").glob("*.pdb"))
            if p.is_file() and p.name.startswith(("coblang", "cobc", "gcobol"))
        ]
        pdb_files = deps_pdbs
    if not pdb_files:
        raise FileNotFoundError(f"no CodeView .pdb symbol files found in {spec.release_dir}")

    with zipfile.ZipFile(pdb_zip_path, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for pdb in pdb_files:
            zf.write(pdb, arcname=f"{pdb_pkg_name}/{pdb.name}")

    write_sha256_sidecar(pdb_zip_path)
    return pdb_zip_path


def run_post_package_smoke_test(
    archive_path: pathlib.Path,
    target_triple: str,
) -> None:
    """Unpacks `archive_path` in an isolated temp directory and verifies compiler & runtime execution.

    Tests:
    1. `coblang --version`
    2. `coblang -x -free -O3 hello.cob -o hello(.exe)` + standalone execution (`HELLO_SMOKE_OK`)
    3. `coblang -m -free -O2 submod.cob` + `cobcrun-shim SUBMOD` dynamic module execution (`SUBMOD_SMOKE_OK`)
    4. `coblang -x -free -g hello.cob -o hello_dbg(.exe)` verifying `.pdb` on Windows or debug build on Unix

    Args:
        archive_path: Built `.zip` or `.tar.gz` SDK archive.
        target_triple: Rust target triple string.

    Raises:
        RuntimeError: If any smoke check fails.
    """
    win_tgt = is_windows_target(target_triple)
    exe_ext = ".exe" if win_tgt else ""

    with tempfile.TemporaryDirectory(prefix="coblang_sdk_smoke_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        unpack_dir = tmp_dir / "unpacked"
        unpack_dir.mkdir(parents=True, exist_ok=True)
        if archive_path.name.endswith(".zip"):
            with zipfile.ZipFile(archive_path, "r") as zf:
                zf.extractall(unpack_dir)
        else:
            with tarfile.open(archive_path, "r:gz") as tf:
                extract_tar_safely(tf, unpack_dir)

        roots = [p for p in unpack_dir.iterdir() if p.is_dir()]
        if len(roots) != 1:
            raise RuntimeError(f"expected 1 root folder in {archive_path}, got {roots}")
        sdk_root = roots[0]
        sdk_bin = sdk_root / "bin"
        sdk_lib = sdk_root / "lib"
        coblang_bin = sdk_bin / f"coblang{exe_ext}"
        cobcrun_bin = sdk_bin / f"cobcrun-shim{exe_ext}"

        work_dir = tmp_dir / "work"
        work_dir.mkdir(parents=True, exist_ok=True)

        env = dict(os.environ)
        prioritize_windows_msvc_path(env)
        env["PATH"] = f"{sdk_bin}{os.pathsep}{env.get('PATH', '')}"
        env["COBLANG_RT_LIB_DIR"] = str(sdk_lib)
        if win_tgt:
            # Copy coblang_rt.dll.lib next to coblang_rt.dll or keep COBLANG_RT_LIB_DIR=sdk_lib while sdk_bin is on PATH.
            env["COBLANG_RT_LIB_DIR"] = str(sdk_lib)
        else:
            env["LD_LIBRARY_PATH"] = f"{sdk_lib}{os.pathsep}{env.get('LD_LIBRARY_PATH', '')}".rstrip(os.pathsep)
            env["DYLD_LIBRARY_PATH"] = f"{sdk_lib}{os.pathsep}{env.get('DYLD_LIBRARY_PATH', '')}".rstrip(os.pathsep)

        ver_proc = subprocess.run(
            [str(coblang_bin), "--version"],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if ver_proc.returncode != 0 or "coblang" not in ver_proc.stdout.lower():
            raise RuntimeError(f"smoke test `--version` failed ({ver_proc.returncode}): {ver_proc.stderr}")

        hello_cob = work_dir / "hello.cob"
        hello_cob.write_text(
            "IDENTIFICATION DIVISION.\n"
            "PROGRAM-ID. HELLO.\n"
            "PROCEDURE DIVISION.\n"
            '    DISPLAY "HELLO_SMOKE_OK".\n'
            "    STOP RUN.\n",
            encoding="utf-8",
        )
        hello_exe = work_dir / f"hello{exe_ext}"
        c1 = subprocess.run(
            [
                str(coblang_bin),
                "-x",
                "-free",
                "-O3",
                str(hello_cob),
                "-o",
                str(hello_exe),
            ],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if c1.returncode != 0:
            raise RuntimeError(f"smoke test `-x -O3` compile failed: {c1.stdout} {c1.stderr}")

        r1 = subprocess.run(
            [str(hello_exe)],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r1.returncode != 0 or r1.stdout.strip() != "HELLO_SMOKE_OK":
            raise RuntimeError(
                f"smoke test `hello` run failed ({r1.returncode}): stdout={r1.stdout!r} stderr={r1.stderr!r}"
            )

        submod_cob = work_dir / "SUBMOD.cob"
        submod_cob.write_text(
            "IDENTIFICATION DIVISION.\n"
            "PROGRAM-ID. SUBMOD.\n"
            "PROCEDURE DIVISION.\n"
            '    DISPLAY "SUBMOD_SMOKE_OK".\n'
            "    GOBACK.\n",
            encoding="utf-8",
        )
        c2 = subprocess.run(
            [str(coblang_bin), "-m", "-free", "-O2", str(submod_cob)],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if c2.returncode != 0:
            raise RuntimeError(f"smoke test `-m -O2` compile failed: {c2.stdout} {c2.stderr}")

        mod_env = dict(env)
        mod_env["COB_LIBRARY_PATH"] = str(work_dir)
        r2 = subprocess.run(
            [str(cobcrun_bin), "SUBMOD"],
            cwd=work_dir,
            env=mod_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r2.returncode != 0 or r2.stdout.strip() != "SUBMOD_SMOKE_OK":
            raise RuntimeError(
                f"smoke test `cobcrun-shim SUBMOD` failed ({r2.returncode}): stdout={r2.stdout!r} stderr={r2.stderr!r}"
            )

        hello_dbg = work_dir / f"hello_dbg{exe_ext}"
        c3 = subprocess.run(
            [
                str(coblang_bin),
                "-x",
                "-free",
                "-g",
                str(hello_cob),
                "-o",
                str(hello_dbg),
            ],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if c3.returncode != 0 or not hello_dbg.is_file():
            raise RuntimeError(f"smoke test `-x -g` compile failed: {c3.stdout} {c3.stderr}")
        if win_tgt and not (work_dir / "hello_dbg.pdb").is_file():
            raise RuntimeError("smoke test `-x -g` on Windows did not emit `hello_dbg.pdb`")

        bundled_wasip1 = sdk_lib / "coblang" / "wasm32-wasip1" / "libcoblang_rt.a"
        if bundled_wasip1.is_file():
            run_embedded_wasm_cross_smoke_test(coblang_bin, hello_cob, work_dir, env)

    print(f"==> Post-package release smoke test PASSED for {archive_path.name}!")


def run_embedded_wasm_cross_smoke_test(
    coblang_bin: pathlib.Path,
    hello_cob: pathlib.Path,
    work_dir: pathlib.Path,
    env: dict[str, str],
) -> None:
    """Verifies cross-compiling `hello.cob` to `wasm32-wasip1` (`-O3 -flto=thin`) from an unpacked host SDK.

    Args:
        coblang_bin: Unpacked `bin/coblang[.exe]` executable.
        hello_cob: Scratch `hello.cob` source file.
        work_dir: Isolated temporary working directory.
        env: Isolated subprocess environment.

    Raises:
        RuntimeError: If cross-compilation, `\0asm` validation, or `wasmtime` execution fails.
    """
    hello_wasm = work_dir / "hello.wasm"
    cw = subprocess.run(
        [
            str(coblang_bin),
            "-x",
            "-free",
            "--target=wasm32-wasip1",
            "-O3",
            "-flto=thin",
            "-fno-wasm-opt",
            str(hello_cob),
            "-o",
            str(hello_wasm),
        ],
        cwd=work_dir,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if cw.returncode != 0 or not hello_wasm.is_file():
        raise RuntimeError(f"embedded WASM cross-compile failed ({cw.returncode}): {cw.stdout} {cw.stderr}")
    if hello_wasm.read_bytes()[:8] != b"\x00asm\x01\x00\x00\x00":
        raise RuntimeError(f"invalid WASM magic header in {hello_wasm}")

    wasmtime_bin = find_optional_tool("wasmtime", env)
    if wasmtime_bin is not None:
        rw = subprocess.run(
            [
                str(wasmtime_bin),
                "run",
                "-W",
                "tail-call=y",
                "-W",
                "simd=y",
                "-W",
                "relaxed-simd=y",
                str(hello_wasm),
            ],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if rw.returncode != 0 or rw.stdout.strip() != "HELLO_SMOKE_OK":
            raise RuntimeError(
                f"embedded WASM `wasmtime` execution failed ({rw.returncode}): {rw.stdout!r} {rw.stderr!r}"
            )


def maybe_optimize_wasm_file(wasm_path: pathlib.Path, opt_flag: str, env: dict[str, str]) -> None:
    """Runs `wasm-opt <opt_flag> --converge` in-place on `wasm_path` when `wasm-opt` is available.

    Args:
        wasm_path: Core `.wasm` binary path to optimize in place.
        opt_flag: Optimization level flag (`"-O3"` or `"-Oz"`).
        env: Process environment dictionary.
    """
    wasm_opt = find_optional_tool("wasm-opt", env)
    if wasm_opt is None:
        return
    subprocess.run(
        [
            str(wasm_opt),
            opt_flag,
            "--converge",
            "--enable-simd",
            "--enable-relaxed-simd",
            "--enable-bulk-memory",
            "--enable-sign-ext",
            "--enable-mutable-globals",
            "--enable-nontrapping-float-to-int",
            "--enable-multivalue",
            "--enable-tail-call",
            "--enable-reference-types",
            "--strip-debug",
            str(wasm_path),
            "-o",
            str(wasm_path),
        ],
        env=env,
        check=True,
    )


DEFAULT_SDK_WIT_TEXT: str = (
    "package coblang:sdk@0.1.0;\n\nworld coblang-runtime {\n  export check-source: func(source: string) -> s32;\n}\n"
)

NODE_BROWSER_SDK_VERIFY_MJS: str = (
    'import fs from "node:fs";\n'
    'import path from "node:path";\n'
    'import { fileURLToPath } from "node:url";\n'
    'import { MemoryVfs, instantiateCoblangModule } from "../coblang.mjs";\n\n'
    "const here = path.dirname(fileURLToPath(import.meta.url));\n"
    'const wasmBytes = fs.readFileSync(path.join(here, "../wasm/coblang_rt.wasm"));\n'
    "const vfs = new MemoryVfs();\n"
    'vfs.mountFile("/input.txt", new TextEncoder().encode("COBLANG_WASM_SDK_OK"));\n'
    "const inst = await instantiateCoblangModule(wasmBytes, { vfs });\n"
    'const readBack = new TextDecoder().decode(inst.readFile("/input.txt"));\n'
    'if (readBack !== "COBLANG_WASM_SDK_OK" || inst.getScreenSnapshot().length === 0) {\n'
    '  throw new Error("MemoryVfs / screen snapshot verification failed");\n'
    "}\n"
    'console.log("NODE_WASM_SDK_OK");\n'
)


def package_standalone_wasm_sdks(spec: WasmStandalonePackageSpec, env: dict[str, str]) -> list[pathlib.Path]:
    """Packages the 3 standalone WebAssembly release SDK archives (`wasip1`, `wasip2`, `unknown-unknown`).

    Args:
        spec: Validated `WasmStandalonePackageSpec`.
        env: Process environment dictionary.

    Returns:
        Ordered list of the 3 created `.tar.gz` archive paths.

    Raises:
        FileNotFoundError: If required `.wasm` or `libcoblang_rt.a` artifacts are missing.
        RuntimeError: If `wasm-tools` componentization or `--smoke-test` verification fails.
    """
    spec.dist_dir.mkdir(parents=True, exist_ok=True)
    archives: list[pathlib.Path] = []

    # 1. wasm32-wasip1 standalone WASI Preview 1 SDK
    p1_stage = spec.dist_dir / f"coblang-{spec.tag}-wasm32-wasip1"
    if p1_stage.exists():
        shutil.rmtree(p1_stage)
    (p1_stage / "bin").mkdir(parents=True)
    (p1_stage / "lib").mkdir(parents=True)
    wasip1_cli = spec.cargo_target_dir / "wasm32-wasip1" / "release" / "coblang-wasm.wasm"
    if not wasip1_cli.is_file():
        raise FileNotFoundError(f"missing wasm32-wasip1 binary: {wasip1_cli}")
    shutil.copy2(wasip1_cli, p1_stage / "bin" / "coblang-wasm.wasm")
    maybe_optimize_wasm_file(p1_stage / "bin" / "coblang-wasm.wasm", "-O3", env)
    p1_sys = spec.wasm_sysroot_dir / "lib" / "coblang" / "wasm32-wasip1"
    for fname in ("libcoblang_rt.a", "libcoblang_rt_lto.a", "coblang_rt.wasm"):
        src = p1_sys / fname
        if src.is_file():
            shutil.copy2(src, p1_stage / "lib" / fname)
    if not (p1_stage / "lib" / "libcoblang_rt.a").is_file():
        raise FileNotFoundError(f"missing libcoblang_rt.a in {p1_sys}")
    copy_common_sdk_metadata(p1_stage, spec.repo_root)
    p1_tgz = create_sdk_archive(p1_stage, "tar.gz")
    archives.append(p1_tgz)

    # 2. wasm32-wasip2 WASI Preview 2 Component Model SDK
    p2_stage = spec.dist_dir / f"coblang-{spec.tag}-wasm32-wasip2"
    if p2_stage.exists():
        shutil.rmtree(p2_stage)
    for sub in ("bin", "lib", "wit", "adapters"):
        (p2_stage / sub).mkdir(parents=True)
    p2_sys = spec.wasm_sysroot_dir / "lib" / "coblang" / "wasm32-wasip2"
    for fname in ("libcoblang_rt.a", "libcoblang_rt_lto.a"):
        src = p2_sys / fname
        if src.is_file():
            shutil.copy2(src, p2_stage / "lib" / fname)
    if not (p2_stage / "lib" / "libcoblang_rt.a").is_file():
        raise FileNotFoundError(f"missing libcoblang_rt.a in {p2_sys}")
    adapters_src = p2_sys / "adapters"
    if adapters_src.is_dir():
        for ad in sorted(adapters_src.glob("*.wasm")):
            shutil.copy2(ad, p2_stage / "adapters" / ad.name)
    (p2_stage / "wit" / "coblang.wit").write_text(DEFAULT_SDK_WIT_TEXT, encoding="utf-8")
    comp_dst = p2_stage / "bin" / "coblang-wasm.component.wasm"
    wasm_tools = find_optional_tool("wasm-tools", env)
    cmd_adapter = p2_stage / "adapters" / "wasi_snapshot_preview1.command.wasm"
    if wasm_tools is not None and cmd_adapter.is_file():
        subprocess.run(
            [
                str(wasm_tools),
                "component",
                "new",
                str(p1_stage / "bin" / "coblang-wasm.wasm"),
                "--adapt",
                f"wasi_snapshot_preview1={cmd_adapter}",
                "-o",
                str(comp_dst),
            ],
            env=env,
            check=True,
        )
    else:
        shutil.copy2(p1_stage / "bin" / "coblang-wasm.wasm", comp_dst)
    copy_common_sdk_metadata(p2_stage, spec.repo_root)
    p2_tgz = create_sdk_archive(p2_stage, "tar.gz")
    archives.append(p2_tgz)

    # 3. wasm32-unknown-unknown Browser / Edge ESM + TypeScript SDK
    u_stage = spec.dist_dir / f"coblang-{spec.tag}-wasm32-unknown-unknown"
    if u_stage.exists():
        shutil.rmtree(u_stage)
    for sub in ("wasm", "lib", "examples"):
        (u_stage / sub).mkdir(parents=True)
    u_sys = spec.wasm_sysroot_dir / "lib" / "coblang" / "wasm32-unknown-unknown"
    for fname in ("libcoblang_rt.a", "libcoblang_rt_lto.a"):
        src = u_sys / fname
        if src.is_file():
            shutil.copy2(src, u_stage / "lib" / fname)
    rt_wasm_src = u_sys / "coblang_rt.wasm"
    if not rt_wasm_src.is_file():
        rt_wasm_src = spec.cargo_target_dir / "wasm32-unknown-unknown" / "release" / "coblang_rt.wasm"
    if not rt_wasm_src.is_file():
        raise FileNotFoundError(f"missing freestanding coblang_rt.wasm: {rt_wasm_src}")
    shutil.copy2(rt_wasm_src, u_stage / "wasm" / "coblang_rt.wasm")
    u_lib_wasm = spec.cargo_target_dir / "wasm32-unknown-unknown" / "release" / "coblang_wasm.wasm"
    shutil.copy2(
        u_lib_wasm if u_lib_wasm.is_file() else rt_wasm_src,
        u_stage / "wasm" / "coblang_wasm.wasm",
    )
    for wf in sorted((u_stage / "wasm").glob("*.wasm")):
        maybe_optimize_wasm_file(wf, "-Oz", env)
    stage_browser_js_ts_glue(u_stage, spec, env)
    (u_stage / "examples" / "verify_node.mjs").write_text(NODE_BROWSER_SDK_VERIFY_MJS, encoding="utf-8")
    copy_common_sdk_metadata(u_stage, spec.repo_root)
    u_tgz = create_sdk_archive(u_stage, "tar.gz")
    archives.append(u_tgz)

    if spec.run_smoke_test:
        smoke_test_standalone_wasm_archives(p1_stage, p2_stage, u_stage, env)

    return archives


def stage_browser_js_ts_glue(u_stage: pathlib.Path, spec: WasmStandalonePackageSpec, env: dict[str, str]) -> None:
    """Emits `coblang.mjs` and `coblang.d.ts` into `u_stage` via `coblang-wasm` or bundled templates.

    Args:
        u_stage: Staged `coblang-<tag>-wasm32-unknown-unknown` directory.
        spec: Standalone WASM packaging specification.
        env: Process environment dictionary.
    """
    sample_cob = spec.repo_root / "benchmarks" / "suite" / "bench_01_comp5_scalar_loop.cob"
    if spec.host_coblang_wasm_bin is not None and spec.host_coblang_wasm_bin.is_file() and sample_cob.is_file():
        proc = subprocess.run(
            [
                str(spec.host_coblang_wasm_bin),
                "emit-js-glue",
                str(sample_cob),
                "--out-dir",
                str(u_stage),
                "--stem",
                "coblang",
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode == 0 and (u_stage / "coblang.mjs").is_file():
            return

    preamble = (spec.repo_root / "crates" / "coblang-wasm" / "src" / "js_runtime_preamble.mjs.txt").read_text(
        encoding="utf-8"
    )
    body = (spec.repo_root / "crates" / "coblang-wasm" / "src" / "js_instantiate_body.mjs.txt").read_text(
        encoding="utf-8"
    )
    mjs = f"{preamble}\n{body}\n  }};\n  for (const [p, b] of vfs.entries()) api.mountFile(p, b);\n  return api;\n}}\n"
    dts = (
        "export declare class MemoryVfs {\n"
        "  mountFile(path: string, data: Uint8Array | string): void;\n"
        "  readFile(path: string): Uint8Array | null;\n"
        "  unlinkFile(path: string): boolean;\n"
        "  reset(): void;\n"
        "}\n"
        "export interface CoblangWasmInstance {\n"
        "  mountFile(path: string, data: Uint8Array | string): void;\n"
        "  readFile(path: string): Uint8Array | null;\n"
        "  getScreenSnapshot(): string;\n"
        "  takeStdout(): string;\n"
        "  takeStderr(): string;\n"
        "  runMain(): number;\n"
        "}\n"
        "export declare function instantiateCoblangModule(\n"
        "  wasmSource: BufferSource | WebAssembly.Module | Response | PromiseLike<Response>,\n"
        "  options?: { vfs?: MemoryVfs; args?: readonly string[]; env?: Readonly<Record<string, string>> }\n"
        "): Promise<CoblangWasmInstance>;\n"
    )
    (u_stage / "coblang.mjs").write_text(mjs, encoding="utf-8")
    (u_stage / "coblang.d.ts").write_text(dts, encoding="utf-8")


def smoke_test_standalone_wasm_archives(
    p1_stage: pathlib.Path,
    p2_stage: pathlib.Path,
    u_stage: pathlib.Path,
    env: dict[str, str],
) -> None:
    """Runs `wasmtime`, `wasm-tools validate`, and `node` smoke checks on standalone WASM SDKs.

    Args:
        p1_stage: Staged `wasm32-wasip1` directory.
        p2_stage: Staged `wasm32-wasip2` directory.
        u_stage: Staged `wasm32-unknown-unknown` directory.
        env: Process environment dictionary.

    Raises:
        RuntimeError: If any active runtime smoke test fails.
    """
    wasmtime_bin = find_optional_tool("wasmtime", env)
    wasm_tools = find_optional_tool("wasm-tools", env)
    node_bin = find_optional_tool("node", env)

    if wasmtime_bin is not None:
        r_p1 = subprocess.run(
            [
                str(wasmtime_bin),
                "run",
                "--dir=.",
                str(p1_stage / "bin" / "coblang-wasm.wasm"),
                "--help",
            ],
            cwd=p1_stage,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r_p1.returncode != 0:
            raise RuntimeError(f"wasip1 standalone smoke failed: {r_p1.stderr}")

    comp_wasm = p2_stage / "bin" / "coblang-wasm.component.wasm"
    if wasm_tools is not None:
        v_p2 = subprocess.run(
            [str(wasm_tools), "validate", str(comp_wasm)],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if v_p2.returncode != 0:
            raise RuntimeError(f"wasip2 `wasm-tools validate` failed: {v_p2.stderr}")

    if node_bin is not None:
        r_node = subprocess.run(
            [str(node_bin), str(u_stage / "examples" / "verify_node.mjs")],
            cwd=u_stage,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r_node.returncode != 0 or "NODE_WASM_SDK_OK" not in r_node.stdout:
            raise RuntimeError(
                f"unknown-unknown Node.js smoke failed ({r_node.returncode}): {r_node.stdout} {r_node.stderr}"
            )
