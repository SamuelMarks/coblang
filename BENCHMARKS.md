<!-- SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception -->

# `coblang` vs. GnuCOBOL (`cobc`) & GCC COBOL (`gcobol`) — Benchmarks & Trade-Off Analysis

This document tracks reproducible compile-time, run-time, resident memory (Peak RSS), and binary-size benchmarks comparing **`coblang` `0.0.2`** (`-O2`, `-O3`, and `-Oz` WebAssembly code-size optimization, built atop **MLIR 20/23** and **LLVM 20/23**) against the two open-source GNU COBOL compilers:

1. **`GnuCOBOL` (`cobc`)** — The GNU project COBOL compiler (`cobc -x -free -O2`), transpiling COBOL into C and linking against `libcob` (with GMP/MPIR decimal routines and Berkeley DB / LMDB / VBISAM indexed file handlers).
2. **`GCC COBOL` (`gcobol`)** — The GNU Compiler Collection (`gcc/cobol`, GCC 15/16+) native COBOL frontend (`gcobol -ffree-form -O2`), lowering COBOL into GCC GENERIC/GIMPLE SSA and linking against `libgcobol`.

Unlike synthetic suites that measure only specialized compiler fast-paths, the `benchmarks/suite/` corpus is explicitly split into **two balanced tiers (`12` workloads total)**:

- **Tier A (`01`–`08` — Fast-Path & SSA-Eligible Kernels)**: Scalar `COMP-5`, `<= 31`-digit `COMP-3`, `PERFORM ... THRU` state machines, `PIC $$$`/`ZZZ` editing, `INDEXED BY` `SEARCH`, fixed/single-byte `STRING`/`INSPECT`/`UNSTRING`, and in-memory single-key `LINE SEQUENTIAL` `SORT USING/GIVING`.
- **Tier B (`09`–`12` — General Runtime, Zoned Display, & `ISAM` B+Tree Workloads)**: Dynamic `ORGANIZATION IS INDEXED` (`ISAM`) primary + alternate key CRUD (`WRITE`/`READ`/`REWRITE`/`DELETE`/`START`), signed `USAGE DISPLAY` zoned overpunch & `SIGN IS TRAILING SEPARATE` ledgers, general multi-delimiter `STRING`/`UNSTRING` (`POINTER`, `TALLYING`, `DELIMITER IN`, `COUNT IN`), and procedural `SORT` (`INPUT`/`OUTPUT PROCEDURE` `RELEASE`/`RETURN`) on 3 composite keys.

---

## Reproducing & Updating the Benchmark Table

