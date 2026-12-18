# Empirical Evaluation Methodology & Reproducible Artifact Guide (`EVALUATION_METHODOLOGY.md`)

This document defines the reproducible experimental protocol, metrics, ablation studies, TCB audits, and threats-to-validity analysis accompanying [`ARCHITECTURE.md`](ARCHITECTURE.md), [`FORMAL_SEMANTICS.md`](FORMAL_SEMANTICS.md), and [`BENCHMARKS.md`](BENCHMARKS.md) for systems-research evaluation and ACM/IEEE Artifact Evaluation packaging.

---

## 1. Benchmark Corpus & Clean-Room Provenance

`coblang` is evaluated against **2,586 deterministic conformance and torture tests** stored across **67 human-readable `.bundle` manifests** under `tests/`:

| Corpus | Upstream Source & Pinned Revision | SPDX License | Bundles | Test Cases | Primary Coverage Focus |
| :--- | :--- | :--- | ---: | ---: | :--- |
| **Canary & 10-Standard Suites** | In-tree harness & `COBOL-60`..`COBOL-2023` era suites (`tests/canary/`, `tests/standards/`) | `Apache-2.0 WITH LLVM-exception` | 11 | 52 | Harness execution & positive/negative era boundaries across all 10 standards |
| **NIST CCVS-85** | US DoD / NIST COBOL-85 Validation Suite (`newcob.val`, SHA-256 `e4513f26...`) | `NIST-PD` (Public Domain) | 13 | 435 | `NC`, `SM`, `IC`, `SQ`, `RL`, `IX`, `ST`, `IF`, `RW`, `SG`, `DB`, `OB`, `CM` |
| **GCC `gcobol`** | `gcc/testsuite/cobol.dg` (`6e0de8bd...`) | `GPL-3.0-or-later WITH GCC-exception-3.1` | 4 | 543 | ISO 2023 conformance, COBOLworx UAT (`group2`), `-O0`..`-Oz` torture, `libgcobol` |
| **`GnuCOBOL`** | `tests/testsuite.src/*.at` (`02294c68...`) | `GPL-3.0-or-later` | 39 | 1,556 | 17 negative/positive syntax suites, BCD/binary codecs, ISAM/file I/O, `SCREEN`, `REPORT`, `XML`/`JSON`, `CBL_*` ABI |
| **Total** | — | Clean-Room Out-of-Process Execution | **67** | **2,586** | **49 Orthogonal `FeatureTag` Dimensions** |

All external suites can be re-fetched and cryptographically SHA-256 / Git-blob-SHA-1 verified from upstream mirrors via `python scripts/fetch_upstream_tests.py` (`./scripts/fetch-upstream-tests.sh` on POSIX) across Windows PowerShell, Linux, and macOS without touching compiler source code (`tests/LICENSE_MANIFEST.md`).

---

## 2. Reproducible Experiments Mapped to Research Questions

### Experiment 1 (RQ1): Multi-Suite & Multi-Dialect Conformance Matrix
- **Metric**: Exact counts of `PASS`, `XFAIL`, `FAIL`, `XPASS`, and `SKIP` per suite (`canary`, `nist85`, `gcobol`, `gnucobol`), per NIST module (`NC`..`CM` across all 13 CCVS-85 modules, including internal `PASS`/`*FAIL*` subtest inspection counters), and across all 49 `FeatureTag` taxonomy slices (achieving **`2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL`** on native — `52/52` `canary`+`standards`, `435/435` `nist85`, `543/543` `gcobol`, `1,556/1,556` `gnucobol` — and **`2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL`** across all 5 WebAssembly targets under Wasmtime).
  - **Command (Native & WebAssembly `wasm32-wasip1`)**:
  ```bash
  cargo run --release -p coblang-test-runner --bin coblang-test -- summary --bundle-dir tests --output tests/expectations/SCOREBOARD.md --json tests/expectations/SCOREBOARD.json -j 8
  cargo run --release -p coblang-test-runner --bin coblang-test -- summary --target wasm32-wasip1 --wasm-runner wasmtime --bundle-dir tests --output tests/expectations/SCOREBOARD_WASM.md --json tests/expectations/SCOREBOARD_WASM.json -j 8
  ```
