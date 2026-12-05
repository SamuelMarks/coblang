# `coblang`

![doc coverage](https://img.shields.io/badge/doc%20coverage-100%25-brightgreen) ![test coverage](https://img.shields.io/badge/test%20coverage-100%25-brightgreen) ![license](https://img.shields.io/badge/license-Apache--2.0%20WITH%20LLVM--exception-blue)
[![CI & Release](https://github.com/SamuelMarks/coblang/actions/workflows/ci.yml/badge.svg)](https://github.com/SamuelMarks/coblang/actions/workflows/ci.yml)

`coblang` is a clean-room, memory-safe **MLIR 20 / MLIR 23 -> LLVM 20 / LLVM 23** COBOL compiler frontend and **pure-Rust `libcob` / `libgcobol` ABI-compatible runtime** (`libcoblang_rt`), driven monotonically by **2,527** conformance tests across **56 `.bundle` manifests** (`canary`, `nist85`, `gcobol`, `gnucobol`).

## Root Documentation & Academic Paper Artifacts

- **[`ARCHITECTURE.md`](ARCHITECTURE.md)** — End-to-end compiler & runtime architecture, 25-crate safety matrix (`21/25` `#![forbid(unsafe_code)]`), PE/COFF & MSVC codegen/CodeView/ThinLTO/PGO design, custom `cobol.*` MLIR 20/23 dialect, and lowering passes.
- **[`USAGE.md`](USAGE.md)** — Complete CLI reference (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`), macOS/Linux/Windows MSVC setup & SDK layout, dialect profiles, runtime environment variables, and `coblang-test` harness guide.
- **[`FORMAL_SEMANTICS.md`](FORMAL_SEMANTICS.md)** — Mathematical models for Data Division `REDEFINES`/`ODO` byte layout, `SignedInt256` 38/76-digit decimal rounding, and `PERFORM ... THRU` / `ALTER` CFG semantics.
- **[`EVALUATION_METHODOLOGY.md`](EVALUATION_METHODOLOGY.md)** — Reproducible experimental design, MLIR fast-path ablation benchmarks, TCB safety audit, and ACM Artifact Evaluation guide.
- **[`BENCHMARKS.md`](BENCHMARKS.md)** — Reproducible differential performance, Peak RSS, warm compile, and binary-size benchmarks (`coblang` `-O2`/`-O3` vs. `GnuCOBOL` `cobc` & GCC `gcobol`).

## Active Workspace Crates

| Crate | Path | Responsibility |
| :--- | :--- | :--- |
| `coblang-common` | `.` (`src/`) | Arena IDs, `SourceSpan`, validated domain bounds, unified `CoblangError`, `.bundle` manifest parser |
| `coblang-diag` | `crates/coblang-diag` | Case-folding `SymbolInterner`, expansion-aware `SourceMap`, warning engine, 17-dialect `.conf` loader (`COBOL-60`–`COBOL-2023` & vendor profiles) |
| `coblang-pp` | `crates/coblang-pp` | Fixed/Free/Auto scanner, `COPY ... REPLACING`, `REPLACE`, ISO CDF (`>>IF`, `>>DEFINE`), `-t`/`-T` listings |
| `coblang-syntax` | `crates/coblang-syntax` | Context-sensitive lexer (`LexerMode::Picture`), 4-division AST, resilient recursive-descent & Pratt parser |
| `coblang-hir` | `crates/coblang-hir` | Canonical symbol-resolved `HirModule`, `HirType` (28 usages), and `HirPlace` |
| `coblang-sema` | `crates/coblang-sema` | Nested scopes (`GLOBAL`/`COMMON`), `PicEditOp` compiler, byte-exact `REDEFINES`/`ODO` layout, typechecker |
| `coblang-decimal` | `crates/coblang-decimal` | Zero-alloc `SignedInt256` (76-digit intermediate), 8 ISO 2023 rounding modes, Zoned/Packed/Binary/Float codecs |
| `coblang-pic` | `crates/coblang-pic` | `PictureProgram` edit/de-edit VM, category `MOVE` matrix, `INITIALIZE`, `STRING`, `UNSTRING`, `INSPECT` |
| `coblang-intrinsics` | `crates/coblang-intrinsics` | Pure-Rust ISO 2023 / GnuCOBOL / `gcobol` math, financial, statistical, calendar, string, & Unicode intrinsics |
| `coblang-fileio` | `crates/coblang-fileio` | `DD_*` path resolution, `FileStatusCode` state machine, `SEQUENTIAL`, `LINAGE`, `LINE SEQUENTIAL`, & `RELATIVE` engines |
| `coblang-isam` | `crates/coblang-isam` | Pure-Rust 4096-byte CRC32 paged Order-$B$ B+Tree `INDEXED` engine with primary & duplicate alternate/split keys |
| `coblang-sort` | `crates/coblang-sort` | Multi-key algebraic/collating `SortComparator` and bounded-memory k-way external spill-merge `SortSession` |
| `coblang-report` | `crates/coblang-report` | Declarative `REPORT SECTION` (`RD`) page-zone layout, hierarchical control breaks, `SUM ... RESET ON`, `GROUP INDICATE` |
| `coblang-screen` | `crates/coblang-screen` | `SCREEN SECTION` field model, `AnsiVt100Backend` interactive TUI, and deterministic 24x80 `VirtualGridBackend` |
| `coblang-xml-json` | `crates/coblang-xml-json` | Streaming event-driven `XML PARSE`, `XML GENERATE`, `JSON PARSE`, and `JSON GENERATE` engines |
| `coblang-mlir-ffi` | `crates/coblang-mlir-ffi` | Audited dual-version LLVM 20/23 & MLIR 20/23 C-API bindings, toolchain discovery, and safe IR builders |
| `coblang-mlir` | `crates/coblang-mlir` | Custom `cobol.*` MLIR 20/23 dialect, verifier, `opt_fastpath` (`i64`/`i128`), `cfg_perform`, `M21` passes, `llvm` lowering |
| `coblang-codegen` | `crates/coblang-codegen` | Audited LLVM 20/23 `TargetMachine` bridge (`.ll`, `.s`, `.o`/`.obj`, ThinLTO bitcode), DWARF & CodeView/PDB `-g`, MSVC SDK discovery, and `cc`/`lld-link`/`link.exe` driver |
| `coblang-rt-core` | `crates/coblang-rt-core` | Pure-Rust runtime context, field descriptors, `DISPLAY`, extended `ACCEPT`, heap & `EC-*` exception/profiler state |
| `coblang-dynload` | `crates/coblang-dynload` | Audited POSIX `dlopen`/`dlsym` & Win32 `LoadLibraryExW` module resolver, headless PTY/`ConPTY`, and PGID/`JobObject` sandbox |
| `coblang-rt-abi` | `crates/coblang-rt-abi` | Audited clean-room C-ABI library (`libcoblang_rt` / `coblang_rt.dll`: internal, `libcob`, `CBL_*`/`C$*`, EXTFH, UCRT, and `libgcobol` shims) |
| `coblang-scaffold-driver` | `tools/scaffold-driver` | Multi-personality compiler & module runner CLIs (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`) |
| `coblang-test-importer` | `tools/test-importer` | Clean-room importers for NIST CCVS-85 (`newcob.val`), GnuCOBOL (`.at`), and GCC COBOL (`cobol.dg`) |
| `coblang-test-runner` | `tools/test-runner` | Parallel `coblang-test` runner, diagnostic matcher, capability detector, and `baseline.toml` ratchet |
| `coblang-bench-runner` | `tools/bench-runner` | Differential Rust benchmark runner (`coblang-bench` / `coblang-test benchmark`) comparing `coblang` to `cobc` & `gcobol` |

## Quick Start

### Unix (Linux & macOS)
```bash
# Run all 2,527 tests against the monotonic baseline ratchet
cargo run -p coblang-test-runner --bin coblang-test -- run --bundle-dir tests --baseline tests/expectations/baseline.toml --ratchet -j 8

# Regenerate the conformance scoreboard (currently 2,477 PASS / 28 XFAIL / 22 SKIP)
cargo run -p coblang-test-runner --bin coblang-test -- summary --bundle-dir tests --output tests/expectations/SCOREBOARD.md --json tests/expectations/SCOREBOARD.json -j 8

# Run release benchmarks comparing coblang (-O2/-O3) to GnuCOBOL (cobc) & GCC COBOL (gcobol)
./benchmarks/run_benchmarks.sh

# Run all 7 quality gates (fmt, clippy, rustdoc, 100% 5-way docs, clean-room, 100% branch cov, ratchet)
./scripts/check-quality.sh
```

### Windows 10/11 MSVC (`x86_64-pc-windows-msvc` & `aarch64-pc-windows-msvc` — Developer PowerShell for VS 2022)
```powershell
# Provision or select cached MSVC Release (/MD) LLVM 20 / 23 + MLIR 20 / 23 SDK
python scripts/ci/provision_llvm_mlir_msvc.py --llvm-version 20 --arch x64

# Compile & run a standalone PE/COFF executable (-O3, CodeView PDB symbols via -g)
cargo run -p coblang-scaffold-driver --bin coblang -- -x -free -O3 -g hello.cob -o hello.exe
.\hello.exe

# Run cross-platform benchmarks (hyperfine --shell=none) and full 7-gate quality & 100% coverage suite
python benchmarks/run_benchmarks.py --cobc-mode auto --gcobol-mode auto
python scripts/check_quality.py
```

### Release SDK Archives (GitHub Releases)
Tagged `v*` builds publish PGO-optimized SDK archives for Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`), and Windows MSVC (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`), including self-contained `.zip` SDK bundles (`bin\*.exe`, `bin\coblang_rt.dll`, `lib\coblang_rt.dll.lib`, `lib\coblang_rt.lib`, `include\libcob.h`, copybooks) and companion `-pdb.zip` CodeView symbol archives.

## Clean-Room Licensing

All compiler, runtime, and harness code in `src/`, `crates/`, and `tools/` is licensed under `Apache-2.0 WITH LLVM-exception`. See [`tests/LICENSE_MANIFEST.md`](tests/LICENSE_MANIFEST.md) for the SPDX licenses and strict clean-room isolation rules governing ported external test suites under `tests/ported/`.