Re-running the benchmark suite requires [`hyperfine`](https://github.com/sharkdp/hyperfine) (`>= 1.18`, `2.0+` recommended for kernel Peak RSS telemetry) and at least one GNU COBOL compiler (`cobc` and/or `gcobol`) on `PATH`:

```sh
# Unix (Linux / macOS): build release-optimized `coblang`, `libcoblang_rt`, and `coblang-bench`,
# verify exact stdout parity across isolated per-compiler sandboxes, and update ONLY the table below:
./benchmarks/run_benchmarks.sh

# Reuse already-built release binaries (e.g. inside CI benchmark jobs) and export RFC 8259 JSON:
python3 benchmarks/run_benchmarks.py --skip-build --json-out target/benchmarks.json

# Windows PowerShell / cross-platform Python (MSVC x64 & ARM64):
python benchmarks/run_benchmarks.py --cobc-mode auto --gcobol-mode auto

# Customize warmup/sample counts, override platform slug, or filter to a single workload:
./benchmarks/run_benchmarks.sh --warmup 3 --runs 10
./benchmarks/run_benchmarks.sh --warmup 1 --runs 5 --filter 09_indexed

# Require BOTH `cobc` and `gcobol` (e.g. on Linux x86_64 / aarch64 CI hosts with GCC 15/16+):
./benchmarks/run_benchmarks.sh --cobc-mode required --gcobol-mode required --max-geomean-ratio 1.00

# Benchmark WebAssembly (`wasm32-wasip1` Wasmtime JIT, Cranelift `.cwasm` AOT, and `-Oz` `.wasm`/`.wasm.gz` size):
python3 benchmarks/run_benchmarks.py --skip-build --platform wasm32-wasip1 --wasm-mode required --cobc-mode auto --gcobol-mode auto --update-mode print-only --json-out target/benchmarks-wasm.json

# Build a PGO-optimized compiler + runtime before benchmarking (`llvm-profdata` 3-stage pipeline):
python3 scripts/build_pgo.py --locked

# Or invoke via `coblang-test benchmark` or run the opt-in `--tier=enterprise` stress suite:
cargo run --release -p coblang-test-runner --bin coblang-test -- benchmark --warmup 1 --runs 5
cargo run --release -p coblang-bench-runner --bin coblang-bench -- run-suite --tier=enterprise
```

> [!NOTE]
> **Surgical Table Updates & Platform Availability**: [`benchmarks/run_benchmarks.sh`](benchmarks/run_benchmarks.sh) invokes `coblang-bench` ([`tools/bench-runner`](tools/bench-runner)), which replaces **only** the Markdown lines bounded by standalone `<!-- BENCHMARK_TABLE_START -->` and `<!-- BENCHMARK_TABLE_END -->` markers below. Under `--gcobol-mode auto` (the default), hosts where upstream GCC `gcobol` is not distributed natively (such as macOS Darwin Mach-O and Windows MSVC, since upstream `gcobol` currently targets `x86_64-linux-gnu` and `aarch64-linux-gnu` ELF) measure `cobc` vs. `coblang -O2` / `-O3` and mark `gcobol` cells `N/A (not installed)`, while Linux CI hosts populate all four compiler columns.

### Measurement Methodology & Anti-Skew Safeguards

1. **Release-Profile Compiler & Runtime (`ThinLTO` / Optional `PGO`)**: Both `coblang` (`coblang-scaffold-driver`) and the pure-Rust runtime (`libcoblang_rt` / `coblang_rt.dll` from `coblang-rt-abi`) are compiled with `cargo build --release --locked` (`lto = "thin"`, `codegen-units = 1`).
2. **Isolated Per-Compiler Sandboxes (`slot_coblang_o2`, `slot_coblang_o3`, `slot_cobc`, `slot_gcobol`)**: Every compiler slot compiles and executes inside its own dedicated subdirectory under `target/benchmarks-work/<stem>/`. Binary-incompatible runtime artifacts—such as `coblang-isam` (`COBLISAM`) vs. `GnuCOBOL` Berkeley DB (`libdb`) or `libgcobol` `INDEXED` files—never collide across compilers.
3. **Differential Behavioral Gate**: Every `.cob` workload is compiled and executed once per active compiler before timing begins. Any non-zero exit code or byte-level `stdout` divergence aborts the run immediately with `CoblangError::BenchmarkParityMismatch`.
4. **Zero-Shell-Jitter `hyperfine --shell=none` Timing**: `coblang-bench` invokes `hyperfine --shell=none` directly on native PE/COFF (`.exe`), Mach-O, or ELF binaries as well as `wasmtime run` JIT and `--allow-precompiled` Cranelift `.cwasm` AOT invocations for `wasm32-wasip1` inside process-group / Win32 `JobObject` sandboxes.
5. **Geometric Mean (`GEOMEAN / WINS`) vs. Summed Runtime (`TOTAL`)**:
   - **Why both rows matter**: Arithmetic `TOTAL` wall-clock sums are heavily skewed by whichever single benchmark runs longest (for example, `01_comp5_scalar_loop` accounts for over half of `cobc`'s summed runtime because `COMPUTE` over 18-digit `COMP-5` triggers `libgmp` decimal intermediates in `cobc`).
   - **`GEOMEAN / WINS (<1.00x)`** computes the unweighted geometric mean of per-workload `coblang / oracle` speed ratios (`< 1.00x` = `coblang` is faster; `> 1.00x` = `coblang` is slower) alongside the exact count of workloads `[wins/total]` where `coblang` beat the reference compiler.

---

## Benchmark Results (`coblang 0.0.2` vs. GnuCOBOL `cobc` & GCC `gcobol`)

<!-- BENCHMARK_TABLE_START -->

> **Host Platform**: `macOS (aarch64)` (`aarch64-apple-darwin`) | **Compilers**: `coblang (coblang compiler) 0.0.2 [MLIR/LLVM 20]` (`-O2`, `-O3`), `cobc 3.2.0`, `gcobol N/A`

| Benchmark | GnuCOBOL (`cobc 3.2.0`) Run | GCC (`gcobol N/A`) Run | `coblang -O2` Run (vs `cobc` / `gcobol`) | `coblang -O3` Run (vs `cobc` / `gcobol`) | Compile Warm (`cobc` / `gcobol` / `-O2` / `-O3`) | Peak RSS (`cobc` / `gcobol` / `-O2` / `-O3`) | Binary Size (`cobc` / `gcobol` / `-O2` / `-O3`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `01_comp5_scalar_loop` | 1385.78 ms ± 9.63 ms | N/A (not installed) | 38.84 ms ± 0.30 ms (**0.03x** / N/A) | 38.03 ms ± 1.38 ms (**0.03x** / N/A) | 196.28 ms / N/A / 129.70 ms / 116.10 ms | 2.8 MiB / N/A / 3.1 MiB / 3.1 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `02_packed_comp3_financial` | 87.67 ms ± 2.14 ms | N/A (not installed) | 16.11 ms ± 0.78 ms (**0.18x** / N/A) | 15.59 ms ± 0.61 ms (**0.18x** / N/A) | 191.15 ms / N/A / 138.07 ms / 197.38 ms | 2.8 MiB / N/A / 3.2 MiB / 3.1 MiB | 50 KiB / N/A / 51 KiB / 51 KiB |
| `03_wide_31digit_decimal` | 50.03 ms ± 1.63 ms | N/A (not installed) | 27.26 ms ± 2.96 ms (**0.54x** / N/A) | 16.06 ms ± 0.41 ms (**0.32x** / N/A) | 219.73 ms / N/A / 188.89 ms / 358.13 ms | 2.9 MiB / N/A / 3.1 MiB / 3.1 MiB | 50 KiB / N/A / 51 KiB / 51 KiB |
| `04_perform_thru_cfg` | 36.32 ms ± 1.82 ms | N/A (not installed) | 10.23 ms ± 0.33 ms (**0.28x** / N/A) | 10.52 ms ± 0.54 ms (**0.29x** / N/A) | 187.70 ms / N/A / 150.56 ms / 123.10 ms | 2.8 MiB / N/A / 3.1 MiB / 3.1 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `05_picture_move_editing` | 80.29 ms ± 2.37 ms | N/A (not installed) | 37.55 ms ± 1.00 ms (**0.47x** / N/A) | 13.24 ms ± 0.59 ms (**0.16x** / N/A) | 197.84 ms / N/A / 127.64 ms / 171.32 ms | 2.8 MiB / N/A / 3.2 MiB / 3.1 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `06_table_search_subscript` | 42.72 ms ± 2.91 ms | N/A (not installed) | 9.02 ms ± 1.02 ms (**0.21x** / N/A) | 9.02 ms ± 1.21 ms (**0.21x** / N/A) | 197.35 ms / N/A / 129.51 ms / 132.18 ms | 2.9 MiB / N/A / 3.1 MiB / 3.1 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `07_string_inspect_tokens` | 108.00 ms ± 1.40 ms | N/A (not installed) | 15.89 ms ± 2.90 ms (**0.15x** / N/A) | 16.32 ms ± 1.96 ms (**0.15x** / N/A) | 202.76 ms / N/A / 129.54 ms / 132.72 ms | 2.8 MiB / N/A / 3.1 MiB / 3.2 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `08_sequential_sort_io` | 59.72 ms ± 13.02 ms | N/A (not installed) | 32.59 ms ± 11.77 ms (**0.55x** / N/A) | 40.10 ms ± 20.32 ms (**0.67x** / N/A) | 192.90 ms / N/A / 128.39 ms / 172.99 ms | 4.0 MiB / N/A / 4.4 MiB / 4.4 MiB | 50 KiB / N/A / 52 KiB / 51 KiB |
| `09_indexed_isam_crud` | 563.43 ms ± 394.51 ms | N/A (not installed) | 279.51 ms ± 12.18 ms (**0.50x** / N/A) | 285.87 ms ± 2.26 ms (**0.51x** / N/A) | 185.26 ms / N/A / 224.66 ms / 173.77 ms | 4.1 MiB / N/A / 5.4 MiB / 5.2 MiB | 51 KiB / N/A / 53 KiB / 52 KiB |
| `10_signed_zoned_display` | 39.33 ms ± 2.42 ms | N/A (not installed) | 14.23 ms ± 0.81 ms (**0.36x** / N/A) | 12.54 ms ± 1.10 ms (**0.32x** / N/A) | 201.91 ms / N/A / 160.52 ms / 234.53 ms | 2.9 MiB / N/A / 3.2 MiB / 3.2 MiB | 50 KiB / N/A / 53 KiB / 51 KiB |
| `11_general_unstring_delim` | 53.16 ms ± 0.96 ms | N/A (not installed) | 24.59 ms ± 1.17 ms (**0.46x** / N/A) | 23.50 ms ± 1.35 ms (**0.44x** / N/A) | 191.03 ms / N/A / 127.20 ms / 132.29 ms | 2.9 MiB / N/A / 3.2 MiB / 3.2 MiB | 50 KiB / N/A / 53 KiB / 52 KiB |
| `12_sort_procedures_multikey` | 31.56 ms ± 3.68 ms | N/A (not installed) | 12.11 ms ± 1.35 ms (**0.38x** / N/A) | 12.74 ms ± 0.66 ms (**0.40x** / N/A) | 192.47 ms / N/A / 132.86 ms / 153.48 ms | 3.9 MiB / N/A / 4.8 MiB / 4.8 MiB | 51 KiB / N/A / 52 KiB / 51 KiB |
| **GEOMEAN / WINS (<1.00x)** | **baseline** | **baseline** | **0.28x [12/12] / N/A** | **0.24x [12/12] / N/A** | **vs `cobc`: 0.74x / 0.85x · vs `gcobol`: N/A / N/A** | **—** | **—** |
| **TOTAL / MAX-RSS / AVG-SIZE** | **2537.98 ms** | **N/A** | **517.91 ms (0.20x / N/A)** | **493.54 ms (0.19x / N/A)** | **2356.36 ms / N/A / 1767.53 ms / 2097.99 ms** | **4.1 MiB / N/A / 5.4 MiB / 5.2 MiB** | **50 KiB / N/A / 52 KiB / 51 KiB** |

<!-- BENCHMARK_TABLE_END -->

---

## Workload Catalog & Execution-Path Classification

| Workload | Tier | Compiler / Runtime Path Exercised |
| :--- | :--- | :--- |
| [`01_comp5_scalar_loop`](benchmarks/suite/bench_01_comp5_scalar_loop.cob) | **Tier A** (Fast-Path) | `20,000,000`-step `PERFORM VARYING` native 64-bit binary (`PIC S9(18) COMP-5`) algebraic reduction (`opt_fastpath` `i64` SSA register lowering + LLVM `GlobalOpt`/`InstCombine` vs. `cobc` `mpz_t` `COMPUTE` intermediates) |
| [`02_packed_comp3_financial`](benchmarks/suite/bench_02_packed_comp3_financial.cob) | **Tier A** (Fast-Path) | `400,000` iterations of `PIC S9(13)V99 COMP-3` compound interest & tax calculation with `ROUNDED` and `ON SIZE ERROR` (inline MLIR BCD/`i128` codec + basic-block SSA forwarding) |
| [`03_wide_31digit_decimal`](benchmarks/suite/bench_03_wide_31digit_decimal.cob) | **Tier A** (Fast-Path) | `200,000` iterations of 31-digit (`PIC S9(23)V9(8) PACKED-DECIMAL`) exact `DIVIDE ... ROUNDED` and `COMPUTE` (inline MLIR `i256` scaled division + BCD pack/unpack) |
| [`04_perform_thru_cfg`](benchmarks/suite/bench_04_perform_thru_cfg.cob) | **Tier A** (Fast-Path) | `500,000` dispatches across a 4-paragraph batch state machine (`PERFORM TX-VALIDATE THRU TX-COMMIT-EXIT` + `EVALUATE`, exercising `promote_perform` + internal-linkage LLVM inlining) |
| [`05_picture_move_editing`](benchmarks/suite/bench_05_picture_move_editing.cob) | **Tier A** (Fast-Path) | `300,000` numeric-to-edited `MOVE`s (`PIC $$$,$$$,$$9.99CR` & `PIC ZZZ,ZZZ,ZZ9.99-`) + constant `RefMod` checks (`FastNumericEditTemplate` + `coblang_rt_edit_i128_fast` + inline integer loads) |
| [`06_table_search_subscript`](benchmarks/suite/bench_06_table_search_subscript.cob) | **Tier A** (Fast-Path) | `150,000` indexed `OCCURS 64 TIMES INDEXED BY` updates, `FUNCTION MOD`, `SET`, and linear `SEARCH` lookups (inline `HirType::Index`, branchless floored `MOD`, static-stride GEP) |
| [`07_string_inspect_tokens`](benchmarks/suite/bench_07_string_inspect_tokens.cob) | **Tier A** (Fast-Path) | `200,000` fixed-record builds and single-byte tokenizations (`STRING DELIMITED BY SIZE` `memcpy`, SIMD-vectorized `scf.for` `INSPECT`, and `coblang_rt_unstring_byte_fast`) |
| [`08_sequential_sort_io`](benchmarks/suite/bench_08_sequential_sort_io.cob) | **Tier A** (Fast-Path) | `25,000`-record `LINE SEQUENTIAL` generation, single-key `SORT ... USING ... GIVING`, and scan (`64 KiB` slab buffers + `RecordArena` + 64-bit `PrimaryKeyFastPrefix`) |
| [`09_indexed_isam_crud`](benchmarks/suite/bench_09_indexed_isam_crud.cob) | **Tier B** (General / I/O) | `1,500`-record `ORGANIZATION IS INDEXED` (`DYNAMIC`) primary + `ALTERNATE RECORD KEY WITH DUPLICATES` `WRITE`, random `READ`, `REWRITE`, `DELETE`, and `START`/`READ NEXT` (`coblang-isam` CRC32 B+Tree pager + `CleanPageLruCache` vs. `cobc` Berkeley DB / LMDB) |
| [`10_signed_zoned_display`](benchmarks/suite/bench_10_signed_zoned_display.cob) | **Tier B** (Zoned / Separate Sign) | `40,000` iterations of signed `USAGE DISPLAY` (`PIC S9(13)V99` trailing overpunch) and `PIC S9(19)V9(6) SIGN IS TRAILING SEPARATE` `ROUNDED` arithmetic (`FastDecimal` inline `ZonedDisplay` overpunch & separate-sign byte codecs) |
| [`11_general_unstring_delim`](benchmarks/suite/bench_11_general_unstring_delim.cob) | **Tier B** (General RT) | `35,000` iterations of `STRING ... DELIMITED BY SPACES WITH POINTER` and `UNSTRING ... DELIMITED BY "::" OR ALL "/"` with `DELIMITER IN`, `COUNT IN`, `POINTER`, and `TALLYING` (arena-backed stack-descriptor `M10StringInspectStaging` + inline integer counter writebacks) |
| [`12_sort_procedures_multikey`](benchmarks/suite/bench_12_sort_procedures_multikey.cob) | **Tier B** (General RT) | `25,000`-record procedural `SORT` (`INPUT PROCEDURE` `RELEASE` + `OUTPUT PROCEDURE` `RETURN`) across 3 composite keys (`PIC X(4)` ASC, signed `COMP-3` DESC, `COMP-5` ASC via `CompositeKeyFastPrefix` + `RecordArena`) |

---

## Architectural Comparison: `coblang` vs. `GnuCOBOL` (`cobc`) vs. `GCC COBOL` (`gcobol`)

| Dimension | `coblang` (MLIR 20/23 + LLVM 20/23) | `GnuCOBOL` (`cobc` + `libcob`) | `GCC COBOL` (`gcobol` + `libgcobol`) |
| :--- | :--- | :--- | :--- |
| **Compilation Pipeline** | COBOL -> HIR -> `cobol.*` MLIR -> `llvm.*` MLIR -> `LLVMRunPasses` (`PassBuilder`) -> in-process LLVM `TargetMachine` `.o` + linker | COBOL -> generated `.c` translation unit -> external C compiler (`clang`/`gcc`) -> `libcob` | COBOL -> `cobol1` parser -> GCC GENERIC / GIMPLE SSA -> RTL -> `as` + `libgcobol` |
| **Host & WebAssembly Target Support** | Native Linux/macOS/Windows/AIX across **`x86_64`, `aarch64`, big-endian `s390x`, `powerpc64le`/`powerpc64`, `riscv64gc`, `i686`, `armv7`**, **and 5 WebAssembly targets** (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`) without an external C compiler | Linux, macOS, Windows (MinGW / MSVC via C compiler), BSD, proprietary Unix (Emscripten only via C transpilation) | Currently `x86_64-linux-gnu` and `aarch64-linux-gnu` ELF (GCC 15/16+) |
| **Memory-Safety TCB** | **Safe Rust** across frontend, decimal/PIC/ISAM/WAL/SORT/XML-XSD/terminfo/codepage/WASM engines (`22/26` workspace crates `#![forbid(unsafe_code)]`) | 100% C (`cobc` + `libcob` + `libgmp` + `libdb`/LMDB/VBISAM + `libxml2`) | 100% C++ (`gcc/cobol` frontend + `libgcobol` runtime) |
| **Fixed-Point Decimal Precision** | `1..=38` digits (`FastDecimal` `-O1`/`-O2` module-outlined `19..=37`-digit helpers & `-O3` inline `i64`/`i128`/`i256` for `<= 37`-digit `COMP-5`, `COMP-3`, and `USAGE DISPLAY`; runtime `SignedInt256` stack for 38-digit & `EC-*`-checked items) | `1..=38` digits (`libcob` BCD + `libgmp` `mpz_t` multiprecision intermediates) | `1..=37` digits (`__int128`-backed fixed-point trees & `libgcobol` decimal helpers) |
| **Indexed File (`ISAM`) Backend** | Self-contained pure-Rust 4 KiB CRC32 paged B+Tree (`coblang-isam`, `#![forbid(unsafe_code)]`, `WalJournal` `COBLWAL1` page-level ACID undo log, `tx_generation` cross-process cache invalidation, adaptive `CleanPagePoolCapacity`, & POSIX `fcntl`/Win32 `LockFileEx` byte-range record locks) | Pluggable mature C engines: Berkeley DB (`libdb`), LMDB, VBISAM, or DISAM with shared-memory page pools and multi-process record locks | `libgcobol` runtime I/O descriptors |

---

## Objective Findings: Trade-Offs & Performance Profile Across Tier A & Tier B

Across the 12-workload suite on `macOS (aarch64)`, `coblang` achieves a **`0.24x` (`-O3`) to `0.28x` (`-O2`) geometric-mean runtime ratio** (~`3.6x–4.2x` geometric-mean speedup, compared to the `0.19x–0.20x` summed `TOTAL` ratio skewed by `01_comp5_scalar_loop`), winning **`12/12` workloads** across both Tier A (`01`–`08`) and Tier B (`09`–`12`) while also compiling faster than `cobc -O2` (`0.74x` at `-O2`, `0.85x` at `-O3`):

### 1. Where `GnuCOBOL` (`cobc`) Retains Advantages

- **Module-Outlined `-O1`/`-O2` Wide Decimal Compilation vs. `-O3` Full Inlining (`03_wide_31digit_decimal`, `10_signed_zoned_display`)**: Under `FastDecimalLoweringPolicy` (`DecimalOutlineDigitThreshold = 19` at `-O1`/`-O2`/`-Os`/`-Oz`, `38` at `-O3`), `-O2` deduplicates `19..=37`-digit `i128`/`i256` BCD/Zoned pack/unpack and `div_rem_pow10_rounded` helpers once per MLIR module—dropping `-O2` warm compile time below `cobc -O2` (`188.9 ms` vs. `219.7 ms` on `03_wide_31digit_decimal` and `160.5 ms` vs. `201.9 ms` on `10_signed_zoned_display`)—whereas `-O3` keeps full inline unrolled `i256` trees (`234.5–358.1 ms` warm compile) for maximum loop throughput (`0.32x` runtime).
- **Cross-Process `ISAM` Concurrency, Adaptive `CleanPagePoolCapacity`, & `WalJournal` ACID Durability**: `coblang-isam` pairs demand-paged `CleanPagePoolCapacity` (`64` pages = `256 KiB` initial baseline, `5.2–5.4 MiB` Peak RSS vs. `cobc`'s `4.1 MiB`), `tx_generation` (`WalGeneration`) cross-process cache invalidation, `COBLWAL1` `O(dirty_pages)` undo journaling (`WalJournal`), and `OsRecordLockPort` (`fcntl` / `LockFileEx`) byte-range record locks (`MASS-UPDATE` & `BULK-ADDITION`). GnuCOBOL's optional C engines (`LMDB` `mmap`) still hold a memory-sharing edge when dozens of processes map a single buffer cache in kernel space.

### 2. Where `coblang` Outperforms `GnuCOBOL` (`cobc`) (`< 1.00x`)

- **Register-Promoted `COMP-5`, `INDEXED BY`, and `PERFORM ... THRU` (`01`, `04`, `06` — `0.03x` to `0.29x`)**: Internalizing non-`EXTERNAL` `WORKING-STORAGE` globals (`LLVMInternalLinkage`) and promoting non-overlapping `PERFORM ... THRU` ranges into internal functions lets LLVM `GlobalOpt`, `Inliner`, and `IndVarSimplify` hoist scalar state into CPU registers (`04` at `10.2–10.5 ms` vs. `36.3 ms`, `06` at `9.0 ms` vs. `42.7 ms`). Note that `01_comp5_scalar_loop`'s `36x` gap (`38.0–38.8 ms` vs. `1385.8 ms`) largely reflects `cobc` promoting `COMPUTE` expressions on 18-digit `PIC S9(18) COMP-5` to `libgmp` (`mpz_t`) decimal intermediates; on Linux, `gcobol` also lowers binary integers through GCC's native middle-end.
- **Inline `COMP-3`, Signed Overpunch, & Separate-Sign `USAGE DISPLAY` (`02`, `03`, `10` — `0.18x` to `0.54x`, `0.18x–0.32x` at `-O3`)**: `FastDecimal` lowers `<= 37`-digit `COMP-3` and signed/separate-sign `USAGE DISPLAY` (`ZonedDisplay` ASCII/EBCDIC leading/trailing overpunch and `'+'`/`'-'`, preserving `-0` semantics) into branchless SSA arithmetic and loop-hoisted `i64`/`i128` accumulators (`3.1x–5.6x` faster than `cobc` at `-O3`).
- **Zero-Allocation `STRING`/`UNSTRING`, `PICTURE` Editing, & `INSPECT` (`05`, `07`, `11` — `0.15x` to `0.47x`)**: Precompiled `FastNumericEditTemplate` masks and inline digit-scatter lowering (`05` dropping to `13.2 ms` = `0.16x` at `-O3` vs. `80.3 ms` `cobc`), vectorized byte-loop `INSPECT` (`07` at `15.9–16.3 ms` vs. `108.0 ms`), and arena-backed stack-descriptor general `STRING`/`UNSTRING` (`11` at `23.5–24.6 ms` vs. `53.2 ms`) run `2.2x–6.8x` faster than `cobc`.
- **128-Bit Composite-Prefix `SORT` & Clean-Page Cached `ISAM` (`08`, `09`, `12` — `0.38x` to `0.67x`)**: `CompositeKeyFastPrefix` pre-extracts 128-bit order-preserving normalized prefixes across 1–4 `Alphanumeric`, `COMP-3`, `COMP-5`, and unsigned `Zoned` keys in `RecordArena` (`08` at `0.55x–0.67x` and procedural 3-key `12` at `0.38x–0.40x`), while `Pager`'s bounded `CleanPageLruCache` eliminates redundant 4 KiB OS reads and CRC32 checks across B+Tree traversals (`09` at `279.5–285.9 ms ± 2.3–12.2 ms` vs. `cobc`'s `563.4 ms ± 394.5 ms`).

### 3. WebAssembly (`wasm32-wasip1` / Wasmtime) JIT, Cranelift AOT, & `-Oz` Binary-Size Profile

Cross-compiling all 12 workloads to `wasm32-wasip1` (`ILP32`, `--stack-first`) and executing inside `wasmtime` on `macOS (aarch64)` (with byte-for-byte `stdout` parity verified against native `cobc 3.2.0 -O2`) yields:

| Workload | Native `cobc -O2` | WASM `-O2` (JIT) | WASM `-O3 +simd128 +lto` (JIT) | WASM `-O3` Cranelift AOT (`.cwasm`) | `-O3` AOT vs `cobc` / vs WASM `-O2` | Raw `.wasm` (`-O2` / `-O3` / `-Oz`) | Gzip `.wasm.gz` (`-Oz`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `01_comp5_scalar_loop` | 1391.27 ms | 154.83 ms | 137.63 ms | 42.26 ms | **0.03x** / **0.27x** | 1452 / 914 / 888 KiB | **518 KiB** |
| `02_packed_comp3_financial` | 89.73 ms | 118.85 ms | 183.32 ms | 18.45 ms | **0.21x** / **0.16x** | 1454 / 923 / 895 KiB | **523 KiB** |
| `03_wide_31digit_decimal` | 45.51 ms | 158.40 ms | 151.63 ms | 32.03 ms | **0.70x** / **0.20x** | 1459 / 927 / 894 KiB | **523 KiB** |
| `04_perform_thru_cfg` | 34.26 ms | 134.70 ms | 147.08 ms | 20.61 ms | **0.60x** / **0.15x** | 1452 / 918 / 891 KiB | **520 KiB** |
| `05_picture_move_editing` | 78.24 ms | 147.57 ms | 131.30 ms | 21.88 ms | **0.28x** / **0.15x** | 1453 / 921 / 894 KiB | **522 KiB** |
| `06_table_search_subscript` | 37.45 ms | 144.93 ms | 106.48 ms | 14.27 ms | **0.38x** / **0.10x** | 1453 / 920 / 893 KiB | **522 KiB** |
| `07_string_inspect_tokens` | 111.75 ms | 142.98 ms | 125.72 ms | 24.19 ms | **0.22x** / **0.17x** | 1454 / 917 / 889 KiB | **519 KiB** |
| `08_sequential_sort_io` | 57.12 ms | 165.31 ms | 141.86 ms | 60.06 ms | **1.05x** / **0.36x** | 1522 / 981 / 953 KiB | **558 KiB** |
| `09_indexed_isam_crud` | 1121.80 ms | 415.32 ms | 420.67 ms | 306.69 ms | **0.27x** / **0.74x** | 1526 / 1113 / 1080 KiB | **629 KiB** |
| `10_signed_zoned_display` | 40.82 ms | 134.11 ms | 110.29 ms | 16.47 ms | **0.40x** / **0.12x** | 1515 / 937 / 905 KiB | **529 KiB** |
| `11_general_unstring_delim` | 53.61 ms | 148.74 ms | 139.80 ms | 37.66 ms | **0.70x** / **0.25x** | 1478 / 935 / 907 KiB | **530 KiB** |
| `12_sort_procedures_multikey` | 38.64 ms | 146.26 ms | 112.60 ms | 18.94 ms | **0.49x** / **0.13x** | 1508 / 969 / 941 KiB | **551 KiB** |
| **GEOMEAN / TOTAL / AVG** | **3100.20 ms** | **2012.00 ms (`1.73x` [2/12])** | **1908.37 ms** | **613.51 ms (`0.34x` [11/12])** | **`0.34x` vs `cobc` / `0.30x` vs `-O2`** | **1477 / 940 / 919 KiB** | **avg `537 KiB`** |

- **Cranelift `.cwasm` AOT Beats Native `cobc -O2` by `2.9x` Geomean (`0.34x` Ratio, `11/12` Wins)**: Precompiled `coblang --target=wasm32-wasip1 -O3` modules (`wasmtime run --allow-precompiled <workload>.cwasm`, `613.51 ms` total, `15.8–17.6 MiB` Peak RSS) outperform native `cobc -O2` (`3,100.20 ms` total) on `11/12` workloads (and reach `1.05x` near-parity on `08_sequential_sort_io`), while eliminating the `~110–130 ms` cold Cranelift JIT compilation cost (`86–92 MiB` JIT RSS) paid on every un-precompiled `wasmtime run` CLI invocation.
- **Cross-Language ThinLTO (`libcoblang_rt_lto.a`) + `-Oz` + `wasm-opt` Cuts `.wasm` Size by `38%`**: Linking bitcode-embedded `libcoblang_rt_lto.a` via `wasm-ld --gc-sections --lto-O3` and Binaryen `wasm-opt -Oz --converge` dead-strips unused runtime subsystems (`ISAM`, `XML`/XSD, `JSON`, `REPORT`, `SCREEN`/`terminfo`, unused codepages), reducing self-contained `.wasm` binaries from `1,477 KiB` avg (`-O2` non-LTO, `0.63x` faster warm compile time than `cobc`) to **`919 KiB` raw `.wasm`** and **`537 KiB` gzip (`.wasm.gz`)**, at the cost of `5.5–7.5 s` whole-program LTO + Binaryen convergence compile time.
- **Bounded `PERFORM ... THRU` Promotion, Inline `PICTURE` Digit Scattering, & WASI Page Coalescing (`04`, `05`, `09`)**: Promoting bounded multi-paragraph `PERFORM ... THRU` ranges (`passes/promote_perform.rs`) with intra-function `cf.switch` (`br_table`) fallback on `wasm32-*` (`04` at `20.6 ms` AOT vs. `34.3 ms` `cobc`), inline `i64`/`simd128` digit scattering for common `PIC $$$`/`ZZZ` templates (`05` at `21.9 ms` AOT vs. `78.2 ms` `cobc`), and `Pager` dirty-page write-back coalescing across non-`MANUAL` WASI sessions (`09` at `306.7 ms ± 11.9 ms` AOT) keep sandboxed WASI faster than native `cobc -O2` across all three workloads.

### 4. Enterprise-Scale Stress Suite (`--tier=enterprise`) & Remaining Threats to Validity

- **Host & `gcobol` Coverage**: Single-host tables recorded on macOS (`aarch64`) or Windows (`x86_64` / `ARM64`) cannot execute upstream `gcobol` directly because `gcc/cobol` currently targets Linux ELF (`x86_64-linux-gnu` and `aarch64-linux-gnu`). Automated 4-way (`cobc`, `gcobol`, `coblang -O2`, `coblang -O3`) and 6-platform (`5` native + `wasm32-wasip1`) CI matrix benchmarking + GitHub Release Markdown publication runs in [`.github/workflows/ci.yml`](.github/workflows/ci.yml) (`benchmark-matrix`, `aggregate-benchmarks`, and `release`).
- **Opt-In Enterprise Macro-Workloads (`coblang-bench run-suite --tier=enterprise`)**: Beyond the 12 fast default workloads, `tools/bench-runner/src/enterprise.rs` provides three clean-room Apache-2.0 enterprise stress workloads: (1) `stress_01_250k_loc_copybook_batch` (`>= 250,000` expanded LOC multi-program compilation with nested `COPY ... REPLACING`, reporting `LOC/sec` and compiler Peak RSS), (2) `stress_02_multiprocess_isam_wal` (`4`-process concurrent `LOCK MODE IS AUTOMATIC` `ISAM` contention + `WalJournal` `COMMIT`/`ROLLBACK` durability verification), and (3) `stress_03_external_sort_spill` (`COB_SORT_MEMORY=4194304` multi-run external k-way spill-merge verification).