- **Differential Oracle Validation** (when optional external `cobc` or `gcobol` binaries are installed on an evaluation host):
  ```bash
  cargo run --release -p coblang-test-runner --bin coblang-test -- run --bundle-dir tests --oracle cobc -j 8
  ```

### Experiment 2 (RQ2): Generated Native & WebAssembly Code Performance, Binary Size, & MLIR Pass Ablation
- **Micro- & Kernel Benchmarks** (pure Apache-2.0 clean-room kernels for publication):
  1. `bench_comp5_loop`: Tight $10^8$-iteration `PERFORM VARYING` loop over `PIC S9(9) COMP-5` and `PIC S9(18) COMP-5`.
  2. `bench_packed_financial`: Compound interest & tax ledger kernel over `PIC S9(13)V99 COMP-3` with `ROUNDED MODE IS NEAREST-EVEN` and `ON SIZE ERROR`.
  3. `bench_38digit_exact`: Full 38-digit (`PIC S9(30)V9(8) PACKED-DECIMAL`) multiplication/division exercising `SignedInt256`.
  4. `bench_perform_thru_cfg`: 50-paragraph batch transaction control-flow graph exercising `PERFORM ... THRU` continuation slots vs promoted `func.call` (`promote_perform`).
  5. `bench_pic_editing`: Bulk `MOVE` formatting of $10^7$ numeric records into `PIC $$$,$$$,$$9.99CR` (`PictureProgram` VM + `const_fold_move`).
  6. `bench_isam_sort`: $10^6$-record `coblang-isam` primary/alternate-key load + random probe + external spill `coblang-sort`.
- **Ablation Configurations**:
  - `coblang -O0` (runtime descriptor baseline, fast-paths disabled)
  - `coblang -O2` with `opt_fastpath` (`i64`/`i128` inline arithmetic + `llvm.memcpy` + wide-word alphanumeric compares)
  - `coblang -O2` / `-O3` + Milestone `M21`–`M22` passes (`promote_perform` leaf helpers + `const_fold_move` + `fuse_decimal` loop-carried SSA hoisting + SWAR/SIMD BCD codecs)
  - Microarchitectural & Whole-Program Ablation: `-march=x86-64-v2` vs `-march=x86-64-v3` (`AVX2`, `BMI2`, `MOVBE`), `-flto=thin` Cross-Language ThinLTO, and 3-stage `llvm-profdata` PGO (`scripts/build_pgo.py`)
  - WebAssembly (`wasm32-wasip1` / Wasmtime) Ablation (`coblang-bench --platform wasm32-wasip1`):
    1. `coblang --target=wasm32-wasip1 -O2` executed under `wasmtime run` (Cranelift JIT baseline)
    2. `coblang --target=wasm32-wasip1 -O3 -msimd128 -mtail-call -flto=thin -fwasm-opt` executed under `wasmtime run` (JIT) **and** precompiled via `wasmtime compile` (`wasmtime run --allow-precompiled <workload>.cwasm` Cranelift AOT)
    3. `coblang --target=wasm32-wasip1 -Oz -flto -fwasm-opt` measuring dead-stripped raw `.wasm` and RFC 1952 gzip `.wasm.gz` byte sizes (`UniformFillBss` zero-tail storage splitting + `libcoblang_rt_lto.a` `--gc-sections`)
  - External baselines (black-box binary timing only): `cobc -x -O2` (`GnuCOBOL`) and `gcobol -O2` (`GCC`), verified for byte-for-byte `stdout` parity across all native and WebAssembly configurations.
- **Metrics**: Median wall-clock execution time via `hyperfine --shell=none` across native executables, `wasmtime run` JIT, and `wasmtime run --allow-precompiled` Cranelift `.cwasm` AOT (eliminating `cmd.exe` / `/bin/sh` spawn jitter across Windows MSVC, Linux, and macOS), Peak RSS / Windows Peak Working Set (`MiB`), dead-stripped raw `.wasm` and RFC 1952 gzip `.wasm.gz` binary sizes (`KiB`), and emitted native/WASM instruction counts (`llvm-objdump --disassemble` / `llvm-pdbutil` / `coblang-wasm`).

