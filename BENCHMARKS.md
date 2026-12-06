<!-- SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception -->

# `coblang` vs. GnuCOBOL (`cobc`) & GCC COBOL (`gcobol`) — Benchmarks & Trade-Off Analysis

This document tracks reproducible compile-time, run-time, resident memory (Peak RSS), and binary-size benchmarks comparing **`coblang` `0.0.2`** (`-O2` and `-O3`, built atop **MLIR 20/23** and **LLVM 20/23**) against the two open-source GNU COBOL compilers:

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

# Build a PGO-optimized compiler + runtime before benchmarking (`llvm-profdata` 3-stage pipeline):
python3 scripts/build_pgo.py --locked

# Or invoke via `coblang-test benchmark`:
cargo run --release -p coblang-test-runner --bin coblang-test -- benchmark --warmup 1 --runs 5
```

> [!NOTE]
> **Surgical Table Updates & Platform Availability**: [`benchmarks/run_benchmarks.sh`](benchmarks/run_benchmarks.sh) invokes `coblang-bench` ([`tools/bench-runner`](tools/bench-runner)), which replaces **only** the Markdown lines bounded by standalone `<!-- BENCHMARK_TABLE_START -->` and `<!-- BENCHMARK_TABLE_END -->` markers below. Under `--gcobol-mode auto` (the default), hosts where upstream GCC `gcobol` is not distributed natively (such as macOS Darwin Mach-O and Windows MSVC, since upstream `gcobol` currently targets `x86_64-linux-gnu` and `aarch64-linux-gnu` ELF) measure `cobc` vs. `coblang -O2` / `-O3` and mark `gcobol` cells `N/A (not installed)`, while Linux CI hosts populate all four compiler columns.

### Measurement Methodology & Anti-Skew Safeguards

1. **Release-Profile Compiler & Runtime (`ThinLTO` / Optional `PGO`)**: Both `coblang` (`coblang-scaffold-driver`) and the pure-Rust runtime (`libcoblang_rt` / `coblang_rt.dll` from `coblang-rt-abi`) are compiled with `cargo build --release --locked` (`lto = "thin"`, `codegen-units = 1`).
2. **Isolated Per-Compiler Sandboxes (`slot_coblang_o2`, `slot_coblang_o3`, `slot_cobc`, `slot_gcobol`)**: Every compiler slot compiles and executes inside its own dedicated subdirectory under `target/benchmarks-work/<stem>/`. Binary-incompatible runtime artifacts—such as `coblang-isam` (`COBLISAM`) vs. `GnuCOBOL` Berkeley DB (`libdb`) or `libgcobol` `INDEXED` files—never collide across compilers.
3. **Differential Behavioral Gate**: Every `.cob` workload is compiled and executed once per active compiler before timing begins. Any non-zero exit code or byte-level `stdout` divergence aborts the run immediately with `CoblangError::BenchmarkParityMismatch`.
4. **Zero-Shell-Jitter `hyperfine --shell=none` Timing**: `coblang-bench` invokes `hyperfine --shell=none` directly on native PE/COFF (`.exe`), Mach-O, or ELF binaries inside process-group / Win32 `JobObject` sandboxes.
5. **Geometric Mean (`GEOMEAN / WINS`) vs. Summed Runtime (`TOTAL`)**:
   - **Why both rows matter**: Arithmetic `TOTAL` wall-clock sums are heavily skewed by whichever single benchmark runs longest (for example, `01_comp5_scalar_loop` accounts for over half of `cobc`'s summed runtime because `COMPUTE` over 18-digit `COMP-5` triggers `libgmp` decimal intermediates in `cobc`).
   - **`GEOMEAN / WINS (<1.00x)`** computes the unweighted geometric mean of per-workload `coblang / oracle` speed ratios (`< 1.00x` = `coblang` is faster; `> 1.00x` = `coblang` is slower) alongside the exact count of workloads `[wins/total]` where `coblang` beat the reference compiler.

---

## Benchmark Results (`coblang 0.0.2` vs. GnuCOBOL `cobc` & GCC `gcobol`)

<!-- BENCHMARK_TABLE_START -->

> **Host Platform**: `macOS (aarch64)` (`aarch64-apple-darwin`) | **Compilers**: `coblang (coblang compiler) 0.0.2 [MLIR/LLVM 20]` (`-O2`, `-O3`), `cobc 3.2.0`, `gcobol N/A`

| Benchmark | GnuCOBOL (`cobc 3.2.0`) Run | GCC (`gcobol N/A`) Run | `coblang -O2` Run (vs `cobc` / `gcobol`) | `coblang -O3` Run (vs `cobc` / `gcobol`) | Compile Warm (`cobc` / `gcobol` / `-O2` / `-O3`) | Peak RSS (`cobc` / `gcobol` / `-O2` / `-O3`) | Binary Size (`cobc` / `gcobol` / `-O2` / `-O3`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `01_comp5_scalar_loop` | 1363.11 ms ± 43.04 ms | N/A (not installed) | 41.35 ms ± 3.15 ms (**0.03x** / N/A) | 41.68 ms ± 1.64 ms (**0.03x** / N/A) | 182.94 ms / N/A / 120.86 ms / 122.21 ms | 2.8 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `02_packed_comp3_financial` | 84.07 ms ± 2.75 ms | N/A (not installed) | 15.66 ms ± 1.56 ms (**0.19x** / N/A) | 13.26 ms ± 2.29 ms (**0.16x** / N/A) | 172.93 ms / N/A / 172.31 ms / 171.01 ms | 2.8 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 51 KiB / 51 KiB |
| `03_wide_31digit_decimal` | 50.40 ms ± 2.50 ms | N/A (not installed) | 14.80 ms ± 1.36 ms (**0.29x** / N/A) | 15.71 ms ± 1.23 ms (**0.31x** / N/A) | 176.31 ms / N/A / 234.72 ms / 246.02 ms | 2.9 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `04_perform_thru_cfg` | 32.97 ms ± 3.85 ms | N/A (not installed) | 13.31 ms ± 0.98 ms (**0.40x** / N/A) | 11.95 ms ± 1.48 ms (**0.36x** / N/A) | 178.54 ms / N/A / 110.32 ms / 116.00 ms | 2.8 MiB / N/A / 2.8 MiB / 2.9 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `05_picture_move_editing` | 77.63 ms ± 2.83 ms | N/A (not installed) | 38.57 ms ± 2.85 ms (**0.50x** / N/A) | 38.21 ms ± 2.78 ms (**0.49x** / N/A) | 171.37 ms / N/A / 126.08 ms / 121.97 ms | 2.8 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `06_table_search_subscript` | 41.20 ms ± 2.27 ms | N/A (not installed) | 11.35 ms ± 0.92 ms (**0.28x** / N/A) | 12.03 ms ± 2.02 ms (**0.29x** / N/A) | 177.16 ms / N/A / 115.46 ms / 114.21 ms | 2.9 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `07_string_inspect_tokens` | 103.67 ms ± 4.02 ms | N/A (not installed) | 15.64 ms ± 2.41 ms (**0.15x** / N/A) | 17.96 ms ± 0.65 ms (**0.17x** / N/A) | 176.86 ms / N/A / 116.23 ms / 122.95 ms | 2.8 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 51 KiB / 50 KiB |
| `08_sequential_sort_io` | 59.17 ms ± 7.22 ms | N/A (not installed) | 18.76 ms ± 3.25 ms (**0.32x** / N/A) | 21.85 ms ± 3.67 ms (**0.37x** / N/A) | 188.47 ms / N/A / 137.13 ms / 144.83 ms | 4.0 MiB / N/A / 4.1 MiB / 4.0 MiB | 50 KiB / N/A / 52 KiB / 51 KiB |
| `09_indexed_isam_crud` | 310.06 ms ± 460.75 ms | N/A (not installed) | 128.93 ms ± 4.01 ms (**0.42x** / N/A) | 123.95 ms ± 3.62 ms (**0.40x** / N/A) | 185.75 ms / N/A / 169.19 ms / 162.58 ms | 4.2 MiB / N/A / 5.1 MiB / 4.9 MiB | 51 KiB / N/A / 53 KiB / 52 KiB |
| `10_signed_zoned_display` | 38.55 ms ± 2.74 ms | N/A (not installed) | 11.41 ms ± 1.48 ms (**0.30x** / N/A) | 6.17 ms ± 1.28 ms (**0.16x** / N/A) | 182.94 ms / N/A / 249.19 ms / 256.40 ms | 2.9 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 52 KiB / 51 KiB |
| `11_general_unstring_delim` | 50.42 ms ± 1.26 ms | N/A (not installed) | 21.70 ms ± 4.72 ms (**0.43x** / N/A) | 24.91 ms ± 1.13 ms (**0.49x** / N/A) | 177.78 ms / N/A / 131.94 ms / 126.95 ms | 2.9 MiB / N/A / 2.9 MiB / 2.9 MiB | 50 KiB / N/A / 53 KiB / 51 KiB |
| `12_sort_procedures_multikey` | 30.12 ms ± 2.13 ms | N/A (not installed) | 14.75 ms ± 1.65 ms (**0.49x** / N/A) | 14.36 ms ± 0.74 ms (**0.48x** / N/A) | 190.81 ms / N/A / 150.34 ms / 151.52 ms | 3.9 MiB / N/A / 4.5 MiB / 4.5 MiB | 51 KiB / N/A / 52 KiB / 51 KiB |
| **GEOMEAN / WINS (<1.00x)** | **baseline** | **baseline** | **0.26x [12/12] / N/A** | **0.25x [12/12] / N/A** | **vs `cobc`: 0.82x / 0.83x · vs `gcobol`: N/A / N/A** | **—** | **—** |
| **TOTAL / MAX-RSS / AVG-SIZE** | **2241.36 ms** | **N/A** | **346.22 ms (0.15x / N/A)** | **342.03 ms (0.15x / N/A)** | **2161.87 ms / N/A / 1833.75 ms / 1856.63 ms** | **4.2 MiB / N/A / 5.1 MiB / 4.9 MiB** | **50 KiB / N/A / 51 KiB / 51 KiB** |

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
| **Host Target Support** | Native Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`), and Windows MSVC (`x86_64`, `ARM64`) without an external C compiler | Linux, macOS, Windows (MinGW / MSVC via C compiler), BSD, proprietary Unix | Currently `x86_64-linux-gnu` and `aarch64-linux-gnu` ELF (GCC 15/16+) |
| **Memory-Safety TCB** | **Safe Rust** across frontend, decimal/PIC/ISAM/SORT engines (`21/25` workspace crates `#![forbid(unsafe_code)]`) | 100% C (`cobc` + `libcob` + `libgmp` + `libdb`/LMDB/VBISAM + `libxml2`) | 100% C++ (`gcc/cobol` frontend + `libgcobol` runtime) |
| **Fixed-Point Decimal Precision** | `1..=38` digits (`FastDecimal` inline `i64`/`i128`/`i256` for `<= 37`-digit `COMP-5`, `COMP-3`, and signed/unsigned/separate-sign `USAGE DISPLAY`; runtime `SignedInt256` stack for 38-digit & `EC-*`-checked items) | `1..=38` digits (`libcob` BCD + `libgmp` `mpz_t` multiprecision intermediates) | `1..=37` digits (`__int128`-backed fixed-point trees & `libgcobol` decimal helpers) |
| **Indexed File (`ISAM`) Backend** | Self-contained pure-Rust 4 KiB CRC32 paged B+Tree (`coblang-isam`, `#![forbid(unsafe_code)]`, bounded `1 MiB` `CleanPageLruCache` across `READ`/`START` probes) | Pluggable mature C engines: Berkeley DB (`libdb`), LMDB, VBISAM, or DISAM with shared-memory page pools and multi-process record locks | `libgcobol` runtime I/O descriptors |

