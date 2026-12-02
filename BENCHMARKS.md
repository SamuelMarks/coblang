<!-- SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception -->

# `coblang` vs. GnuCOBOL (`cobc`) & GCC COBOL (`gcobol`) — Benchmarks & Architectural Analysis

This document tracks reproducible compile-time, run-time, resident memory (Peak RSS), and binary-size benchmarks comparing **`coblang` `0.0.1`** (`-O2` and `-O3`, built atop **MLIR 20/23** and **LLVM 20/23**) against the **two GNU COBOL compilers**:

1. **`GnuCOBOL` (`cobc`)** — The GNU project COBOL compiler (`cobc -x -free -O2`), transpiling COBOL into C and linking against `libcob`.
2. **`GCC COBOL` (`gcobol`)** — The GNU Compiler Collection (`gcc/cobol`, GCC 15/16+) native COBOL frontend (`gcobol -ffree-form -O2`), lowering COBOL into GCC GENERIC/GIMPLE and linking against `libgcobol`.

---

## Reproducing & Updating the Benchmark Table

Re-running the benchmark suite requires [`hyperfine`](https://github.com/sharkdp/hyperfine) (`>= 1.18`, `2.0+` recommended for kernel Peak RSS telemetry) and at least one GNU COBOL compiler (`cobc` and/or `gcobol`) on `PATH`:

```sh
# Build release-optimized `coblang`, `libcoblang_rt`, and `coblang-bench`, verify exact stdout
# parity against installed GNU COBOL compilers, measure compile/run metrics, and update ONLY the table below:
./benchmarks/run_benchmarks.sh

# Customize warmup/sample counts or filter to a single workload substring:
./benchmarks/run_benchmarks.sh --warmup 3 --runs 10
./benchmarks/run_benchmarks.sh --warmup 1 --runs 5 --filter 01_comp5

# Require BOTH `cobc` and `gcobol` (e.g. on Linux CI hosts with GCC 15/16 `gcobol` + GnuCOBOL `cobc`):
./benchmarks/run_benchmarks.sh --cobc-mode required --gcobol-mode required

# Or invoke via `coblang-test benchmark`:
cargo run --release -p coblang-test-runner --bin coblang-test -- benchmark --warmup 1 --runs 5
```

> [!NOTE]
> **Surgical Table Updates & Host Availability**: [`benchmarks/run_benchmarks.sh`](benchmarks/run_benchmarks.sh) invokes `coblang-bench` ([`tools/bench-runner`](tools/bench-runner)), which replaces **only** the Markdown lines bounded by standalone `<!-- BENCHMARK_TABLE_START -->` and `<!-- BENCHMARK_TABLE_END -->` markers below. Under `--gcobol-mode auto` (the default), hosts where upstream GCC `gcobol` is not yet distributed natively (such as macOS Darwin Mach-O, since upstream `gcobol` currently targets `x86_64-linux-gnu` / `aarch64-linux-gnu` ELF) automatically measure `cobc` vs. `coblang -O2` / `-O3` and mark `gcobol` cells `N/A (not installed)`, while Linux hosts with `gcobol` populate all four compiler columns automatically.

### Measurement Methodology

1. **Release-Profile Compiler & Runtime**: Both `coblang` (`coblang-scaffold-driver`) and the pure-Rust runtime (`libcoblang_rt` from `coblang-rt-abi`) are compiled with `cargo build --release --locked` and linked via `COBLANG_RT_LIB_DIR` before timing begins.
2. **Differential Behavioral Gate**: Inside an isolated per-benchmark sandbox (`target/benchmarks-work/<stem>/`), every `.cob` workload is compiled and executed once under `coblang -x -free -O2`, `coblang -x -free -O3`, and every active GNU COBOL compiler (`cobc -x -free -O2`, `gcobol -ffree-form -O2`). Any non-zero exit code or byte-level `stdout` divergence aborts the benchmark run immediately with `CoblangError::BenchmarkParityMismatch`.
3. **Metrics Reported**:
   - **Run**: Native executable wall-clock `median ± σ` in milliseconds, plus relative speed ratios `coblang / cobc` and `coblang / gcobol` (`< 1.00x` = **`coblang` is faster**; `> 1.00x` = `coblang` is slower).
   - **Compile Warm**: Single-unit compile + link wall-clock median (`cobc / gcobol / -O2 / -O3`).
   - **Peak RSS**: Median kernel maximum resident set size during execution (`MiB`).
   - **Binary Size**: Linked Mach-O/ELF native executable size (`KiB`).

---

## Benchmark Results (`coblang 0.0.1` vs. GnuCOBOL `cobc` & GCC `gcobol`)

<!-- BENCHMARK_TABLE_START -->

| Benchmark | GnuCOBOL (`cobc 3.2.0`) Run | GCC (`gcobol N/A`) Run | `coblang -O2` Run (vs `cobc` / `gcobol`) | `coblang -O3` Run (vs `cobc` / `gcobol`) | Compile Warm (`cobc` / `gcobol` / `-O2` / `-O3`) | Peak RSS (`cobc` / `gcobol` / `-O2` / `-O3`) | Binary Size (`cobc` / `gcobol` / `-O2` / `-O3`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `01_comp5_scalar_loop` | 1320.84 ms ± 23.39 ms | N/A (not installed) | 36.79 ms ± 1.68 ms (**0.03x** / N/A) | 66.81 ms ± 1.83 ms (**0.05x** / N/A) | 182.37 ms / N/A / 109.98 ms / 111.53 ms | 2.8 MiB / N/A / 2.9 MiB / 3.0 MiB | 50 KiB / N/A / 52 KiB / 51 KiB |
| `02_packed_comp3_financial` | 80.91 ms ± 3.06 ms | N/A (not installed) | 786.64 ms ± 13.42 ms (**9.72x** / N/A) | 786.33 ms ± 5.31 ms (**9.72x** / N/A) | 176.57 ms / N/A / 118.68 ms / 119.05 ms | 2.8 MiB / N/A / 3.3 MiB / 3.3 MiB | 50 KiB / N/A / 53 KiB / 52 KiB |
| `03_wide_31digit_decimal` | 45.84 ms ± 2.09 ms | N/A (not installed) | 444.84 ms ± 6.33 ms (**9.70x** / N/A) | 445.99 ms ± 8.16 ms (**9.73x** / N/A) | 176.97 ms / N/A / 110.38 ms / 105.21 ms | 2.9 MiB / N/A / 3.2 MiB / 3.2 MiB | 50 KiB / N/A / 53 KiB / 52 KiB |
| `04_perform_thru_cfg` | 32.28 ms ± 2.52 ms | N/A (not installed) | 17.94 ms ± 1.83 ms (**0.56x** / N/A) | 15.02 ms ± 1.39 ms (**0.47x** / N/A) | 180.57 ms / N/A / 112.70 ms / 110.33 ms | 2.8 MiB / N/A / 3.0 MiB / 3.0 MiB | 50 KiB / N/A / 52 KiB / 51 KiB |
| `05_picture_move_editing` | 74.68 ms ± 1.35 ms | N/A (not installed) | 321.03 ms ± 1.63 ms (**4.30x** / N/A) | 318.69 ms ± 3.94 ms (**4.27x** / N/A) | 173.59 ms / N/A / 112.87 ms / 108.28 ms | 2.8 MiB / N/A / 3.2 MiB / 3.2 MiB | 50 KiB / N/A / 53 KiB / 52 KiB |
| `06_table_search_subscript` | 42.14 ms ± 2.82 ms | N/A (not installed) | 1276.83 ms ± 17.90 ms (**30.30x** / N/A) | 1257.44 ms ± 13.16 ms (**29.84x** / N/A) | 176.56 ms / N/A / 110.18 ms / 109.87 ms | 2.9 MiB / N/A / 3.1 MiB / 3.1 MiB | 50 KiB / N/A / 53 KiB / 52 KiB |
| `07_string_inspect_tokens` | 99.48 ms ± 0.95 ms | N/A (not installed) | 314.05 ms ± 4.17 ms (**3.16x** / N/A) | 314.02 ms ± 9.06 ms (**3.16x** / N/A) | 178.99 ms / N/A / 113.78 ms / 119.28 ms | 2.8 MiB / N/A / 3.3 MiB / 3.4 MiB | 50 KiB / N/A / 54 KiB / 53 KiB |
| `08_sequential_sort_io` | 54.40 ms ± 12.94 ms | N/A (not installed) | 663.70 ms ± 15.85 ms (**12.20x** / N/A) | 667.41 ms ± 10.85 ms (**12.27x** / N/A) | 182.07 ms / N/A / 121.59 ms / 126.64 ms | 4.0 MiB / N/A / 4.5 MiB / 4.5 MiB | 50 KiB / N/A / 55 KiB / 54 KiB |
| **TOTAL / MAX-RSS / AVG-SIZE** | **1750.57 ms** | **N/A** | **3861.81 ms (2.21x / N/A)** | **3871.70 ms (2.21x / N/A)** | **1427.68 ms / N/A / 910.15 ms / 910.18 ms** | **4.0 MiB / N/A / 4.5 MiB / 4.5 MiB** | **50 KiB / N/A / 53 KiB / 52 KiB** |

<!-- BENCHMARK_TABLE_END -->

### Suite Workload Guide

| Workload | Primary Compiler / Runtime Subsystem Exercised |
| :--- | :--- |
| [`01_comp5_scalar_loop`](benchmarks/suite/bench_01_comp5_scalar_loop.cob) | `20,000,000`-step `PERFORM VARYING` native 64-bit binary (`PIC S9(18) COMP-5`) algebraic reduction (`opt_fastpath` `i64` SSA register lowering) |
| [`02_packed_comp3_financial`](benchmarks/suite/bench_02_packed_comp3_financial.cob) | `400,000` iterations of `PIC S9(13)V99 COMP-3` compound interest & tax calculation with `ROUNDED` and `ON SIZE ERROR` (`coblang-decimal` + `fuse_decimal`) |
| [`03_wide_31digit_decimal`](benchmarks/suite/bench_03_wide_31digit_decimal.cob) | `200,000` iterations of 31-digit (`PIC S9(23)V9(8) PACKED-DECIMAL`) exact `DIVIDE ... ROUNDED` and `COMPUTE` (`SignedInt256`) |
| [`04_perform_thru_cfg`](benchmarks/suite/bench_04_perform_thru_cfg.cob) | `500,000` dispatches across a 4-paragraph batch state machine (`PERFORM TX-VALIDATE THRU TX-COMMIT-EXIT` + `EVALUATE`, exercising `promote_perform`) |
| [`05_picture_move_editing`](benchmarks/suite/bench_05_picture_move_editing.cob) | `300,000` numeric-to-edited `MOVE` operations (`PIC $$$,$$$,$$9.99CR` and `PIC ZZZ,ZZZ,ZZ9.99-`) + reference-modification sign checks (`PictureProgram` VM) |
| [`06_table_search_subscript`](benchmarks/suite/bench_06_table_search_subscript.cob) | `150,000` indexed `OCCURS 64 TIMES INDEXED BY` updates, `FUNCTION MOD`, `SET`, and linear `SEARCH` lookups |
| [`07_string_inspect_tokens`](benchmarks/suite/bench_07_string_inspect_tokens.cob) | `200,000` batch fixed-record builds and tokenizations using `STRING`, `INSPECT TALLYING`, `INSPECT REPLACING`, and `UNSTRING` |
| [`08_sequential_sort_io`](benchmarks/suite/bench_08_sequential_sort_io.cob) | `25,000`-record `LINE SEQUENTIAL` generation, `SORT ... ON ASCENDING KEY ... USING ... GIVING`, and sorted verification scan (`coblang-fileio` + `coblang-sort`) |

---

## Architectural Comparison: `coblang` vs. `GnuCOBOL` (`cobc`) vs. `GCC COBOL` (`gcobol`)

| Dimension | `coblang` (MLIR 20/23 + LLVM 20/23) | `GnuCOBOL` (`cobc` + `libcob`) | `GCC COBOL` (`gcobol` + `libgcobol`) |
| :--- | :--- | :--- | :--- |
| **Compilation Pipeline** | COBOL -> HIR -> `cobol.*` MLIR -> `llvm.*` MLIR -> in-process LLVM `TargetMachine` `.o` + linker | COBOL -> generated `.c` translation unit -> external C compiler (`clang`/`gcc`) -> `libcob` | COBOL -> `cobol1` parser -> GCC GENERIC / GIMPLE SSA -> RTL -> `as` + `libgcobol` |
| **Memory-Safety TCB** | **Pure Safe Rust** across frontend, decimal/PIC/ISAM/SORT engines (`21/25` workspace crates `#![forbid(unsafe_code)]`) | 100% C (`cobc` parser/codegen + `libcob` + GMP/MPIR + BDB/VBISAM) | 100% C++ (`gcc/cobol` frontend + `libgcobol` runtime) |
| **Binary Scalar Arithmetic (`COMP-5`)** | Lowered directly to native `i64`/`i128` MLIR `arith.*` SSA registers (`opt_fastpath`), vectorizable and strength-reduced by LLVM | Emits direct C integer expressions where safe, with `cob_field` / GMP fallback on general `COMPUTE` | Lowered to GIMPLE integer/wide-int trees or `libgcobol` calls |
| **Exact Decimal (`COMP-3` / `PACKED-DECIMAL`)** | Zero-heap-allocation `SignedInt256` (76-digit intermediate) in `coblang-decimal` + MLIR `fuse_decimal` | `libcob` BCD / `mpz_t` (`libgmp`) heap-backed multiprecision routines | `libgcobol` `__int128` / software decimal routines |
| **Control-Flow (`PERFORM ... THRU`)** | `cfg_perform` + `promote_perform` promote non-overlapping ranges to direct MLIR `func.call` / structured CFG blocks | C `goto` + frame return-slot stack inside a monolithic C function | GENERIC label/goto continuation slots |
| **In-Process Object Generation** | Direct in-memory Mach-O/ELF `.o` emission via LLVM MC (no intermediate `.c` or `.s` subprocesses) | Spawns external C preprocessor, C compiler, assembler, and linker on every build | Spawns `cobol1`, `as`, `collect2`, and `ld` |

---

## Empirical Findings & Optimization Opportunities

### Where `coblang` Already Outperforms `GnuCOBOL 3.2.0`

1. **`35.9x` Faster Binary `COMPUTE` Loops (`01_comp5_scalar_loop`: `36.79 ms` vs. `1320.84 ms`, `0.03x`)**:
   - `GnuCOBOL` (`cobc -O2`) routes multi-term `COMPUTE` expressions over `PIC S9(18) COMP-5` through out-of-line `libcob` `cob_decimal` / `libgmp` multiprecision temporaries.
   - `coblang`'s `opt_fastpath` MLIR pass lowers `COMP-5` arithmetic directly into `i64` MLIR `arith.*` SSA registers, allowing LLVM's `Reassociate`, `InstCombine`, and `IndVarSimplify` passes to collapse `(WS-ITER * 31) + (WS-ITER * 17) - (WS-ITER * 7) + 101` into register-resident scalar instructions.
2. **`2.15x` Faster `PERFORM ... THRU` State-Machine Control Flow (`04_perform_thru_cfg`: `15.02 ms` vs. `32.28 ms`, `0.47x`)**:
   - `coblang`'s `promote_perform` pass promotes non-overlapping `PERFORM TX-VALIDATE THRU TX-COMMIT-EXIT` paragraph ranges into direct inlinable MLIR/LLVM CFG functions rather than dynamic continuation return-slot tables.
3. **`36%` Faster Warm Compilation Across `8/8` Workloads (`910 ms` vs. `1428 ms`, `0.64x`) & Compact `~52 KiB` Binaries**:
   - Emitting Mach-O/ELF relocatable `.o` objects directly in-memory via LLVM MC avoids spawning an external C compiler (`clang -O2`) per translation unit, while Peak RSS (`3.0–4.5 MiB`) and executable sizes (`51–55 KiB`, dynamically linked against `libcoblang_rt`) match `cobc` (`2.8–4.0 MiB`, `50 KiB`).

### Current Runtime Bottlenecks Targeted Next

1. **Out-of-Line `COMP-3` / `PACKED-DECIMAL` Descriptor Calls (`02`, `03`: `~9.7x`)**: Inline MLIR BCD-to-`i128` unpacking for `<= 18`-digit `COMP-3` items with constant `ROUNDED` scale factors will eliminate per-statement runtime descriptor FFI transitions.
2. **Dynamic Subscript & `FUNCTION MOD` Runtime Dispatch (`06`: `~29.8x`)**: Lowering `OCCURS ... INDEXED BY` offset calculations, `FUNCTION MOD` on `COMP-5` integers (`arith.remsi`), and linear `SEARCH` loops directly into MLIR `scf` / `cf` blocks will eliminate runtime intrinsic/descriptor calls inside inner table loops.
3. **Runtime `PictureProgram` VM & Unbuffered `LINE SEQUENTIAL` Record I/O (`05`: `4.3x`, `07`: `3.2x`, `08`: `12.2x`)**: Specializing common fixed `PICTURE` edit masks into inline byte emitters and increasing `BufReader`/`BufWriter` slab batching in `coblang-fileio` + `coblang-sort` will close the I/O and string-formatting gap.
