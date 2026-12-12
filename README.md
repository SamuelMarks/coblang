# `coblang`

![doc coverage](https://img.shields.io/badge/doc%20coverage-100%25-brightgreen) ![test coverage](https://img.shields.io/badge/test%20coverage-100%25-brightgreen) ![license](https://img.shields.io/badge/license-Apache--2.0%20WITH%20LLVM--exception-blue)
[![CI & Release](https://github.com/SamuelMarks/coblang/actions/workflows/ci.yml/badge.svg)](https://github.com/SamuelMarks/coblang/actions/workflows/ci.yml)

`coblang` is a clean-room, memory-safe **MLIR 20 / MLIR 23 -> LLVM 20 / LLVM 23** native & WebAssembly COBOL compiler and **pure-Rust `libcob` / `libgcobol` ABI-compatible runtime** (`libcoblang_rt` / `coblang_rt.dll` / `coblang_rt.wasm`), engineered to compile six decades of COBOL directly to optimized native machine code and **WebAssembly (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`)** without an intermediate C transpilation step.

- **Every Formal COBOL Standard (`1960`–`2023`)**: First-class compilation and dialect enforcement across **COBOL-60**, **COBOL-61**, **COBOL-61 Extended**, **COBOL-65**, **COBOL-68**, **COBOL-74**, **COBOL-85**, **COBOL-2002**, **COBOL-2014**, and **COBOL-2023**, alongside major enterprise vendor dialects (`IBM`, `Micro Focus`, `GnuCOBOL`, `ACUCOBOL-GT`, `BS2000`, `X/Open`).
- **Faster Than Other Open-Source COBOL Compilers (Native & WebAssembly)**: Outperforms both **`GnuCOBOL` (`cobc`)** (by **~4x–7.7x** geometric mean across Linux, macOS, and Windows) and **`GCC COBOL` (`gcobol`)** (by **~16.7x–20x** geometric mean on Linux `x86_64` and `aarch64`), while emitting `simd128` + `tail-call` + cross-language `ThinLTO` + Binaryen `wasm-opt` WebAssembly binaries benchmarked under both Wasmtime JIT and Cranelift `.cwasm` AOT — see **[`BENCHMARKS.md`](BENCHMARKS.md)** for full methodology, per-workload data, and trade-off analysis.
- **Memory-Safe & Monotonically Verified**: `22/26` workspace crates enforce `#![forbid(unsafe_code)]`, backed by **100% documentation coverage**, **100% function, line, and branch test coverage**, and dual monotonic **2,527-test** native (`baseline.toml`) and WebAssembly (`baseline-wasm32-wasip1.toml`) conformance ratchets across **56 `.bundle` manifests** (`nist85`, `gnucobol`, `gcobol`, `canary`).

---

## Complete COBOL Standard Support (`COBOL-60` through `COBOL-2023`)

`coblang` implements the entire historical and modern COBOL specification lineage via strongly-typed [`Dialect`](src/domain.rs) profiles and clean-room `.conf` policies ([`crates/coblang-diag`](crates/coblang-diag)):

| Standard | Specification Body | CLI Flag(s) | Key Era Capabilities Supported |
| :--- | :--- | :--- | :--- |
| **COBOL-60** | CODASYL (April 1960) | `-std=cobol60`, `-std=cobol-60` | Original 4-division architecture, Fixed Reference Format, `PERFORM ... THRU`, `ALTER`, `NOTE`, `EXAMINE`, fixed-point `PICTURE` arithmetic |
| **COBOL-61** | CODASYL (1961 Revision) | `-std=cobol61`, `-std=cobol-61` | Revised `DATA DIVISION` level hierarchy (`01`–`49`, `77`, `88`), `REDEFINES`, `ACCEPT` / `DISPLAY`, sequential mass-storage I/O |
| **COBOL-61 Extended** | CODASYL (1962) | `-std=cobol61ext`, `-std=cobol-61-extended` | Built-in `SORT` (`SD`, `USING`/`GIVING`, `INPUT`/`OUTPUT PROCEDURE` `RELEASE`/`RETURN`) and declarative `REPORT WRITER` (`REPORT SECTION`, `RD`, control breaks) |
| **COBOL-65** | CODASYL (1965) | `-std=cobol65`, `-std=cobol-65` | `OCCURS ... INDEXED BY` table handling, `SET`, linear and binary `SEARCH` / `SEARCH ALL`, direct/relative mass-storage file handling |
| **COBOL-68** | ANS X3.23-1968 | `-std=cobol68`, `-std=cobol-68` | First ANSI USA Standard COBOL, standardized `COPY` library inclusion, inter-program `CALL`, standardized `FILE-CONTROL` |
| **COBOL-74** | ANS X3.23-1974 / ISO 1989:1978 | `-std=cobol74`, `-std=cobol-74` | `INSPECT` (`TALLYING`/`REPLACING`), `STRING`, `UNSTRING`, `MERGE`, `INDEXED` (`ISAM`) dynamic/random access, `LINAGE` pagination, `DECLARATIVES` |
| **COBOL-85** | ANS X3.23-1985 / ISO 1989:1985 | `-std=cobol85`, `-std=cobol-85` | Structured scope terminators (`END-IF`, `END-PERFORM`, `END-READ`, ...), `EVALUATE`, inline `PERFORM`, `INITIALIZE`, reference modification `(off:len)`, nested programs (`GLOBAL`/`COMMON`), 1989 Intrinsic Functions Amendment (validated against NIST CCVS-85) |
| **COBOL-2002** | ISO/IEC 1989:2002 | `-std=cobol2002`, `-std=cobol-2002` | Free Reference Format, Object-Oriented COBOL (`CLASS-ID`, `FACTORY`, `OBJECT`, `METHOD-ID`, `INVOKE`), `USAGE NATIONAL` (`UTF-16`), `ALLOCATE`/`FREE` (`BASED`), `EC-*` structured exception hierarchy (`>>TURN`), ISO CDF (`>>IF`, `>>DEFINE`), user-defined functions (`FUNCTION-ID`), `SCREEN SECTION` |
| **COBOL-2014** | ISO/IEC 1989:2014 | `-std=cobol2014`, `-std=cobol-2014` | IEEE 754 decimal floating-point (`FLOAT-DECIMAL-16`, `FLOAT-DECIMAL-34`, 76-digit `SignedInt256` intermediates), `VALIDATE` facility, `TYPEDEF` strong types, expanded financial & mathematical intrinsics |
| **COBOL-2023** | ISO/IEC 1989:2023 | `-std=cobol2023`, `-std=cobol-2023`, `-dialect iso` | Native `UTF-8` (`PIC U` / `BYTE-LENGTH`), streaming `XML PARSE` / `XML GENERATE` & `JSON PARSE` / `JSON GENERATE`, all 8 ISO rounding modes (`NEAREST-EVEN`, `PROHIBITED`, ...), `CONTINUE AFTER`, transaction `COMMIT` / `ROLLBACK` |

In addition to the 10 formal standards above, `coblang` ships drop-in enterprise vendor dialect profiles (`-std=ibm`, `-std=mf`, `-std=gnu`, `-std=acu`, `-std=bs2000`, `-std=xopen`) and custom configuration loading (`-conf=<path>`, `-cb_conf=<key>=<val>`).

---

## Performance: Beating Other Open-Source COBOL Compilers

`coblang` lowers COBOL through a domain-specific **`cobol.*` MLIR 20/23 dialect** directly into **LLVM 20/23** (`TargetMachine` + ThinLTO + 3-stage PGO), outperforming both **`GnuCOBOL` (`cobc`, C transpiler + `libcob`/`libgmp`)** and **`GCC COBOL` (`gcobol`, GCC GENERIC/GIMPLE + `libgcobol`)** across our 12-workload differential suite.

> Full per-workload tables, Peak RSS & binary-size measurements, architectural trade-offs (including where `cobc`'s mature C `Berkeley DB`/`LMDB` backend retains an edge on heavy `ISAM` random I/O), and one-command reproduction scripts are documented in **[`BENCHMARKS.md`](BENCHMARKS.md)**.

### 6-Platform Differential Summary (`hyperfine --shell=none`, Exact `stdout` Parity)

Ratios `< 1.00x` mean `coblang` executes in a fraction of the reference compiler's wall-clock time (`0.20x` = **5.0x faster**; `0.13x` = **7.7x faster**; `0.05x` = **20.0x faster**):

| Platform | Target Triple | `coblang` vs `GnuCOBOL` (`cobc -O2`) | `coblang` vs `GCC COBOL` (`gcobol -O2`) | Total 12-Workload Suite Time (`coblang` vs `cobc` / `gcobol`) |
| :--- | :--- | ---: | ---: | ---: |
| **Linux (`x86_64`)** | `x86_64-unknown-linux-gnu` | **0.13x geomean** (~**7.7x faster**) | **0.05x geomean** (~**20.0x faster**) | **228 ms** vs `2,596 ms` / `10,469 ms` |
| **Linux (`aarch64`)** | `aarch64-unknown-linux-gnu` | **0.13x geomean** (~**7.7x faster**) | **0.05x geomean** (~**20.0x faster**) | **260 ms** vs `3,281 ms` / `14,043 ms` |
| **macOS (`aarch64`)** | `aarch64-apple-darwin` | **0.20x–0.25x geomean** (~**4.0x–5.0x faster**) | *N/A (upstream Linux ELF only)* | **311–342 ms** vs `2,241–2,722 ms` |
| **Windows (`x86_64`)** | `x86_64-pc-windows-msvc` | **0.20x geomean** (~**5.0x faster**) | *N/A (upstream Linux ELF only)* | **417 ms** vs `3,841 ms` |
| **Windows (`ARM64`)** | `aarch64-pc-windows-msvc` | **0.19x geomean** (~**5.3x faster**) | *N/A (upstream Linux ELF only)* | **439 ms** vs `4,480 ms` |
| **WebAssembly (WASI / Wasmtime)** | `wasm32-wasip1` | **0.57x AOT / 0.66x JIT geomean** (~**1.5x–1.8x faster** than native `cobc`) | *N/A (sandboxed WASI)* | **688 ms** (`.cwasm` AOT) / **829 ms** (JIT) vs `2,080 ms` (`457 KiB` avg `-Oz` `.wasm.gz`) |

### Why `coblang` Runs Faster

1. **Inline `FastDecimal` (`i64` / `i128` / `i256`) & Split-64 `10^k` SSA Lowering**: `<= 37`-digit `COMP-5`, `COMP-3` (`PACKED-DECIMAL`), signed zoned overpunch (`USAGE DISPLAY`), and separate-sign (`'+'`/`'-'`) arithmetic lowers directly to branchless MLIR/LLVM integer operations (with chained 64-bit magic-multiply `10^k` division and `simd128` BCD/Zoned codecs on WebAssembly) instead of heap/multiprecision `libgmp` (`mpz_t`) or per-operation runtime FFI calls.
2. **Internalized `WORKING-STORAGE`, `.bss` Zero-Tail Splitting, & `PERFORM ... THRU` Promotion**: Non-`EXTERNAL` `WORKING-STORAGE` items receive `LLVMInternalLinkage`, large uniform buffers split into `.bss` `UniformFillBss` (`memory.fill`), and non-overlapping `PERFORM ... THRU` ranges promote to internal functions (`+tail-call` `return_call` on WASM), allowing LLVM `GlobalOpt`, `Inliner`, and `IndVarSimplify` to keep loop counters and accumulators in registers.
3. **Zero-Allocation `PICTURE` Editing, `STRING`/`UNSTRING`, 128-Bit `SORT` Prefixes, & Cross-Language ThinLTO**: Precompiled `FastNumericEditTemplate` masks, SIMD-vectorized `INSPECT` scans, stack-descriptor `STRING`/`UNSTRING` staging, 128-bit order-preserving `CompositeKeyFastPrefix` extraction in `coblang-sort`, and bitcode-inlined `libcoblang_rt_lto.a` + Binaryen `wasm-opt` eliminate per-record allocations and dead-strip unused runtime subsystems.

See **[`BENCHMARKS.md`](BENCHMARKS.md)** for complete details and reproduction instructions.

---

## Quick Start

### Unix (Linux & macOS)
```bash
# Compile a COBOL-85 or COBOL-2023 program directly to a native executable
cargo run -p coblang-scaffold-driver --bin coblang -- -x -std=cobol2023 -free -O3 hello.cob -o hello
./hello

# Compile legacy COBOL-60 / COBOL-74 fixed-format source
cargo run -p coblang-scaffold-driver --bin coblang -- -x -std=cobol60 -fixed -O2 legacy1960.cob -o legacy1960

# Run all 2,527 conformance tests against the monotonic baseline ratchet
cargo run -p coblang-test-runner --bin coblang-test -- run --bundle-dir tests --baseline tests/expectations/baseline.toml --ratchet -j 8

# Regenerate the conformance scoreboard (2,477 PASS / 28 XFAIL / 22 SKIP)
cargo run -p coblang-test-runner --bin coblang-test -- summary --bundle-dir tests --output tests/expectations/SCOREBOARD.md --json tests/expectations/SCOREBOARD.json -j 8

# Run differential benchmarks comparing coblang (-O2/-O3) against GnuCOBOL (cobc) & GCC COBOL (gcobol)
./benchmarks/run_benchmarks.sh

# Run all 7 quality gates (fmt, clippy, rustdoc, 100% 5-way docs, clean-room, 100% branch cov, ratchet)
./scripts/check-quality.sh
```

### Windows 10/11 MSVC (`x86_64-pc-windows-msvc` & `aarch64-pc-windows-msvc`)
```powershell
# Provision or select cached MSVC Release (/MD) LLVM 20 / 23 + MLIR 20 / 23 SDK
python scripts/ci/provision_llvm_mlir_msvc.py --llvm-version 20 --arch x64

# Compile & run a standalone PE/COFF executable (-O3, CodeView PDB symbols via -g)
cargo run -p coblang-scaffold-driver --bin coblang -- -x -std=cobol2023 -free -O3 -g hello.cob -o hello.exe
.\hello.exe

# Run cross-platform benchmarks (hyperfine --shell=none) and full 7-gate quality & 100% coverage suite
python benchmarks/run_benchmarks.py --cobc-mode auto --gcobol-mode auto
python scripts/check_quality.py
```

### WebAssembly (`wasm32-wasip1`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`)
```bash
# Provision SHA-256-verified WASI SDK, Wasmtime, Binaryen wasm-opt, wasm-tools, and build WASM sysroots
python3 scripts/ci/provision_wasm_toolchain.py
python3 scripts/build_wasm_sysroot.py --locked

# 1. WASI Preview 1 CLI / Server Module (-O3 + simd128 + tail-call + cross-language ThinLTO + wasm-opt)
cargo run -p coblang-scaffold-driver --bin coblang -- \
  -x --target=wasm32-wasip1 -std=cobol2023 -free -O3 -msimd128 -mtail-call -flto=thin -fwasm-opt \
  hello.cob -o hello.wasm
wasmtime run -W tail-call=y -W simd=y hello.wasm

# 2. WASI Preview 2 Component Model (.wasm Component + auto-synthesized LINKAGE SECTION .wit interface)
cargo run -p coblang-scaffold-driver --bin coblang -- \
  -x --target=wasm32-wasip2 --wasm-component --emit-wit=hello.wit -O3 hello.cob -o hello.component.wasm

# 3. Freestanding Browser / Edge / Node.js Bundle (-Oz size-superoptimized .wasm + ESM .mjs + .d.ts + MemoryVfs)
cargo run -p coblang-scaffold-driver --bin coblang -- \
  -m --target=wasm32-unknown-unknown -Oz -flto -fwasm-opt --emit-js-glue=dist/ ledger.cob -o dist/ledger.wasm

# 4. Execute a compiled WASI reactor module (-m) directly via cobcrun-shim (auto-detects \0asm -> wasmtime)
cargo run -p coblang-scaffold-driver --bin coblang -- -m --target=wasm32-wasip1 -O3 taxcalc.cob -o TAXCALC.wasm
cargo run -p coblang-scaffold-driver --bin cobcrun-shim -- -M . TAXCALC

# 5. Run the full 2,527-test COBOL conformance ratchet & scoreboard compiled to wasm32-wasip1 under Wasmtime (2,236 PASS / 153 XFAIL / 138 SKIP / 0 FAIL)
cargo run -p coblang-test-runner --bin coblang-test -- run \
  --target wasm32-wasip1 --wasm-runner wasmtime --bundle-dir tests \
  --baseline tests/expectations/baseline-wasm32-wasip1.toml --ratchet -j 8
cargo run -p coblang-test-runner --bin coblang-test -- summary \
  --target wasm32-wasip1 --wasm-runner wasmtime --bundle-dir tests \
  --output tests/expectations/SCOREBOARD_WASM.md --json tests/expectations/SCOREBOARD_WASM.json -j 8
```

---

## Root Documentation & Academic Paper Artifacts

- **[`BENCHMARKS.md`](BENCHMARKS.md)** — Reproducible differential performance, Peak RSS, warm compile, WebAssembly JIT / Cranelift `.cwasm` AOT, and `.wasm`/`.wasm.gz` binary-size benchmarks (`coblang` `-O2`/`-O3`/`-Oz` vs. `GnuCOBOL` `cobc` & `GCC COBOL` `gcobol`).
- **[`ARCHITECTURE.md`](ARCHITECTURE.md)** — End-to-end compiler & runtime architecture, 26-crate safety matrix (`22/26` `#![forbid(unsafe_code)]`), PE/COFF & MSVC codegen, WebAssembly (`ILP32`/`WASM64`, `simd128`, `+tail-call`, `.bss` zero-tail splitting, WASI P2 WIT, `MemoryVfs`), custom `cobol.*` MLIR 20/23 dialect, and lowering passes.
- **[`USAGE.md`](USAGE.md)** — Complete CLI reference (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`), macOS/Linux/Windows MSVC & WebAssembly setup, all 17 dialect profiles (`COBOL-60`–`COBOL-2023` & vendor dialects), runtime environment variables, and `coblang-test` harness guide.
- **[`FORMAL_SEMANTICS.md`](FORMAL_SEMANTICS.md)** — Mathematical models for Data Division `REDEFINES`/`ODO` byte layout, `SignedInt256` 38/76-digit decimal rounding, and `PERFORM ... THRU` / `ALTER` CFG semantics.
- **[`EVALUATION_METHODOLOGY.md`](EVALUATION_METHODOLOGY.md)** — Reproducible experimental design, MLIR fast-path ablation benchmarks, TCB safety audit, and ACM Artifact Evaluation guide.

---

## Active Workspace Crates (`26` Crates)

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
| `coblang-fileio` | `crates/coblang-fileio` | `DD_*` path resolution, `FileStatusCode` state machine, `SEQUENTIAL`, `LINAGE`, `LINE SEQUENTIAL`, `RELATIVE`, & freestanding `MemoryVfs` engines |
| `coblang-isam` | `crates/coblang-isam` | Pure-Rust 4096-byte CRC32 paged Order-$B$ B+Tree `INDEXED` engine with primary & duplicate alternate/split keys |
| `coblang-sort` | `crates/coblang-sort` | Multi-key algebraic/collating `SortComparator` and bounded-memory k-way external spill-merge `SortSession` |
| `coblang-report` | `crates/coblang-report` | Declarative `REPORT SECTION` (`RD`) page-zone layout, hierarchical control breaks, `SUM ... RESET ON`, `GROUP INDICATE` |
| `coblang-screen` | `crates/coblang-screen` | `SCREEN SECTION` field model, `AnsiVt100Backend` interactive TUI, and deterministic 24x80 `VirtualGridBackend` |
| `coblang-xml-json` | `crates/coblang-xml-json` | Streaming event-driven `XML PARSE`, `XML GENERATE`, `JSON PARSE`, and `JSON GENERATE` engines |
| `coblang-mlir-ffi` | `crates/coblang-mlir-ffi` | Audited dual-version LLVM 20/23 & MLIR 20/23 C-API bindings, toolchain discovery, and safe IR builders |
| `coblang-mlir` | `crates/coblang-mlir` | Custom `cobol.*` MLIR 20/23 dialect, verifier, `fast_decimal` (`i64`/`i128`/`i256` + `simd128`), `opt_fastpath`, `cfg_perform`/`promote_perform` (`+tail-call`), `.bss` `UniformFillBss`, `llvm` lowering |
| `coblang-codegen` | `crates/coblang-codegen` | Audited LLVM 20/23 `TargetMachine` bridge (`.ll`, `.s`, `.o`/`.obj`, ThinLTO bitcode), DWARF & CodeView/PDB `-g`, MSVC SDK discovery, native `cc`/`lld-link`/`link.exe`, and `wasm-ld` (`WasmLinkerSpec`) + Binaryen `wasm-opt` drivers |
| `coblang-rt-core` | `crates/coblang-rt-core` | Pure-Rust runtime context, field descriptors, `DISPLAY`, extended `ACCEPT`, heap & `EC-*` exception/profiler state |
| `coblang-wasm` | `crates/coblang-wasm` | Pure-Rust WebAssembly Core/Component validator & section profiler, COBOL `LINKAGE` -> `.wit` generator, ESM `.mjs`/`.d.ts` bindgen, WASI P2 component packager, and self-hosted WASM frontend SDK |
| `coblang-dynload` | `crates/coblang-dynload` | Audited POSIX `dlopen`/`dlsym`, Win32 `LoadLibraryExW`, & WASM `__indirect_function_table` module resolver, headless PTY/`ConPTY`, and PGID/`JobObject` sandbox |
| `coblang-rt-abi` | `crates/coblang-rt-abi` | Audited clean-room C-ABI library (`libcoblang_rt` / `coblang_rt.{dll,wasm}`: internal, `libcob`, `CBL_*`/`C$*`, EXTFH, UCRT, `libgcobol`, and WASM host VFS/stdio shims) |
| `coblang-scaffold-driver` | `tools/scaffold-driver` | Multi-personality compiler & module runner CLIs (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`) |
| `coblang-test-importer` | `tools/test-importer` | Clean-room importers for NIST CCVS-85 (`newcob.val`), GnuCOBOL (`.at`), and GCC COBOL (`cobol.dg`) |
| `coblang-test-runner` | `tools/test-runner` | Parallel `coblang-test` runner (`--target` / `--wasm-runner wasmtime`), diagnostic matcher, capability detector, and `baseline.toml` / `baseline-wasm32-wasip1.toml` ratchets |
| `coblang-bench-runner` | `tools/bench-runner` | Differential Rust benchmark runner (`coblang-bench` / `coblang-test benchmark`) comparing native & `wasm32-wasip1` JIT/AOT `coblang` (with `.wasm`/`.wasm.gz` size telemetry) against `cobc` & `gcobol` |

---

## Release SDK Archives & Clean-Room Licensing

Tagged `v*` builds publish **9 release SDK archives** onto GitHub Releases:
- **6 PGO-optimized Native Host SDKs** for Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`), and Windows MSVC (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` + companion `-pdb.zip` CodeView symbol archives), each embedding `bin/wasm-ld[.exe]`, `bin/coblang-wasm[.exe]`, and prebuilt `lib/coblang/wasm32-{wasip1,wasip2,unknown-unknown}` cross-compilation sysroots (`libcoblang_rt.a`, `libcoblang_rt_lto.a`, `coblang_rt.wasm`, WASI headers/CRT, and WASI P2 adapters) for zero-setup WebAssembly cross-compilation out of the box.
- **3 Standalone WebAssembly SDK Archives** (`coblang-<tag>-wasm32-wasip1.tar.gz`, `coblang-<tag>-wasm32-wasip2.tar.gz` WASI Preview 2 Component + `wit/coblang.wit`, and `coblang-<tag>-wasm32-unknown-unknown.tar.gz` Browser/Edge ESM `.mjs` + `.d.ts` + `MemoryVfs` SDK), accompanied by 6-platform (`5` native + `wasm32-wasip1` Wasmtime JIT & Cranelift `.cwasm` AOT) benchmark reports and `SHA256SUMS.txt`.

All compiler, runtime, and harness code in `src/`, `crates/`, and `tools/` is licensed under `Apache-2.0 WITH LLVM-exception`. See [`tests/LICENSE_MANIFEST.md`](tests/LICENSE_MANIFEST.md) for the SPDX licenses and strict clean-room isolation rules governing ported external test suites under `tests/ported/`.