---

## Objective Findings: Trade-Offs & Performance Profile Across Tier A & Tier B

Across the 12-workload suite on `macOS (aarch64)`, `coblang` achieves a **`0.25x` (`-O3`) to `0.26x` (`-O2`) geometric-mean runtime ratio** (~`3.8x–4.0x` geometric-mean speedup, compared to the `0.15x` summed `TOTAL` ratio skewed by `01_comp5_scalar_loop`), winning **`12/12` workloads** across both Tier A (`01`–`08`) and Tier B (`09`–`12`):

### 1. Where `GnuCOBOL` (`cobc`) Retains Advantages

- **Warm Compile Time on Wide Inline Decimal IR (`03_wide_31digit_decimal`, `10_signed_zoned_display`)**: Unrolling 25–31-digit `i128`/`i256` scaled division, `ROUNDED` remainder arithmetic, and BCD / zoned overpunch codecs directly into LLVM IR makes `coblang`'s warm compilation `33%–40%` slower than `cobc -O2` on `bench_03` (`235–246 ms` vs. `176 ms`) and `bench_10` (`249–256 ms` vs. `183 ms`), trading compile time for `3.2x–6.2x` faster loop execution (`6.2–15.7 ms` vs. `38.6–50.4 ms`). Note that across the full 12-workload suite, `coblang` compiles `17%–18%` faster overall (`1.83–1.86 s` vs. `2.16 s`) because single-pass in-process LLVM `TargetMachine` codegen avoids spawning an external C compiler per program.
- **Mature Multi-Process Shared-Memory `ISAM` & External C Ecosystem**: `GnuCOBOL` delegates `ORGANIZATION IS INDEXED` to battle-tested C engines (`Berkeley DB`, `LMDB`, `VBISAM`) supporting multi-process shared-memory buffer pools, whereas `coblang-isam`'s safe userspace `CleanPageLruCache` (`256` pages = `1 MiB`) caches clean `BTreeInternal`/`BTreeLeaf` pages per open connector handle (`+0.7–0.9 MiB` Peak RSS on `09_indexed_isam_crud`: `4.9–5.1 MiB` vs. `4.2 MiB`).