### Experiment 3 (RQ3): Compilation Throughput, Enterprise Stress (`--tier=enterprise`), & Memory Footprint
- **Protocol**: Measure cold and warm single-threaded compilation wall time (`-fsyntax-only`, `-c -O0`, `-c -O2` with `DecimalOutlineDigitThreshold` module-outlined `19..=37`-digit helpers, `-x -O2`) across small (`< 100` LOC), medium (`1,000` LOC NIST CCVS-85 modules), and enterprise (`coblang-bench run-suite --tier=enterprise`: `stress_01_250k_loc_copybook_batch` `>= 250,000`-LOC `COPY ... REPLACING` batch compilation, `stress_02_multiprocess_isam_wal` 4-process `OsRecordLockPort` + `WalJournal` ACID contention, and `stress_03_external_sort_spill` `4 MiB`-capped external k-way merge) workloads.

### Experiment 4 (RQ4): Memory-Safety & Trusted Computing Base (TCB) Audit
- **Metrics**:
  1. Proportion of workspace crates enforcing `#![forbid(unsafe_code)]` (`22 / 26` crates = `84.6%` of crates, including `100%` of `coblang-wasm`; `> 97%` of Rust LOC).
  2. Exact count and line-of-code volume of `unsafe` blocks across the 4 FFI boundary crates (`coblang-mlir-ffi`, `coblang-codegen`, `coblang-dynload`, `coblang-rt-abi`), verified automatically by `rg "unsafe\s*\{" crates/ src/ tools/`.
  3. Contrast with external C/C++ implementations where 100% of parser, optimizer, decimal runtime, and ISAM storage code executes in memory-unsafe C/C++.

### Experiment 5 (RQ5): Verification Gate & Parallel DAG Decomposition Analysis
- **Metrics**:
  - `python scripts/check_quality.py` (`./scripts/check-quality.sh`): executes all 7 quality gates identically on Linux (`ubuntu-latest`), macOS, and Windows MSVC (`windows-latest` `x86_64-pc-windows-msvc`), enforcing `covered == count` (`100.00%`) across functions, lines, and branches via `cargo +nightly llvm-cov --workspace --branch --json --summary-only`.
  - `python scripts/update-readme-shields.py --metric doc --verify-strict-100`: item-level documentation verification across files, modules, types/fields/variants, functions, and `# Arguments`.

---

## 3. Threats to Validity

1. **Construct Validity (Benchmark Representativeness)**: Conformance tests (`nist85`, `gcobol`, `gnucobol`) emphasize edge-case semantic compliance rather than multi-gigabyte batch throughput. Experiment 2 mitigates this by pairing conformance pass rates with dedicated macro-benchmarks over million-record `COMP-3`, `COMP-5`, `PICTURE`, `SORT`, and `ISAM` workloads.
2. **Internal Validity (Clean-Room ABI Fidelity)**: Deriving `libcob` and `libgcobol` ABI structures without inspecting GPLv3 source code risks subtle struct-layout mismatches when linking precompiled third-party C objects. We mitigate this via black-box companion C tests (`STEP_CC` in `used_binaries.bundle`, `run_extensions.bundle`, and `libgcobol.bundle`) and explicit `#[repr(C)]` layout assertions.
3. **External Validity (Host, Big-Endian, & WebAssembly Target Portability)**: Measurements, cross-compilation object/DWARF tests, and CI gates span 11 native architectures/ABIs (`x86_64` & `aarch64` across Linux/macOS/Windows MSVC `Llp64`/`Lp64`, big-endian `s390x` & `powerpc64`, little-endian `powerpc64le` & `riscv64gc`, and 32-bit `Ilp32` `i686` & `armv7`) plus 5 WebAssembly targets (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`), backed by pure-Rust `CodepageId` SBCS/MBCS transcoding (`EBCDIC` `IBM037`..`IBM1140`, `Shift_JIS`, `EUC-JP`, `GB18030`), DTD/XSD `XML PARSE VALIDATING`, binary `terminfo` + SGR-1006 mouse `SCREEN`, and 6-distro `packaging/` manifests.
