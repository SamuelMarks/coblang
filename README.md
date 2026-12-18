# `coblang`

![doc coverage](https://img.shields.io/badge/doc%20coverage-100%25-brightgreen) ![test coverage](https://img.shields.io/badge/test%20coverage-100%25-brightgreen) ![license](https://img.shields.io/badge/license-Apache--2.0%20WITH%20LLVM--exception-blue)
[![CI & Release](https://github.com/SamuelMarks/coblang/actions/workflows/ci.yml/badge.svg)](https://github.com/SamuelMarks/coblang/actions/workflows/ci.yml)

`coblang` is a clean-room, memory-safe **MLIR 20 / MLIR 23 -> LLVM 20 / LLVM 23** native & WebAssembly COBOL compiler and **pure-Rust `libcob` / `libgcobol` ABI-compatible runtime** (`libcoblang_rt` / `coblang_rt.dll` / `coblang_rt.wasm`), engineered to compile six decades of COBOL directly to optimized native machine code (`x86_64`, `aarch64`, big-endian `s390x`, `powerpc64le`/`powerpc64`, `riscv64gc`, `i686`, `armv7`) and **WebAssembly (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`)** without an intermediate C transpilation step.

- **Every Formal COBOL Standard (`1960`–`2023`)**: First-class compilation and chronological `StandardEra` enforcement across **COBOL-60**, **COBOL-61**, **COBOL-61 Extended**, **COBOL-65**, **COBOL-68**, **COBOL-74**, **COBOL-85**, **COBOL-2002**, **COBOL-2014**, and **COBOL-2023**, alongside major enterprise vendor dialects (`IBM`, `Micro Focus`, `GnuCOBOL`, `ACUCOBOL-GT`, `BS2000`, `X/Open`), pure-Rust SBCS/MBCS `CodepageId` transcoding (`EBCDIC`, `ISO-8859`, `Windows-1252`, `Shift_JIS`, `EUC-JP`, `GB18030`), and provenance-preserving `EXEC SQL` / `EXEC CICS` preprocessing.
- **Faster Than Other Open-Source COBOL Compilers (Native & WebAssembly)**: Outperforms both **`GnuCOBOL` (`cobc`)** (by **~4x–7.7x** geometric mean across Linux, macOS, and Windows, with module-outlined `-O1`/`-O2` wide-decimal helpers compiling faster than `cobc -O2`) and **`GCC COBOL` (`gcobol`)** (by **~16.7x–20x** geometric mean on Linux `x86_64` and `aarch64`), while emitting `simd128` + `tail-call` + cross-language `ThinLTO` + Binaryen `wasm-opt` WebAssembly binaries benchmarked under both Wasmtime JIT and Cranelift `.cwasm` AOT — see **[`BENCHMARKS.md`](BENCHMARKS.md)** for full methodology, per-workload data, and `--tier=enterprise` stress suites.
- **Zero `XFAIL`s & Zero `SKIP`s Across Native & All 5 WebAssembly Targets**: `22/26` workspace crates enforce `#![forbid(unsafe_code)]`, backed by **100% 5-way documentation coverage**, **100.00% function, line, branch, and region test coverage**, and monotonic **2,586-test** native (`baseline.toml`: **`2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL`**, including **`435/435` NIST CCVS-85 across all 13 modules (`NC`..`CM`)**, **`543/543` `gcobol`**, **`1,556/1,556` `gnucobol`**, and **`10` dedicated `COBOL-60`..`COBOL-2023` standard suites**) and 5-target WebAssembly (`baseline-wasm32-wasip1.toml`, `wasip1-threads`, `wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`: **`2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL`**) conformance ratchets across **67 `.bundle` manifests**.

---

## Complete COBOL Standard Support (`COBOL-60` through `COBOL-2023`)

`coblang` implements the entire historical and modern COBOL specification lineage via strongly-typed [`Dialect`](src/domain.rs) profiles and clean-room `.conf` policies ([`crates/coblang-diag`](crates/coblang-diag)):

| Standard | Specification Body | CLI Flag(s) | Key Era Capabilities Supported |
| :--- | :--- | :--- | :--- |
| **COBOL-60** | CODASYL (April 1960) | `-std=cobol60`, `-std=cobol-60` | Original 4-division architecture, pre-`PICTURE` `SIZE`/`CLASS`/`POINT LOCATION`/`SIGNED` & editing clauses, immutable `CONSTANT SECTION`, `INCLUDE`, `DEFINE` macros, `COMPUTE EQUALS`/`FROM`, `ENTER`, `PERFORM ... THRU`, `ALTER`, `NOTE`, `EXAMINE` |
| **COBOL-61** | CODASYL (1961 Revision) | `-std=cobol61`, `-std=cobol-61` | Standardized `PICTURE` (`PIC`) alongside `SIZE`/`CLASS`/`POINT LOCATION`, `66 ... RENAMES`, `SEEK`, `REDEFINES`, `ACCEPT` / `DISPLAY`, sequential mass-storage I/O |
| **COBOL-61 Extended** | CODASYL (1962) | `-std=cobol61ext`, `-std=cobol-61-extended` | Built-in `SORT` (`SD`, `USING`/`GIVING`, `INPUT`/`OUTPUT PROCEDURE` `RELEASE`/`RETURN`), `CORRESPONDING`, and declarative `REPORT WRITER` (`REPORT SECTION`, `RD`, control breaks) |
| **COBOL-65** | CODASYL (1965) | `-std=cobol65`, `-std=cobol-65` | `COPY` library inclusion, `OCCURS ... INDEXED BY` table handling, `SET`, linear and binary `SEARCH` / `SEARCH ALL`, `ACTUAL KEY` direct/relative mass-storage file handling |
| **COBOL-68** | ANS X3.23-1968 | `-std=cobol68`, `-std=cobol-68` | First ANSI USA Standard COBOL, inter-program `CALL ... USING`, `COMMUNICATION SECTION` (`CD`, `ENABLE`, `DISABLE`, `SEND`, `RECEIVE`, `PURGE`), standardized `FILE-CONTROL` |
| **COBOL-74** | ANS X3.23-1974 / ISO 1989:1978 | `-std=cobol74`, `-std=cobol-74` | `INSPECT` (`TALLYING`/`REPLACING`), `STRING`, `UNSTRING`, `MERGE`, `INDEXED` (`ISAM`) dynamic/random access, era-accurate `FILE STATUS` & `PERFORM ... AFTER` order, `LINAGE`, `DECLARATIVES` |
| **COBOL-85** | ANS X3.23-1985 / ISO 1989:1985 | `-std=cobol85`, `-std=cobol-85` | Structured scope terminators (`END-IF`, `END-PERFORM`, `END-READ`, ...), `EVALUATE`, inline `PERFORM`, `INITIALIZE`, reference modification `(off:len)`, nested programs (`GLOBAL`/`COMMON`), 42 X3.23a-1989 Intrinsic Functions (validated `435/435` across all 13 NIST CCVS-85 modules including `CM`) |
| **COBOL-2002** | ISO/IEC 1989:2002 | `-std=cobol2002`, `-std=cobol-2002` | Free Reference Format, generic OO COBOL (`CLASS-ID`/`INTERFACE-ID ... USING`, `PROPERTY`, `RAISE` exception objects), `VALIDATE`, `TYPEDEF IS STRONG`, `USAGE BIT` (`PIC 1`), `USAGE NATIONAL` (`UTF-16`), `ALLOCATE`/`FREE` (`BASED`), `EC-*` (`>>TURN`), ISO CDF (`>>IF`, `>>LEAP-SECOND`, `>>PROPAGATE`), `FUNCTION-ID`, `SCREEN SECTION` |
| **COBOL-2014** | ISO/IEC 1989:2014 | `-std=cobol2014`, `-std=cobol-2014` | Dynamic-capacity tables (`OCCURS DYNAMIC CAPACITY`), IEEE 754 decimal floating-point (`FLOAT-DECIMAL-16`/`34`, `ARITHMETIC IS STANDARD-DECIMAL`), OO method overloading, `PROCEDURE DIVISION RAISING`, `USAGE FUNCTION-POINTER`, `IS [NOT] SPECIFIED`, ISO 8601 formatted date/time intrinsics |
| **COBOL-2023** | ISO/IEC 1989:2023 | `-std=cobol2023`, `-std=cobol-2023`, `-dialect iso` | Asynchronous execution (`USAGE ASYNC-HANDLE`, `CALL`/`PERFORM ... ASYNC`, `WAIT FOR`), ISO-2023 MCS `SEND`/`RECEIVE`, logical `XOR`, character- vs byte-capacity `UTF-8` (`PIC U(n)` vs `BYTE-LENGTH`), `XML`/`JSON PARSE` & `GENERATE`, 8 ISO rounding modes, `CONTINUE AFTER`, `APPLY COMMIT` transactional `COMMIT` / `ROLLBACK` |

In addition to the 10 formal standards above, `coblang` ships drop-in enterprise vendor dialect profiles (`-std=ibm`, `-std=mf`, `-std=gnu`, `-std=acu`, `-std=bs2000`, `-std=xopen`) and custom configuration loading (`-conf=<path>`, `-cb_conf=<key>=<val>`).

---

## Performance: Beating Other Open-Source COBOL Compilers

`coblang` lowers COBOL through a domain-specific **`cobol.*` MLIR 20/23 dialect** directly into **LLVM 20/23** (`TargetMachine` + ThinLTO + 3-stage PGO), outperforming both **`GnuCOBOL` (`cobc`, C transpiler + `libcob`/`libgmp`)** and **`GCC COBOL` (`gcobol`, GCC GENERIC/GIMPLE + `libgcobol`)** across our 12-workload differential suite.

> Full per-workload tables, Peak RSS & binary-size measurements, architectural trade-offs (including `WalJournal` `COBLWAL1` page-level ACID undo journaling vs. `cobc`'s shared-`mmap` C `LMDB`/`Berkeley DB` backends on multi-process `ISAM` workloads), and one-command reproduction scripts are documented in **[`BENCHMARKS.md`](BENCHMARKS.md)**.

### 6-Platform Differential Summary (`hyperfine --shell=none`, Exact `stdout` Parity)

Ratios `< 1.00x` mean `coblang` executes in a fraction of the reference compiler's wall-clock time (`0.20x` = **5.0x faster**; `0.13x` = **7.7x faster**; `0.05x` = **20.0x faster**):

| Platform | Target Triple | `coblang` vs `GnuCOBOL` (`cobc -O2`) | `coblang` vs `GCC COBOL` (`gcobol -O2`) | Total 12-Workload Suite Time (`coblang` vs `cobc` / `gcobol`) |
| :--- | :--- | ---: | ---: | ---: |
| **Linux (`x86_64`)** | `x86_64-unknown-linux-gnu` | **0.13x geomean** (~**7.7x faster**) | **0.05x geomean** (~**20.0x faster**) | **228 ms** vs `2,596 ms` / `10,469 ms` |
| **Linux (`aarch64`)** | `aarch64-unknown-linux-gnu` | **0.13x geomean** (~**7.7x faster**) | **0.05x geomean** (~**20.0x faster**) | **260 ms** vs `3,281 ms` / `14,043 ms` |
| **macOS (`aarch64`)** | `aarch64-apple-darwin` | **0.24x–0.28x geomean** (~**3.6x–4.2x faster**) | *N/A (upstream Linux ELF only)* | **494–518 ms** vs `2,538 ms` |
| **Windows (`x86_64`)** | `x86_64-pc-windows-msvc` | **0.20x geomean** (~**5.0x faster**) | *N/A (upstream Linux ELF only)* | **417 ms** vs `3,841 ms` |
| **Windows (`ARM64`)** | `aarch64-pc-windows-msvc` | **0.19x geomean** (~**5.3x faster**) | *N/A (upstream Linux ELF only)* | **439 ms** vs `4,480 ms` |
| **WebAssembly (WASI / Wasmtime)** | `wasm32-wasip1` | **0.34x AOT geomean** (~**2.9x faster** than native `cobc`, `11/12` wins) | *N/A (sandboxed WASI)* | **614 ms** (`.cwasm` AOT) / **2,012 ms** (cold-process JIT) vs `3,100 ms` (`537 KiB` avg `-Oz` `.wasm.gz`) |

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

# Run all 2,586 conformance tests against the zero-XFAIL/zero-SKIP monotonic baseline ratchet
cargo run -p coblang-test-runner --bin coblang-test -- run --bundle-dir tests --baseline tests/expectations/baseline.toml --ratchet --require-all-pass -j 8

# Regenerate the conformance scoreboard (2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL)
cargo run -p coblang-test-runner --bin coblang-test -- summary --bundle-dir tests --output tests/expectations/SCOREBOARD.md --json tests/expectations/SCOREBOARD.json -j 8

# Run differential benchmarks (or `--tier=enterprise` 250k-LOC / multi-process ISAM WAL / external SORT stress suite)
./benchmarks/run_benchmarks.sh
cargo run --release -p coblang-bench-runner --bin coblang-bench -- run-suite --tier=enterprise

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

# 5. Run the full 2,586-test COBOL conformance ratchet & scoreboard compiled to wasm32-wasip1 under Wasmtime (2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL)
cargo run -p coblang-test-runner --bin coblang-test -- run \
  --target wasm32-wasip1 --wasm-runner wasmtime --bundle-dir tests \
  --baseline tests/expectations/baseline-wasm32-wasip1.toml --ratchet --require-all-pass -j 8
cargo run -p coblang-test-runner --bin coblang-test -- summary \
  --target wasm32-wasip1 --wasm-runner wasmtime --bundle-dir tests \
  --output tests/expectations/SCOREBOARD_WASM.md --json tests/expectations/SCOREBOARD_WASM.json -j 8
```

---

## Root Documentation & Academic Paper Artifacts

- **[`BENCHMARKS.md`](BENCHMARKS.md)** — Reproducible differential performance, Peak RSS, warm compile, WebAssembly JIT / Cranelift `.cwasm` AOT, `.wasm`/`.wasm.gz` binary-size, and `--tier=enterprise` stress benchmarks (`coblang` `-O2`/`-O3`/`-Oz` vs. `GnuCOBOL` `cobc` & `GCC COBOL` `gcobol`).
- **[`ARCHITECTURE.md`](ARCHITECTURE.md)** — End-to-end compiler & runtime architecture, 26-crate safety matrix (`22/26` `#![forbid(unsafe_code)]`), multi-ISA (`x86_64`/`aarch64`/`s390x`/`ppc64`/`riscv64`/`i686`/`armv7`) & PE/COFF codegen, hierarchical `DebugTypeTree` DWARF/CodeView, `WalJournal` & `OsRecordLockPort`, WebAssembly (`ILP32`/`WASM64`, `simd128`, `+tail-call`, WASI P2 WIT, `MemoryVfs`), and `cobol.*` MLIR 20/23 passes.
- **[`USAGE.md`](USAGE.md)** — Complete CLI reference (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`), macOS/Linux/Windows MSVC & WebAssembly setup, all 17 dialect profiles (`COBOL-60`–`COBOL-2023` & vendor dialects), SBCS/MBCS `CodepageId` & `EXEC SQL`/`CICS` flags, sanitizers, DWARF pretty-printers, runtime environment variables, and `coblang-test` harness guide.
- **[`FORMAL_SEMANTICS.md`](FORMAL_SEMANTICS.md)** — Mathematical models for two-phase `COPY`/`REPLACE`/`CDF` provenance, `REDEFINES`/`ODO` target-parameterized byte layout, `SignedInt256` 38/76-digit decimal rounding, `PERFORM ... THRU` / `ALTER` CFG & bounded `THRU` promotion, and `COBLWAL1` page-level undo journaling.
- **[`EVALUATION_METHODOLOGY.md`](EVALUATION_METHODOLOGY.md)** — Reproducible experimental design across all 2,586 conformance tests (`NC`..`CM`, `gcobol`, `gnucobol`, and all 10 `COBOL-60`..`COBOL-2023` standard suites), MLIR fast-path & WASI AOT ablation benchmarks, `--tier=enterprise` compilation/stress protocol, TCB safety audit, and ACM Artifact Evaluation guide.

---

## Active Workspace Crates (`26` Crates)

| Crate | Path | Responsibility |
| :--- | :--- | :--- |
| `coblang-common` | `.` (`src/`) | Arena IDs, `SourceSpan`, validated domain bounds, unified `CoblangError`, `.bundle` manifest parser |
| `coblang-diag` | `crates/coblang-diag` | Case-folding `SymbolInterner`, expansion-aware `SourceMap`, warning engine, 17-dialect `.conf` loader (`StandardEraProfile` `COBOL-60`–`COBOL-2023`), & pure-Rust SBCS/MBCS `codepage.rs` engine |
| `coblang-pp` | `crates/coblang-pp` | Fixed/Free/Auto scanner, `COPY ... REPLACING`, `REPLACE`, target-endian/ISA ISO CDF (`>>IF`, `>>DEFINE`), clean-room `EXEC SQL`/`EXEC CICS` (`exec_block.rs`) hook, `-t`/`-T` listings |
| `coblang-syntax` | `crates/coblang-syntax` | Context-sensitive lexer (`LexerMode::Picture`, HP octal literals), 4-division AST (`FileLockBatchHint`), resilient recursive-descent & Pratt parser |
| `coblang-hir` | `crates/coblang-hir` | Canonical symbol-resolved `HirModule`, `HirType` (28 usages), `HirXmlValidationSource`, and `HirPlace` |
| `coblang-sema` | `crates/coblang-sema` | Nested scopes (`GLOBAL`/`COMMON`), 10-standard era validation, `PicEditOp` compiler, byte-exact `REDEFINES`/`LIKE`/`ODO` layout, typechecker |
| `coblang-decimal` | `crates/coblang-decimal` | Zero-alloc `SignedInt256` (76-digit intermediate), 8 ISO 2023 rounding modes, endian-aware Zoned/Packed/Binary/Float codecs |
| `coblang-pic` | `crates/coblang-pic` | `PictureProgram` edit/de-edit VM, WASM-accelerated `FastNumericEditTemplate`, category `MOVE` matrix, `INITIALIZE`, `STRING`, `UNSTRING`, `INSPECT` |
| `coblang-intrinsics` | `crates/coblang-intrinsics` | Pure-Rust ISO 2023 / GnuCOBOL / `gcobol` math, financial, statistical, calendar, string, & CCSID `DISPLAY-OF`/`NATIONAL-OF` Unicode intrinsics |
| `coblang-fileio` | `crates/coblang-fileio` | `DD_*` path resolution, `FileStatusCode` state machine, cross-process `OsRecordLockPort` `FileLockRegistry`, `SEQUENTIAL`, `LINAGE`, `LINE SEQUENTIAL`, `RELATIVE`, & `MemoryVfs` engines |
| `coblang-isam` | `crates/coblang-isam` | Pure-Rust 4096-byte CRC32 paged B+Tree `INDEXED` engine with `WalJournal` (`COBLWAL1`) ACID undo log, `tx_generation` cache invalidation, `BULK-ADDITION`, & WASI page coalescing |
| `coblang-sort` | `crates/coblang-sort` | Multi-key algebraic/collating `SortComparator` and bounded-memory k-way external spill-merge `SortSession` |
| `coblang-report` | `crates/coblang-report` | Declarative `REPORT SECTION` (`RD`) page-zone layout, hierarchical control breaks, `SUM ... RESET ON`, `GROUP INDICATE` |
| `coblang-screen` | `crates/coblang-screen` | `SCREEN SECTION` field model, binary `terminfo.rs` capability lookup, SGR-1006/X10 mouse decoder, combined `COLOR` attributes, `AnsiVt100Backend`, & `VirtualGridBackend` |
| `coblang-xml-json` | `crates/coblang-xml-json` | Streaming event-driven `XML PARSE` (with pure-Rust DTD/XSD `VALIDATING` & `WITH ENCODING`), `XML GENERATE`, `JSON PARSE`, and `JSON GENERATE` engines |
| `coblang-mlir-ffi` | `crates/coblang-mlir-ffi` | Audited dual-version LLVM 20/23 & MLIR 20/23 C-API bindings, multi-target (`x86_64`/`aarch64`/`s390x`/`ppc64`/`riscv64`/`i686`/`armv7`/`wasm`) & DWARF struct/union builders |
| `coblang-mlir` | `crates/coblang-mlir` | Custom `cobol.*` MLIR 20/23 dialect, verifier, `fast_decimal` (`-O1`/`-O2` outlined `19..=37`-digit helpers + `simd128`), `opt_fastpath` (big-endian `BINARY`), `cfg_perform`/`promote_perform`, `.bss` `UniformFillBss` |
| `coblang-codegen` | `crates/coblang-codegen` | Audited LLVM 20/23 `TargetMachine` bridge, hierarchical `DebugTypeTree` DWARF v4/v5 & CodeView/PDB `-g`, `-fsanitize=address,undefined`, native (`cc`/`lld-link`/`link.exe`) & `wasm-ld`/`wasm-opt` drivers |
| `coblang-rt-core` | `crates/coblang-rt-core` | Pure-Rust runtime context, field descriptors, `DISPLAY`, extended `ACCEPT`, heap & ISO-2023 `EC-*` exception/profiler state |
| `coblang-wasm` | `crates/coblang-wasm` | Pure-Rust WebAssembly Core/Component validator & section profiler, COBOL `LINKAGE` -> `.wit` generator, ESM `.mjs`/`.d.ts` bindgen, WASI P2 component packager, and self-hosted WASM frontend SDK |
| `coblang-dynload` | `crates/coblang-dynload` | Audited thread-safe POSIX `dlopen`/`dlsym`, Win32 `LoadLibraryExW`, & WASM `__indirect_function_table` module resolver, headless PTY/`ConPTY`, and PGID/`JobObject` sandbox |
| `coblang-rt-abi` | `crates/coblang-rt-abi` | Audited clean-room C-ABI library (`libcoblang_rt` / `coblang_rt.{dll,wasm}`: `fcntl`/`LockFileEx` `OsByteRangeLockAdapter`, `WalJournal` `COMMIT`/`ROLLBACK`, foreign-thread `libcob.h`, `CBL_*`/`C$*`, EXTFH, `libgcobol`, WASM VFS) |
| `coblang-scaffold-driver` | `tools/scaffold-driver` | Multi-personality compiler & module runner CLIs (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`) |
| `coblang-test-importer` | `tools/test-importer` | Clean-room importers for NIST CCVS-85 (`newcob.val`), GnuCOBOL (`.at`), and GCC COBOL (`cobol.dg` `dg-xfail-run-if` / `dg-shouldfail`) |
| `coblang-test-runner` | `tools/test-runner` | Parallel `coblang-test` runner (`--target` / `--wasm-runner wasmtime`), diagnostic matcher, capability detector (`iconv:ibm1140`), and `baseline.toml` / `baseline-wasm32-wasip1.toml` ratchets |
| `coblang-bench-runner` | `tools/bench-runner` | Differential Rust benchmark & `--tier=enterprise` stress runner (`coblang-bench` / `coblang-test benchmark`) comparing native & `wasm32-wasip1` JIT/AOT `coblang` against `cobc` & `gcobol` |

---

## Release SDK Archives, Distro Packaging (`packaging/`), & Clean-Room Licensing

Tagged `v*` builds publish **9 release SDK archives** onto GitHub Releases (each bundling `share/coblang/gdb/coblang_gdb.py` and `coblang_lldb.py` COBOL DWARF pretty-printers), alongside reproducible system-package manifests under [`packaging/`](packaging) for **Homebrew** (`homebrew/coblang.rb`), **Debian/Ubuntu** (`debian/`), **Fedora/RHEL** (`rpm/coblang.spec`), **Arch Linux** (`arch/PKGBUILD`), **Nix** (`nix/flake.nix`), and **Windows WinGet** (`winget/SamuelMarks.coblang.yaml`) verified by `scripts/ci/validate_distro_manifests.py`:
- **6 PGO-optimized Native Host SDKs** for Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`), and Windows MSVC (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` + companion `-pdb.zip` CodeView symbol archives), each embedding `bin/wasm-ld[.exe]`, `bin/coblang-wasm[.exe]`, and prebuilt `lib/coblang/wasm32-{wasip1,wasip2,unknown-unknown}` cross-compilation sysroots (`libcoblang_rt.a`, `libcoblang_rt_lto.a`, `coblang_rt.wasm`, WASI headers/CRT, and WASI P2 adapters) for zero-setup WebAssembly cross-compilation out of the box.
- **3 Standalone WebAssembly SDK Archives** (`coblang-<tag>-wasm32-wasip1.tar.gz`, `coblang-<tag>-wasm32-wasip2.tar.gz` WASI Preview 2 Component + `wit/coblang.wit`, and `coblang-<tag>-wasm32-unknown-unknown.tar.gz` Browser/Edge ESM `.mjs` + `.d.ts` + `MemoryVfs` SDK), accompanied by 6-platform (`5` native + `wasm32-wasip1` Wasmtime JIT & Cranelift `.cwasm` AOT) benchmark reports and `SHA256SUMS.txt`.

All compiler, runtime, and harness code in `src/`, `crates/`, and `tools/` is licensed under `Apache-2.0 WITH LLVM-exception`. See [`tests/LICENSE_MANIFEST.md`](tests/LICENSE_MANIFEST.md) for the SPDX licenses and strict clean-room isolation rules governing ported external test suites under `tests/ported/`.