### 2. Where `coblang` Outperforms `GnuCOBOL` (`cobc`) (`< 1.00x`)

- **Register-Promoted `COMP-5`, `INDEXED BY`, and `PERFORM ... THRU` (`01`, `04`, `06` — `0.03x` to `0.40x`)**: Internalizing non-`EXTERNAL` `WORKING-STORAGE` globals (`LLVMInternalLinkage`) and promoting non-overlapping `PERFORM ... THRU` ranges into internal functions lets LLVM `GlobalOpt`, `Inliner`, and `IndVarSimplify` hoist scalar state into CPU registers. Note that `01_comp5_scalar_loop`'s `33x` gap (`41.4 ms` vs. `1363.1 ms`) largely reflects `cobc` promoting `COMPUTE` expressions on 18-digit `PIC S9(18) COMP-5` to `libgmp` (`mpz_t`) decimal intermediates; on Linux, `gcobol` also lowers binary integers through GCC's native middle-end.
- **Inline `COMP-3`, Signed Overpunch, & Separate-Sign `USAGE DISPLAY` (`02`, `03`, `10` — `0.16x` to `0.31x`)**: `FastDecimal` lowers `<= 37`-digit `COMP-3` and signed/separate-sign `USAGE DISPLAY` (`ZonedDisplay` ASCII/EBCDIC leading/trailing overpunch and `'+'`/`'-'`, preserving `-0` semantics) into branchless SSA arithmetic and loop-hoisted `i64`/`i128` accumulators (`3.2x–6.2x` faster than `cobc`).
- **Zero-Allocation `STRING`/`UNSTRING`, `PICTURE` Editing, & `INSPECT` (`05`, `07`, `11` — `0.15x` to `0.50x`)**: Precompiled `FastNumericEditTemplate` masks (`05`), vectorized byte-loop `INSPECT` (`07`), and arena-backed stack-descriptor general `STRING`/`UNSTRING` with lock-free thread-local staging and inline native `POINTER`/`COUNT IN`/`TALLYING` updates (`11` — `21.7–24.9 ms` vs. `50.4 ms`) run `2.0x–6.6x` faster than `cobc`.
- **128-Bit Composite-Prefix `SORT` & Clean-Page Cached `ISAM` (`08`, `09`, `12` — `0.32x` to `0.49x`)**: `CompositeKeyFastPrefix` pre-extracts 128-bit order-preserving normalized prefixes across 1–4 `Alphanumeric`, `COMP-3`, `COMP-5`, and unsigned `Zoned` keys in `RecordArena` (`08` at `0.32x–0.37x` and procedural 3-key `12` at `0.48x–0.49x`), while `Pager`'s bounded `CleanPageLruCache` eliminates redundant 4 KiB OS reads and CRC32 checks across B+Tree traversals (`09` at `124.0–128.9 ms ± 3.6–4.0 ms` vs. `cobc`'s `310.1 ms ± 460.8 ms`).

### 3. Remaining Threats to Validity & Unmeasured Workloads

- **Host & `gcobol` Coverage**: Single-host tables recorded on macOS (`aarch64`) or Windows (`x86_64` / `ARM64`) cannot execute upstream `gcobol` directly because `gcc/cobol` currently targets Linux ELF (`x86_64-linux-gnu` and `aarch64-linux-gnu`). Automated 4-way (`cobc`, `gcobol`, `coblang -O2`, `coblang -O3`) and 5-platform CI matrix benchmarking + GitHub Release Markdown publication runs in [`.github/workflows/ci.yml`](.github/workflows/ci.yml) (`benchmark-matrix`, `aggregate-benchmarks`, and `release`).
- **Enterprise Scale & External C Ecosystem**: All 12 suite programs are compact single-unit benchmarks (`< 150` LOC) whose working sets fit in RAM (`<= 5 MiB` RSS). Multi-hundred-thousand-LOC `COPY`-heavy compilation throughput, multi-gigabyte external `SORT` merge spills, multi-process POSIX/Win32 `ISAM` record locking contention, and `XML PARSE` / `JSON PARSE` throughput against C `libxml2` remain open evaluation dimensions.
