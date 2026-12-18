# `coblang` Compiler & Clean-Room Runtime Architecture

`coblang` is a memory-safe, multi-dialect **COBOL -> MLIR 20 / MLIR 23 -> LLVM 20 / LLVM 23** native & WebAssembly compiler and **100% clean-room pure-Rust runtime** (`libcoblang_rt` / `coblang_rt.dll` / `coblang_rt.wasm`) licensed under `Apache-2.0 WITH LLVM-exception`. It is engineered to compile all ten formal COBOL standards (**COBOL-60** through **COBOL-2023**) alongside IBM Enterprise, Micro Focus, GnuCOBOL, ACUCOBOL-GT, BS2000, and X/Open dialects directly to native object files (`.o`/`.obj`), shared modules (`.so`/`.dylib`/`.dll`), standalone executables (`.exe`) across **`x86_64`, `aarch64`, big-endian `s390x`, `powerpc64le`/`powerpc64`, `riscv64gc`, `i686`, and `armv7`**, and five WebAssembly targets (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`) while maintaining thread-safe binary C-ABI compatibility with both `libcob` (`GnuCOBOL`) and `libgcobol` (`GCC COBOL`) companion ecosystems.

---

## 1. Architectural Design Principles

1. **Domain-Specific MLIR Lowering Over C Transpilation or Low-Level AST Codegen**:
   Unlike `GnuCOBOL` (`cobc`), which transpiles COBOL into C source code, or GCC `gcobol`, which lowers directly from parser actions into low-level `GENERIC` trees, `coblang` introduces two explicit, strongly-typed intermediate representations:
   - **`coblang-hir`**: A symbol-resolved, storage-layout-solved, desugared High-Level IR (`HirModule`).
   - **`cobol.*` MLIR 20/23 Dialect (`coblang-mlir`)**: A domain-specific MLIR dialect preserving high-level COBOL storage views (`cobol.field_view`, `cobol.subscript`, `cobol.refmod`), fixed-point arithmetic (`cobol.arith`, `cobol.div_rem`), data movement (`cobol.move`, `cobol.init`), and non-structured paragraph control flow (`cobol.perform_range`, `cobol.alter`) prior to progressive lowering into `scf`, `arith`, `cf`, `func`, and `llvm` dialects across both MLIR 20 and MLIR 23.
2. **Pervasive Memory Safety & Minimal Trusted Computing Base (TCB)**:
   Out of **26 active workspace crates**, **22 crates enforce `#![forbid(unsafe_code)]`**, including the entire lexer, parser, preprocessor, semantic analyzer, MLIR dialect builders (`coblang-mlir`), MSVC SDK & native/WASM linker drivers (`msvc_sdk.rs`, `linker.rs`, `wasm_linker.rs`, `wasm_opt.rs`), WebAssembly binary validator/WIT/TypeScript/Component SDK (`coblang-wasm`), 256-bit decimal engine, `PICTURE` bytecode VM, file I/O + `MemoryVfs`, B+Tree ISAM engine, sort/merge engine, report writer, TUI screen engine, XML/JSON processors, test runner, and benchmark runner. `unsafe` is confined to **4 thin, audited FFI boundary crates** (`coblang-mlir-ffi`, `coblang-codegen`, `coblang-dynload`, `coblang-rt-abi`) under `unsafe_code = "deny"` and `undocumented_unsafe_blocks = "deny"`.
3. **Compile-Time Typestate & Invariant-Preserving Domain Types**:
   Raw primitive obsession (`usize`, `u32`, `&str`, `bool` flags) is forbidden across module boundaries (`fn_params_excessive_bools = "deny"`). Domain bounds (`LevelNumber`, `DigitCount`, `ScaleFactor`, `LineNumber`, `FileStatusCode`) are validated once at smart-constructor boundaries, and compilation stages (`VerifiedCobolMlirModule<'ctx>` -> `LoweredLlvmMlirModule<'ctx>` -> `OwnedLlvmModule`) are distinct Rust typestates.
4. **Total Functions & Unified Error Algebra**:
   `unwrap_used = "forbid"`, `expect_used = "forbid"`, `panic = "deny"`, and `indexing_slicing = "deny"` are enforced across all library, binary, and `#[test]` targets. Every fallible operation returns `coblang_common::Result<T>` backed by a single workspace-wide `CoblangError` enum (`derive_more::{Display, Error, From}`).
5. **Strict GPLv3 Clean-Room Isolation**:
   All compiler and runtime logic is implemented from ISO/IEC 1989:2023 specifications, public C-ABI documentation, and black-box behavioral test manifests (`tests/LICENSE_MANIFEST.md`). External test suites (`tests/ported/`) are consumed strictly out-of-process as passive `.bundle` inputs by `coblang-test`.

---

## 2. End-to-End Compilation & Execution Pipeline

```text
  COBOL Source (.cob / .cbl) + Copybooks (.cpy) + Dialect Profile (.conf)
                                    │
                                    ▼
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ 1. coblang-diag + coblang-pp (Codepages, Format & Two-Phase Text Engine)│
 │  • SBCS/MBCS CodepageId transcoding + Fixed / Free / Auto >>SOURCE mode │
 │  • Phase 1: COPY ... REPLACING (LEADING/TRAILING/pseudo-text ==...==)   │
 │  • Phase 2: REPLACE / CDF (>>DEFINE, >>IF) + EXEC SQL & EXEC CICS hooks │
 │  • Emits PpToken stream + ExpansionId provenance chain + -E / -t / -T   │
 └──────────────────────────────────┬──────────────────────────────────────┘
                                    │
                                    ▼
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ 2. coblang-syntax (Context-Sensitive Lexer & 4-Division Pratt Parser)   │
 │  • LexerMode::{Normal, Picture, IdCommentParagraph} period disambig.    │
 │  • 10-standard & vendor reserved words + string/HP-octal literal codecs │
 │  • Resilient recursive-descent + abbreviated relation Pratt parser      │
 └──────────────────────────────────┬──────────────────────────────────────┘
                                    │
                                    ▼
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ 3. coblang-sema -> coblang-hir (Era Validation, Layout & HIR Lowering)  │
 │  • COBOL-60..COBOL-2023 StandardEra checks & GLOBAL/COMMON nested scopes│
 │  • PICTURE -> PicEditOp VM + byte-exact 01..49/66/77/78/88/LIKE/ODO     │
 │  • ILP32/LP64/LLP64 & big/little-endian layout -> canonical HirModule   │
 └──────────────────────────────────┬──────────────────────────────────────┘
                                    │
                                    ▼
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ 4. coblang-mlir (Custom `cobol.*` MLIR 20/23 Dialect & Lowering Passes) │
 │  • HIR -> VerifiedCobolMlirModule<'ctx> (strict custom op verifier)     │
 │  • fast_decimal (-O1/-O2 outlining, i64/i128/i256, simd128) & fastpath  │
 │  • cfg_perform & promote_perform (THRU/+tail-call) + UniformFillBss     │
 │  • PassManager (-O0..-Oz) -> LoweredLlvmMlirModule<'ctx>                │
 └──────────────────────────────────┬──────────────────────────────────────┘
                                    │
                                    ▼
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ 5. coblang-codegen & coblang-wasm (LLVM 20/23, DWARF, Native & WASM)    │
 │  • Multi-arch (x86_64/aarch64/s390x/ppc64/riscv64/i686/armv7) + 5 WASM  │
 │  • DebugTypeTree DWARF v4/v5 & CodeView/PDB + ASan/UBSan + ThinLTO/PGO  │
 │  • Native (cc/lld-link) & WASM (wasm-ld --stack-first, wasm-opt, .wit)  │
 └──────────────────────────────────┬──────────────────────────────────────┘
                                    │
                                    ▼
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ 6. Pure-Rust Runtime & C-ABI (libcoblang_rt / coblang_rt.{dll,wasm})    │
 │  • Safe Core: coblang-{decimal, pic, rt-core, wasm, intrinsics, fileio, │
 │               isam (+COBLWAL1), sort, report, screen, xml-json (+XSD)}  │
 │  • Audited FFI: coblang-dynload (dlopen / LoadLibraryExW / WASM table)  │
 │                 + coblang-rt-abi (fcntl/LockFileEx, cob_*, CBL_*, __gg*)│
 └─────────────────────────────────────────────────────────────────────────┘
```

---

## 3. Workspace Crate Topology & Safety Classification

| Crate | Path | Safety Policy | Layer & Primary Responsibility | Status |
| :--- | :--- | :--- | :--- | :--- |
| `coblang-common` | `.` (`src/`) | `forbid(unsafe_code)` | Arena IDs (`ids.rs`), `SourceSpan` (`span.rs`), validated bounds (`bounds.rs`), multi-arch target triples, `CoblangError`, bundle manifest schema | Active |
| `coblang-diag` | `crates/coblang-diag` | `forbid(unsafe_code)` | Case-folding `SymbolInterner`, `SourceMap` expansion unwinding, `WarningPolicy`, `DiagnosticSink`, 17-dialect `.conf` loader (`StandardEraProfile` `COBOL-60`–`COBOL-2023`), & SBCS/MBCS `codepage.rs` | Active |
| `coblang-pp` | `crates/coblang-pp` | `forbid(unsafe_code)` | Fixed/Free/Auto scanner, literal continuations, `COPY ... REPLACING`, `REPLACE`, target-endian/ISA ISO CDF (`>>IF`, `>>DEFINE`, `>>TURN`), `EXEC SQL`/`EXEC CICS` (`exec_block.rs`), `-t`/`-T` listings | Active |
| `coblang-syntax` | `crates/coblang-syntax` | `forbid(unsafe_code)` | Multi-mode lexer (`LexerMode::Picture`, HP octal literals), typed 4-division AST (`Program`, `Function`, `Class`, `Interface`, `FileLockBatchHint`), resilient recursive-descent & Pratt parser | Active |
| `coblang-hir` | `crates/coblang-hir` | `forbid(unsafe_code)` | Canonical `HirModule`, `HirType` (28 usages), `HirXmlValidationSource`, `HirPlace` (static offset + ODO strides + refmod), `HirStmt`, `HirExpr` | Active |
| `coblang-sema` | `crates/coblang-sema` | `forbid(unsafe_code)` | Lexical/nested `SymbolTable` (`GLOBAL`/`COMMON`), 10-standard era validation, `PicEditOp` compiler, byte-exact `REDEFINES`/`RENAMES`/`LIKE`/`ODO` layout solver, category typechecker, HIR lowerer | Active |
| `coblang-mlir-ffi` | `crates/coblang-mlir-ffi` | **Audited `deny`** | Dual-version LLVM 20/23 & MLIR 20/23 C-API bindings, multi-target (`x86_64`/`aarch64`/`s390x`/`ppc64`/`riscv64`/`i686`/`armv7`/`wasm`) registration, DWARF struct/union builders, safe `Context`/IR wrappers | Active |
| `coblang-mlir` | `crates/coblang-mlir` | `forbid(unsafe_code)` | Safe `cobol.*` MLIR 20/23 dialect ops, custom IR verifier, `fast_decimal` (`-O1`/`-O2` outlined `19..=37`-digit helpers, `i64`/`i128`/`i256` + `simd128`), `opt_fastpath` (big-endian `BINARY`), `cfg_perform`/`promote_perform` (`THRU` + `+tail-call`), `.bss` `UniformFillBss`, `llvm` lowering | Active |
| `coblang-codegen` | `crates/coblang-codegen` | **Audited `deny`** | RAII `OwnedLlvmModule`, LLVM 20/23 `TargetMachine` `.ll`/`.s`/`.o`/`.obj`/ThinLTO, hierarchical `DebugTypeTree` DWARF v4/v5 & CodeView/PDB `-g`, `-fsanitize=address,undefined`, safe `msvc_sdk.rs`, `linker.rs`, `wasm_linker.rs`, & `wasm_opt.rs` | Active |
| `coblang-decimal` | `crates/coblang-decimal` | `forbid(unsafe_code)` | Stack-allocated `SignedInt256` (76-digit intermediate), `FixedDecimal`, 8 ISO 2023 `RoundingMode`s, endian-aware Zoned/Packed/Binary/Float/BID128 codecs | Active |
| `coblang-pic` | `crates/coblang-pic` | `forbid(unsafe_code)` | `PictureProgram` VM (numeric/alpha edit & de-edit), WASM-accelerated `FastNumericEditTemplate`, category `MOVE` matrix, `INITIALIZE`, `STRING`, `UNSTRING`, `INSPECT` | Active |
| `coblang-rt-core` | `crates/coblang-rt-core` | `forbid(unsafe_code)` | Process/thread runtime state, field descriptor codecs, `DISPLAY`/`ACCEPT` environment/date/args, heap registry, `EC-*` exceptions | Active |
| `coblang-wasm` | `crates/coblang-wasm` | `forbid(unsafe_code)` | Pure-Rust WASM Core/Component binary validator & section profiler, COBOL `LINKAGE` -> `.wit` synthesis, ESM `.mjs`/`.d.ts` bindgen, WASI P2 component packager, self-hosted WASM frontend SDK | Active |
| `coblang-dynload` | `crates/coblang-dynload` | **Audited `deny`** | Thread-safe POSIX `dlopen`/`dlsym`, Win32 `LoadLibraryExW`, & WASM `__indirect_function_table` loader, `ConPTY`/POSIX PTY, `JobObject`/PGID sandbox, `CANCEL` lifecycle | Active |
| `coblang-rt-abi` | `crates/coblang-rt-abi` | **Audited `deny`** | `#[repr(C)]` `libcoblang_rt` / `coblang_rt.{dll,wasm}` exporting `coblang_rt_*`, `fcntl`/`LockFileEx` `OsByteRangeLockAdapter`, `WalJournal` `COMMIT`/`ROLLBACK`, foreign-thread `libcob.h` `cob_*`, `CBL_*`/`C$*`, EXTFH, `libgcobol` `__gg__*`, & `wasm_host_abi.rs` | Active |
| `coblang-intrinsics` | `crates/coblang-intrinsics` | `forbid(unsafe_code)` | All ~120 ISO 2023 / GnuCOBOL / `gcobol` math, financial, statistical, Lilian/ISO-8601 datetime, string, & CCSID `DISPLAY-OF`/`NATIONAL-OF` Unicode intrinsics | Active |
| `coblang-fileio` | `crates/coblang-fileio` | `forbid(unsafe_code)` | `DD_*` path resolution, `FileStatusCode` state machine, cross-process `OsRecordLockPort` `FileLockRegistry`, `SEQUENTIAL`, `LINAGE`, `LINE SEQUENTIAL`, `RELATIVE`, and in-memory `MemoryVfs` file engines | Active |
| `coblang-isam` | `crates/coblang-isam` | `forbid(unsafe_code)` | Pure-Rust 4096-byte CRC32 paged Order-$B$ B+Tree `INDEXED` engine with `WalJournal` (`COBLWAL1`) ACID undo log, `tx_generation` cache invalidation, `BULK-ADDITION`, & WASI page coalescing | Active |
| `coblang-sort` | `crates/coblang-sort` | `forbid(unsafe_code)` | Multi-key algebraic/collating `SortComparator` and bounded-memory k-way external spill-merge `SortSession` | Active |
| `coblang-report` | `crates/coblang-report` | `forbid(unsafe_code)` | Declarative `REPORT SECTION` (`RD`) page-zone layout, hierarchical control breaks, `SUM ... RESET ON`, `GROUP INDICATE` | Active |
| `coblang-screen` | `crates/coblang-screen` | `forbid(unsafe_code)` | `SCREEN SECTION` field model, binary `terminfo.rs` capability lookup, SGR-1006/X10 mouse decoder, combined `COLOR` attributes, `AnsiVt100Backend`, and deterministic 24x80 `VirtualGridBackend` | Active |
| `coblang-xml-json` | `crates/coblang-xml-json` | `forbid(unsafe_code)` | Streaming event-driven `XML PARSE` (with pure-Rust DTD/XSD `VALIDATING` & `WITH ENCODING`), `XML GENERATE`, `JSON PARSE`, and `JSON GENERATE` | Active |
| `coblang-scaffold-driver` | `tools/scaffold-driver` | `forbid(unsafe_code)` | Multi-personality CLI drivers (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`) orchestrating native & WebAssembly pipeline stages | Active |
| `coblang-test-importer` | `tools/test-importer` | `forbid(unsafe_code)` | Clean-room parsers converting NIST CCVS-85 (`newcob.val`), GnuCOBOL (`.at`), and GCC (`cobol.dg` `dg-xfail-run-if` / `dg-shouldfail`) into `.bundle` manifests | Active |
| `coblang-test-runner` | `tools/test-runner` | `forbid(unsafe_code)` | Parallel `coblang-test` execution engine (`--target` / `--wasm-runner wasmtime`), GCC/cobc diagnostic matcher, capability detector (`iconv:ibm1140`), and `baseline.toml` / `baseline-wasm32-wasip1.toml` ratchets | Active |
| `coblang-bench-runner` | `tools/bench-runner` | `forbid(unsafe_code)` | Differential `hyperfine --shell=none` benchmark & `--tier=enterprise` stress runner (`coblang-bench`) for native & WebAssembly (Wasmtime JIT / `.cwasm` AOT & `.wasm`/`.wasm.gz` size telemetry) | Active |

---

## 4. Key Compiler & Runtime Subsystems

### 4.1 Provenance-Preserving Two-Phase Preprocessing (`coblang-diag` & `coblang-pp`)
COBOL's Source Text Manipulation facility mandates two distinct rewrite phases with column-sensitive margin rules:
1. **Reference-Format Normalization (`format.rs`)**: Expands tabs against configurable `TabWidth` while maintaining an exact inverse map to raw `ByteOffset`s in `SourceFile`. Handles Fixed-format sequence numbers (cols 1–6), indicator column 7 (`*`, `/`, `D`, `-`), Area A (8–11), Area B (12–72), Free-format (`*>`), and mid-file `>>SOURCE FORMAT IS FREE|FIXED` switching.
2. **Phase 1 (`copy.rs`, `pseudo_text.rs`, & `codepage.rs`)**: Transcodes input sources from any `CodepageId` (`IBM037`..`IBM1140` EBCDIC, `ISO-8859-1/2/15`, `CP437/850/858`, `Windows-1252`, `Shift_JIS`/`CP932`, `EUC-JP`, `GB18030`, `UTF-16LE/BE`, `UTF-32LE/BE`), resolves `COPY name [IN/OF lib] [REPLACING ...]` recursively, and performs token-level ANSI-85 pseudo-text (`==...==`) and COBOL-2002 `LEADING` / `TRAILING` substitution.
3. **Phase 2 (`replace.rs`, `cdf.rs`, & `exec_block.rs`)**: Evaluates target-endian/ISA CDF symbols (`BIG-ENDIAN`/`LITTLE-ENDIAN`, `P32`/`P64`, `S390X`, `PPC64`, `RISCV64`, `WASM`) in `>>DEFINE`, `>>IF`/`>>ELIF`/`>>ELSE`, `>>EVALUATE`, and `>>TURN`, expands stacked `REPLACE [ALSO] ...` tables, and lowers embedded `EXEC SQL ... END-EXEC` (`-fexec-sql=ocsql|gixsql|external:<prog>`) and `EXEC CICS ... END-EXEC` (`-fexec-cics=dfhei1|external:<prog>`) into clean-room `SQLCA` records and `CALL` statements with `ExpansionId` links in `SourceMap` so diagnostics and DWARF `-g` line tables point directly to the original `.sqb`/`.cbl` line.

### 4.2 Context-Sensitive Lexing, `PICTURE` Bytecode, & Storage Layout (`coblang-syntax` & `coblang-sema`)
- **Period Disambiguation (`lexer.rs`)**: In COBOL, `.` inside `PIC S9(4).99.` is both an insertion character and a clause terminator. Triggering `LexerMode::Picture` immediately after `PIC` / `PICTURE [IS]` consumes the picture specification greedily while preserving a trailing separator `.` as `TokenKind::Period`.
- **Abbreviated Combined Relation Conditions (`expr_cond.rs`)**: ANSI-85 expressions such as `IF A = B OR C AND NOT > D` distribute the implied subject (`A`) and implied relational operator (`=`) across logical connectives while respecting `NOT` ambiguity rules (distinguishing `NOT > D` relational negation from `NOT (cond)` boolean negation).
- **Zero-Copy Aliasing & Dynamic `ODO` (`layout.rs`)**: `REDEFINES` and `66 RENAMES THRU` are solved statically into byte-offset views over their root `01` record allocation, eliminating data copying. Variable-length `OCCURS min TO max TIMES DEPENDING ON odo` groups record static prefix offsets paired with dynamic runtime stride expressions in `HirPlace`.

### 4.3 Custom `cobol.*` MLIR Dialect, Fast-Path Specialization, & `PERFORM` CFG Lowering (`coblang-mlir`)
- **Dual-Path Arithmetic & `MOVE` Specialization (`opt_fastpath.rs`)**:
  - Fixed-length alphanumeric `MOVE`s with static lengths lower directly to `llvm.memcpy` and `llvm.memset` padding.
  - Arithmetic on `COMP-5`, `BINARY`, and fixed-scale `PACKED-DECIMAL` / signed `ZonedDisplay` items with $\le 37$ decimal digits lowers to `i64`/`i128`/`i256` SSA operations (`arith.addi`, `arith.subi`, `arith.muli`, `arith.divsi`, suppressing `bswap` on big-endian `s390x`/`powerpc64` `USAGE BINARY`). Under `DecimalOutlineDigitThreshold`, `-O1`/`-O2`/`-Os`/`-Oz` deduplicate and outline `19..=37`-digit BCD/Zoned pack/unpack and `div_rem_pow10_rounded` helpers once per MLIR module (`< 165 ms` warm compile time) while `-O3` inlines loop-unrolled arithmetic directly into hot basic blocks.
- **Non-Structured `PERFORM ... THRU` & `ALTER` CFG (`cfg_perform.rs`)**:
  COBOL paragraphs execute sequentially by fallthrough when not intercepted by an active `PERFORM p1 THRU p2` range end, while `ALTER p1 TO PROCEED TO p2` dynamically mutates unconditional `GO TO` paragraphs at runtime. `cfg_perform.rs` lowers each paragraph as a basic-block subgraph ending in an epilogue dispatcher driven by zero-heap-allocation `PerformContinuationSlot` state variables (augmented by a bounded `PerformStack` under `PerformReturnStyle::IsoStack` for recursive/overlapping ranges).

### 4.4 Multi-Architecture Codegen, PE/COFF & Windows MSVC, Hierarchical DWARF/CodeView, & ThinLTO/PGO
- **Data-Model & Endianness Parameterization (`TargetDataModel`, `TargetEndianness`)**: `DialectConfig` and `coblang-sema` parameterize pointer widths (`4` bytes on `ILP32` `i686`/`armv7`/`wasm32-*`, `8` bytes on `LP64`/`LLP64` `x86_64`/`aarch64`/`s390x`/`powerpc64`/`powerpc64le`/`riscv64gc`/`wasm64`), C-interoperability integer widths (`SIGNED-LONG` / `UNSIGNED-LONG` = `4` bytes on `ILP32`/`LLP64`, `8` bytes on Unix `LP64`), and native big-endian `USAGE BINARY` layout on `s390x` and `powerpc64`.
- **PE/COFF Visibility, Unwind, & `__chkstk` Elimination**:
  - `coblang-codegen` annotates exported COBOL entrypoints (`__coblang_prog_*`, `__coblang_thunk_*`, `__coblang_cancel_*`, C-ABI aliases) with `LLVMDLLExportStorageClass` (`dllexport`) on both `-m` `.dll`s and `-x` `.exe`s so `cob_resolve` locates in-executable subprograms via the PE Export Address Table.
  - External runtime symbols (`coblang_rt_*`, `cob_*`, `CBL_*`, `EXTFH`, `__gg__*`) carry `LLVMDLLImportStorageClass` (`dllimport`) under `RuntimeLinkStrategy::DynamicRuntime`, eliminating linker import jump-thunks, while internal helpers/constants receive `dso_local` + `LLVMComdatSelectionKindAny` for `/OPT:ICF` constant folding.
  - Every defined COFF function carries LLVM's `uwtable` attribute for `.pdata`/`.xdata` SEH unwind tables; `lower_to_llvm.rs` hoists all static `arith.constant` and `llvm.alloca` ops into the function entry block to eliminate dynamic `__chkstk` probes, and `promote_perform` marks loop-free inline-SSA helpers `willreturn` for Win64 leaf-function codegen.
- **Hierarchical COBOL DWARF v4/v5, `CodeView` / PDB, Sanitizers, & Pretty-Printers (`debug_info.rs`, `scripts/coblang_gdb.py`, `scripts/coblang_lldb.py`)**:
  - `DebugTypeTree` lowers `HirProgram::data_items` into nested `DW_TAG_structure_type` `01..49` records, `DW_TAG_union_type` `REDEFINES`/`66 RENAMES` views, 1-based `DISubrange` `OCCURS` arrays (with dynamic `ODO` upper-bound links), scaled decimal typedefs (`__cobol_comp3_*`, `__cobol_comp6_*`, `__cobol_zoned_*`), and level-88 condition attachments across `-gdwarf-4`, `-gdwarf-5`, and Windows `CodeView` `.pdb`, paired with clean-room `coblang_gdb.py` (`cobol-print`, `cobol-88`) and `coblang_lldb.py` pretty-printers and `-fsanitize=address,undefined` (`SanitizerSet`) instrumentation.
- **Win32 Runtime, `ConPTY`, & `JobObject` Isolation (`coblang-dynload` & `coblang-rt-abi`)**:
  - `coblang-dynload` wraps `LoadLibraryExW(..., LOAD_WITH_ALTERED_SEARCH_PATH)`, `GetProcAddress`, `FreeLibrary` (unlocking NTFS files on `CANCEL`), `K32EnumProcessModules`, Windows 10/11 `ConPTY` (`CreatePseudoConsole`), and Win32 `JobObject` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) behind safe traits so `test-runner` and `bench-runner` remain 100% `#![forbid(unsafe_code)]`.
  - `coblang-rt-abi` binds MSVC Universal CRT (`_errno`, `__acrt_iob_func`, `_tzset`, `_open_osfhandle`, `_lseeki64`), `VirtualQuery` fault-free memory probing (`m13_abi.rs`), Win32 Console VT100/raw-input modes (`screen_abi.rs`), and `alloc_zeroed` demand-zero virtual page allocation, while `coblang-fileio`/`isam`/`sort` pass NTFS `FILE_FLAG_SEQUENTIAL_SCAN`, `FILE_FLAG_RANDOM_ACCESS`, and `FILE_FLAG_TEMPORARY` cache hints.
- **SWAR/SIMD Decimal, Loop Hoisting, ThinLTO, & PGO**:
  - `fast_decimal.rs` and `fuse_decimal.rs` lower BCD/Zoned pack/unpack via log-depth base-100/base-10000 tree reductions and hoist non-aliased `COMP-3`/`ZonedDecimal` loop accumulators into SSA-promotable entry `alloca`s across `PERFORM` loops; fixed alphanumeric comparisons lower inline to wide word integer compares (`bswap` on little-endian targets, native word order on big-endian `s390x`/`powerpc64`).
  - `-flto=thin` emits ThinLTO bitcode objects (`LLVMWriteBitcodeToMemoryBuffer`) linked via `lld-link` / `ld.lld` for cross-language inlining, and `scripts/build_pgo.py` drives 3-stage `llvm-profdata` Profile-Guided Optimization across Linux, macOS, and Windows MSVC.

### 4.5 Cross-Process `ISAM` Record Locking, `WalJournal` ACID Transactions, `XML VALIDATING`, & `terminfo`/Mouse `SCREEN`
- **Cross-Thread & Cross-Process Byte-Range Locking (`FileLockRegistry`, `OsRecordLockPort`)**: `FileLockRegistry` (`Arc<Mutex<...>>`) coordinates intra-process and cross-process record locks (`status "51"`) via `OsByteRangeLockAdapter` (POSIX `fcntl(F_OFD_SETLK/F_SETLK)` and Win32 `LockFileEx`, plus `WITH MASS-UPDATE`, `WITH BULK-ADDITION`, and `WITH LOCK ON MULTIPLE RECORDS`).
- **Page-Level `COBLWAL1` Undo Journaling (`WalJournal`)**: `coblang-isam/src/wal.rs` (`#![forbid(unsafe_code)]`) implements 4096-byte CRC32 page-level undo journaling (`O(dirty_pages)` `COMMIT`/`ROLLBACK` and automatic crash recovery) paired with `tx_generation` (`WalGeneration`) cross-process `CleanPageLruCache` invalidation, adaptive `CleanPagePoolCapacity`, and WASI dirty-page write-back coalescing.
- **Schema-Validating `XML PARSE` & Extended Terminal `SCREEN` (`xml_validate.rs`, `terminfo.rs`)**: `coblang-xml-json/src/xml_validate.rs` validates streaming `XML PARSE ... VALIDATING` sessions against W3C XSD and DTD schemas (`WITH ENCODING` CCSID transcoding), while `coblang-screen/src/terminfo.rs` parses System V / ncurses extended binary `terminfo` (`0x011A` / `0x021E`) capability databases and SGR-1006/X10 mouse packets (`COB_MOUSE_FLAGS`).

### 4.6 Monotonic Ratchet Verification Architecture (`coblang-test`)
All 2,586 conformance tests across 67 `.bundle` archives (`canary`, 10 `standards/cobol60..cobol2023`, 13 `nist85` modules `NC`..`CM`, `gcobol`, `gnucobol`) execute continuously on every commit across native targets (`tests/expectations/baseline.toml`: **`2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL`**, including `435/435` NIST CCVS-85 and `543/543` `gcobol`) and all 5 WebAssembly targets (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`: **`2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL`**):
- Unimplemented compiler constructs return `CoblangError::UnimplementedFeature`, which maps deterministically to process exit code `78` (`CobolExitCode::UNIMPLEMENTED`) and harness outcome `XFAIL`.
- Passing `--ratchet` to `coblang-test` enforces strict monotonicity: any `PASS -> FAIL` or `PASS -> XFAIL` regression fails CI immediately, while newly implemented features (`XFAIL -> PASS`, reported as `XPASS`) atomically advance `baseline.toml` / `baseline-wasm32-wasip1.toml` and `SCOREBOARD.md` / `SCOREBOARD_WASM.md`.

### 4.7 WebAssembly Compilation, Optimization, Component Model, & `MemoryVfs` Architecture
`coblang` compiles COBOL directly to five WebAssembly target triples — `wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, and `wasm64-unknown-unknown` — without C transpilation or Emscripten:
- **`ILP32` vs `WASM64` Data Model & Fixed-Width Runtime C-ABI**:
  - `TargetDataModel::Ilp32` (`wasm32-*`) sizes `USAGE POINTER`, `PROGRAM-POINTER`, `USAGE INDEX`, `SIGNED-LONG`, and `UNSIGNED-LONG` at `4` bytes (`PointerByteWidth::Bytes4`), while `wasm64-unknown-unknown` (`Memory64`) uses `8`-byte `Lp64` pointers (`PointerByteWidth::Bytes8`). Target-aware CDF evaluation sets `P32=1`, `WASM=1`, and `WASI=1` (with `P64` unset) on `wasm32-*`.
  - All internal `coblang_rt_*` FFI boundaries use explicit target-independent `u64`/`i64` lengths/offsets and `(lo: u64, hi: i64)` split-integer pairs for 128-bit decimals, eliminating `usize` truncation or WebAssembly `call_indirect` signature traps (`unreachable` on arity/valtype mismatch!).
- **`__indirect_function_table` Thunk Safety & Static `@llvm.global_ctors` Registration**:
  - Because WebAssembly traps on any `call_indirect` signature mismatch, every dynamic `CALL`, `CBL_*` / `C$*` system routine, and OO `INVOKE` target dispatches through a uniform `CobolThunkFn` (`extern "C" fn(i32, *const u64) -> i64`) validated to hold a non-zero `__indirect_function_table` slot (`addr >= 1`).
  - Compiled WebAssembly units register their entrypoints via `@llvm.global_ctors` (`__wasm_call_ctors`) plus idempotent `cob_init` guards so multi-program `.wasm` binaries resolve dynamic `CALL WS-PROG-NAME` in-memory with zero `dlopen` dependency.
- **`--stack-first` Linear Memory Layout & `.bss` Zero-Tail `WORKING-STORAGE` Splitting**:
  - `WasmLinkerSpec` (`crates/coblang-codegen/src/wasm_linker.rs`) always passes `--stack-first` to `wasm-ld` (with configurable `--wasm-stack-size`, default `8 MiB`), placing the downward-growing shadow stack at address `0` so stack overflow traps deterministically at page `0` instead of silently corrupting `WORKING-STORAGE` or `ISAM` page buffers!
  - `RootInitStrategy::UniformFillBss` (`MIN_UNIFORM_FILL_BSS_BYTES = 1_024` bytes via `promote_uniform_static_images_to_bss`, plus `> 64 KiB` direct roots via `try_classify_large_uniform_root_fill`) lowers uniform space/zero-initialized `WORKING-STORAGE` tables (e.g. `01 TBL PIC X(80) OCCURS 50000 VALUE SPACES`) to `.bss` `zeroinitializer` globals populated once via `@__coblang_wasm_init_storage` (`llvm.intr.memset` -> WASM `memory.fill` under `+bulk-memory`), shrinking multi-megabyte `.wasm` data segments to a few bytes.
- **`simd128` BCD/PIC Vectorization, `i64`-First `FastDecimal`, `+tail-call`, & Cross-Language ThinLTO + `wasm-opt`**:
  - `FastDecimal` keeps `<= 18`-digit intermediates in native WASM `i64` locals and lowers `19..=37`-digit `10^k` `ROUNDED` scale divisions via chained 64-bit constant-divisor short-division stages (`emit_udiv_rem_u128_by_pow10`) that compile to native `i64` magic-multiply arithmetic with zero `__udivti3`/`__umodti3` software libcalls; 16-byte `BCD` / `ZonedDecimal` codecs and `INSPECT TALLYING`/`REPLACING` loops lower to WebAssembly `v128` (`+simd128`) vector operations; and promoted `PERFORM` helpers emit `musttail` / `tail` calls lowered to WASM `return_call` (`+tail-call`).
  - `-flto=thin` / `-Oz -flto` links LLVM-bitcode-embedded `libcoblang_rt_lto.a` through `wasm-ld --lto-O3 --gc-sections` followed by Binaryen `wasm-opt` (`-O3` / `-Oz --converge`), dead-stripping unused subsystems (`XML`/`JSON`/`REPORT`/`ISAM`) per binary.
- **WASI Preview 2 Component Model (`.wit`) & Freestanding `MemoryVfs` (`crates/coblang-wasm` & `coblang-fileio`)**:
  - `coblang-wasm` (`100%` `#![forbid(unsafe_code)]`) validates Core (`0x01`) and Component (`0x0d`) binaries, synthesizes kebab-case WASI P2 `.wit` interfaces (`record`s, `s32`/`s64`, `record fixed-decimal` / `int128` / `uint128`, `string`) directly from `ResolvedHirModule` `LINKAGE SECTION` trees (`--emit-wit`), packages WASI P2 components via `wasm-tools component new` (`--target=wasm32-wasip2` / `--wasm-component`), generates zero-dependency ESM `.mjs` + `.d.ts` bindings (`--emit-js-glue`), and compiles itself to `wasm32-wasip1` & `wasm32-unknown-unknown` as a self-hosted browser/WASI compiler frontend.
  - On freestanding `wasm32-unknown-unknown` and `wasm64-unknown-unknown` (and as a `/tmp` spill fallback on sandboxed WASI), `MemoryVfs` provides an in-memory paged virtual filesystem backing `SEQUENTIAL`, `LINE SEQUENTIAL`, `RELATIVE`, `coblang-isam` 4096-byte CRC32 B+Trees, and `coblang-sort` k-way external spill-merge with zero OS syscalls.
