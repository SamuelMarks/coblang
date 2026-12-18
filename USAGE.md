# `coblang` Usage, CLI Reference, & Developer Guide

This manual documents building `coblang`, invoking its four compiler/runtime driver personalities (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`), configuring dialects and runtime environment variables, running the 2,586-test zero-XFAIL/zero-SKIP conformance suite (`coblang-test`), and executing parallel development workflows.

---

## 1. Host Prerequisites & Environment Setup

`coblang` supports **both** **LLVM 20 + MLIR 20** and **LLVM 23 + MLIR 23** via the workspace's audited `coblang-mlir-ffi` C-API bridge (`--features llvm-20` / `--features mlir-20` or `--features llvm-23` / `--features mlir-23`, plus `COBLANG_LLVM_VERSION=20|23` and automatic prefix discovery).

### macOS (Homebrew — LLVM 20 or LLVM 23)
```bash
# Option A: LLVM 20 + MLIR 20
brew install llvm@20 zstd
export COBLANG_LLVM_VERSION=20
export MLIR_SYS_200_PREFIX="$(brew --prefix llvm@20)"
export LLVM_SYS_201_PREFIX="$(brew --prefix llvm@20)"
export TABLEGEN_200_PREFIX="$(brew --prefix llvm@20)"
export LIBRARY_PATH="$(brew --prefix)/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"

# Option B: LLVM 23 + MLIR 23
brew install llvm@23 zstd   # or `brew install llvm zstd` when Homebrew `llvm` is 23.x
export COBLANG_LLVM_VERSION=23
export MLIR_SYS_230_PREFIX="$(brew --prefix llvm@23)"
export LLVM_SYS_231_PREFIX="$(brew --prefix llvm@23)"
export TABLEGEN_230_PREFIX="$(brew --prefix llvm@23)"
export LIBRARY_PATH="$(brew --prefix)/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
```

> **Tip**: `.cargo/config.toml` already passes `-L native=/opt/homebrew/lib` (`aarch64-apple-darwin`) and `-L native=/usr/local/lib` (`x86_64-apple-darwin`) so `coblang-mlir-ffi` resolves Homebrew's `libzstd` during standard `cargo` commands; exporting `LIBRARY_PATH` preserves that search path even when custom `RUSTFLAGS` override `.cargo/config.toml`.

### Ubuntu / Debian (`apt.llvm.org` — LLVM 20 or LLVM 23)
```bash
# Option A: LLVM 20 + MLIR 20
sudo apt-get update
sudo apt-get install -y llvm-20-dev libmlir-20-dev mlir-20-tools clang-20 lld-20 zlib1g-dev libzstd-dev
export COBLANG_LLVM_VERSION=20
export MLIR_SYS_200_PREFIX=/usr/lib/llvm-20
export LLVM_SYS_201_PREFIX=/usr/lib/llvm-20
export TABLEGEN_200_PREFIX=/usr/lib/llvm-20

# Option B: LLVM 23 + MLIR 23
sudo apt-get install -y llvm-23-dev libmlir-23-dev mlir-23-tools clang-23 lld-23 zlib1g-dev libzstd-dev
export COBLANG_LLVM_VERSION=23
export MLIR_SYS_230_PREFIX=/usr/lib/llvm-23
export LLVM_SYS_231_PREFIX=/usr/lib/llvm-23
export TABLEGEN_230_PREFIX=/usr/lib/llvm-23
```

> **Note**: `./scripts/check-quality.sh` (`python scripts/check_quality.py`) and `crates/coblang-mlir-ffi/build.rs` automatically detect `/opt/homebrew/opt/llvm@20`, `/opt/homebrew/opt/llvm@23`, `/opt/homebrew/opt/llvm`, `/usr/local/opt/llvm@{20,23}`, `/usr/lib/llvm-{20,23}`, and Windows `C:\llvm-mlir-{20,23}*` / `C:\Program Files\LLVM` prefixes when environment variables are unset. You can also pin a version via Cargo features (`--features llvm-20` or `--features llvm-23`).

### Windows 10 / 11 MSVC (`x86_64-pc-windows-msvc` & `aarch64-pc-windows-msvc`)
Prerequisites:
- **Visual Studio 2022 Build Tools** (or Community/Professional/Enterprise) with **Desktop development with C++** (`cl.exe`, `link.exe` / `lld-link.exe`, and the Windows 10/11 SDK `ucrt` + `um` libraries).
- **LLVM 20 + MLIR 20** or **LLVM 23 + MLIR 23** compiled with MSVC dynamic CRT (`/MD`, `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL`). `coblang-mlir-ffi` validates `/MD` vs `/MT` CRT linkage automatically before linking.

```powershell
# Inside "x64 Native Tools Command Prompt / Developer PowerShell for VS 2022" (or ARM64 on Windows 11 ARM):
python scripts/ci/provision_llvm_mlir_msvc.py --llvm-version 20 --arch x64
$env:COBLANG_LLVM_VERSION = "20"
$env:MLIR_SYS_200_PREFIX  = "C:\llvm-mlir-20-x64"
$env:LLVM_SYS_201_PREFIX  = "C:\llvm-mlir-20-x64"
$env:TABLEGEN_200_PREFIX  = "C:\llvm-mlir-20-x64"

# Build workspace binaries & coblang_rt.{dll,dll.lib,lib}
cargo build --workspace --bins --release
cargo build -p coblang-rt-abi --lib --release
```

#### Windows MSVC Release SDK Layout (`coblang-<tag>-<target>.zip` & `-pdb.zip`)
- `bin\coblang.exe`, `bin\cobc-shim.exe`, `bin\cobcrun-shim.exe`, `bin\gcobol-shim.exe`, `bin\coblang-test.exe`, `bin\coblang-bench.exe`, `bin\coblang-wasm.exe`, `bin\wasm-ld.exe`, and `bin\coblang_rt.dll`
- `lib\coblang_rt.dll.lib` (default shared-runtime import library so `.exe` and dynamically loaded `-m` `.dll`s share one unified run-unit state), `lib\coblang_rt.lib` (standalone `-static` archive), and prebuilt `lib\coblang\wasm32-{wasip1,wasip2,unknown-unknown}\` WebAssembly cross-compilation sysroots (`libcoblang_rt.a`, `libcoblang_rt_lto.a`, `coblang_rt.wasm`, WASI CRT/headers, and WASI P2 adapters; Linux and macOS native release SDKs embed the corresponding `bin/wasm-ld`, `bin/coblang-wasm`, and `lib/coblang/wasm32-*` sysroots)
- `include\libcob.h` (expanded thread-safe foreign-thread C-ABI), `include\cblproto.cpy`, `include\cbltypes.cpy`, `include\posix-errno.cpy`, `share\coblang\copy\xfhfcd*.cpy`, and `share\coblang\gdb\{coblang_gdb.py,coblang_lldb.py}`
- Companion `coblang-<tag>-<target>-pdb.zip` containing CodeView `.pdb` debug symbols (`coblang.pdb`, `coblang_rt.pdb`, shim `.pdb`s) for Visual Studio / WinDbg crash-dump symbolication, plus reproducible distro recipes under `packaging/{homebrew,debian,rpm,arch,nix,winget}/`.

### Building All Compiler, Shim, Runtime, & Test Binaries
```bash
cargo build --workspace --bins
cargo build -p coblang-rt-abi
```

---

## 2. Compiler Driver Personalities

`tools/scaffold-driver` produces four binaries sharing the unified `coblang` compilation pipeline while matching upstream CLI conventions:

| Binary | Default Mode | Primary Use Case |
| :--- | :--- | :--- |
| `coblang` | `-x` (executable unless `-m`/`-c`/`-S`/`-E` or `.so`/`.dylib`/`.dll`/`.o` `-o` given) | Primary native & WebAssembly COBOL compiler CLI with MLIR/LLVM/WIT/JS inspection flags |
| `cobc-shim` | `-m` (shared module) | Drop-in `GnuCOBOL` `cobc` CLI compatibility for build scripts & Autotest suites |
| `gcobol-shim` | `-x` (executable) | Drop-in GCC `gcobol` CLI compatibility for `gcc/testsuite/cobol.dg` & DejaGnu workflows |
| `cobcrun-shim` | Dynamic module runner | Loads and executes compiled `-m` / `-shared` native modules (`.so`/`.dylib`/`.dll`) or `\0asm` WebAssembly modules via `wasmtime` (`cobcrun [-M <dir>] PROG [args...]`) |

---

## 3. Quick-Start Compilation Examples

### Compile & Run a Standalone Native Executable (`-x`)
```bash
cargo run -p coblang-scaffold-driver --bin coblang -- -x -O2 -free hello.cob -o hello
./hello
```

### Inspect Intermediate Representations (`-E`, `--emit-mlir`, `--emit-mlir-llvm`, `-emit-llvm`, `-S`)
```bash
# 1. Normalized preprocessed COBOL source (after COPY / REPLACE / CDF)
coblang -E -I ./copybooks payroll.cbl -o payroll.i

# 2. High-level verified `cobol.*` MLIR 20/23 dialect
coblang --emit-mlir payroll.cbl -o payroll.cobol.mlir

# 3. Lowered `llvm.*` MLIR 20/23 dialect (after fast_decimal, opt_fastpath, & cfg_perform passes)
coblang --emit-mlir-llvm -O2 payroll.cbl -o payroll.llvm.mlir

# 4. LLVM 20/23 textual IR (.ll) and target assembly (.s / .wat-compatible WASM assembly)
coblang -emit-llvm -O2 payroll.cbl -o payroll.ll
coblang -S -O2 payroll.cbl -o payroll.s
```

### Compile Dynamically Loadable Module (`-m`) & Execute via `cobcrun-shim`
```bash
# Linux / macOS (.so / .dylib)
coblang -m subprog.cob -o subprog.so
cobcrun-shim -M . SUBPROG arg1 arg2
```
```powershell
# Windows MSVC (PE/COFF .dll + CodeView .pdb)
coblang.exe -m -O2 -g subprog.cob -o subprog.dll
cobcrun-shim.exe -M . SUBPROG arg1 arg2
```

### Generate Narrow (`-t`) or Wide (`-T`) Compiler Source & Symbol Listings
```bash
coblang -fsyntax-only -t report_narrow.lst -T report_wide.lst --tlines=60 ledger.cob
```

---

## 4. Complete CLI Flag Reference

### 4.1 Pipeline Stage & Output Mode Flags
| Flag | `CompilationMode` | Description |
| :--- | :--- | :--- |
| `-E` | `PreprocessOnly` | Preprocess `COPY`, `REPLACE`, and CDF directives to stdout or `-o <file>` |
| `-fsyntax-only` | `SyntaxOnly` | Run preprocessor, lexer, parser, symbol resolution, layout, and typecheck only |
| `--emit-mlir` | `EmitLlvmIr` (`MlirCobol`) | Emit verified custom `cobol.*` MLIR 20/23 module text |
| `--emit-mlir-llvm` | `EmitLlvmIr` (`MlirLlvm`) | Emit lowered `llvm.*` MLIR 20/23 module text |
| `-emit-llvm` | `EmitLlvmIr` (`LlvmIr`) | Emit LLVM 20/23 IR (`.ll`) |
| `-S` | `EmitAssembly` | Emit target assembly (`.s`, across all 7 native ISAs and WebAssembly `.s`) |
| `-c` | `CompileObject` | Emit relocatable object file (`.o` / `.obj` / WebAssembly `.o`) without linking |
| `-m`, `-b`, `-shared` | `CompileModule` | Build dynamically loadable COBOL shared module (`.so` / `.dylib` / `.dll`) or WebAssembly reactor module (`.wasm`) |
| `-x` | `BuildExecutable` | Build standalone native executable (`.exe`) or WASI command / P2 Component (`.wasm`) |
| `-o <path>` | — | Write primary output artifact to `<path>` |

### 4.2 Dialect & Configuration Flags
| Flag | Description |
| :--- | :--- |
| `-std=default` | Default `coblang` / GnuCOBOL-compatible permissive mode |
| `-std=cobol60`, `-std=cobol-60` | CODASYL April 1960 initial COBOL specification |
| `-std=cobol61`, `-std=cobol-61` | CODASYL 1961 revised COBOL specification |
| `-std=cobol61ext`, `-std=cobol-61-extended` | CODASYL 1962 COBOL-61 Extended (`SORT` & `REPORT WRITER`) |
| `-std=cobol65`, `-std=cobol-65` | CODASYL 1965 COBOL edition (`SEARCH` / table indexing & mass storage) |
| `-std=cobol68`, `-std=cobol-68` | ANS X3.23-1968 USA Standard COBOL |
| `-std=cobol74`, `-std=cobol-74` | ANS X3.23-1974 / ISO 1989:1978 COBOL-74 (`INSPECT`, `STRING`, `UNSTRING`, `MERGE`) |
| `-std=cobol85`, `-std=cobol-85` | Strict ANSI X3.23-1985 / ISO 1989:1985 (`nist85` profile) |
| `-std=cobol2002`, `-std=cobol-2002` | ISO/IEC 1989:2002 standard profile |
| `-std=cobol2014`, `-std=cobol-2014` | ISO/IEC 1989:2014 standard profile |
| `-std=cobol2023`, `-std=cobol-2023`, `-dialect iso` | ISO/IEC 1989:2023 standard profile |
| `-std=gnu`, `-dialect gnu` | GnuCOBOL extended dialect |
| `-std=ibm`, `-std=mvs`, `-std=ibm-strict`, `-dialect ibm` | IBM Enterprise COBOL compatibility profile |
| `-std=mf`, `-std=mf-strict`, `-dialect mf` | Micro Focus COBOL compatibility profile |
| `-std=bs2000`, `-std=bs2000-strict` | Siemens BS2000 COBOL profile |
| `-std=acu`, `-std=acu-strict` | ACUCOBOL-GT compatibility profile |
| `-std=xopen` | X/Open CAE COBOL specification profile |
| `-conf=<path>` | Load clean-room `.conf` dialect definition file (supports `include "..."`) |
| `-cb_conf=<key>=<val>` | Override individual `.conf` key from the command line (e.g., `-cb_conf=binary-byteorder=native`) |

### 4.3 Source Format, Preprocessor, Diagnostics, Optimization, & Linking
| Flag | Description |
| :--- | :--- |
| `-fixed`, `-fformat=fixed` | Force 80-column ANSI Fixed Reference Format (cols 1–6 seq, col 7 indicator, cols 8–72 program text) |
| `-free`, `-F`, `-fformat=free` | Force Free Reference Format (`*>` inline comments, unlimited line width) |
| `-fformat=auto` | Auto-detect format per file and honor inline `>>SOURCE FORMAT` directives |
| `-I <dir>`, `-I<dir>` | Append `<dir>` to copybook search path |
| `-copyext <ext>`, `-ext <ext>` | Register additional copybook file extension |
| `-D<name>[=<val>]`, `-D <name>[=<val>]` | Define CDF compilation variable for `>>IF` / `>>EVALUATE` |
| `-t <file>`, `-T <file>`, `--tlines=<n>` | Write 80-column (`-t`) or 120-column (`-T`) compiler listing with `<n>` lines/page |
| `-w`, `-Wall`, `-Wextra`, `-Werror` | Suppress all warnings, enable standard/extra warning groups, or promote warnings to hard errors |
| `-W<group>`, `-Wno-<group>`, `-Werror=<group>` | Configure individual `WarningGroup` (`archaic`, `obsolete`, `redefinition`, `overlap`, `possible-overlap`, `truncate`, `possible-truncate`, `typing`, `strict-typing`, `constant-expression`, `implicit-define`, `parentheses`, `terminator`, `sequence`, `column-overflow`, `call-params`, `dialect`, `additional`, `unfinished`/`pending`, `unreachable`, `unused`, `missing-period`, `missing-statement`, `ignored-error`, `others`, `ibm-cdf`, `goto-section`, `goto-different-section`, `suspicious-perform-thru`) |
| `-fmax-errors=<n>` | Abort diagnostic emission after `<n>` hard errors |
| `-debug`, `-fdebugging-line` | Compile column-7 `'D'` debugging lines and enable runtime bounds/debug checks |
| `-fcobol-exceptions`, `-fec=<ec>`, `-fno-ec=<ec>` | Enable/disable ISO `EC-*` runtime exception checking globally or per category |
| `-fref-mod-zero-length`, `-fref-mod-group-bounds`, `-fhp-octal-literals` | Configure zero-length / group-bound `EC-BOUND-REF-MOD` policy or HP `%777` octal literal lexing |
| `-finternal-ebcdic`, `-finput-charset=<cp>`, `-fexec-charset=<cp>`, `-fexec-national-charset=<cp>` | Transcode source/execution/national encodings via `CodepageId` (`IBM037`..`IBM1140` EBCDIC, `ISO-8859-1/2/15`, `CP437/850/858`, `Windows-1252`, `Shift_JIS`/`CP932`, `EUC-JP`, `GB18030`, `UTF-8/16/32`) |
| `-fexec-sql=<ocsql\|gixsql\|external:prog>`, `-fexec-cics=<dfhei1\|external:prog>` | Lower `EXEC SQL` / `EXEC CICS` blocks to `SQLCA` + `CALL` statements with `ExpansionId` source-map provenance |
| `-O0`, `-O`, `-O1`, `-O2`, `-O3`, `-Ofast`, `-Os`, `-Oz` | Select MLIR PassManager & LLVM 20/23 `TargetMachine` optimization pipeline (`-O1`/`-O2` outlines `19..=37`-digit decimal helpers; `-Oz` minimizes native & `.wasm` size) |
| `--target=<triple>`, `--target <triple>` | Target an explicit native or WebAssembly triple (`x86_64-*`, `aarch64-*`, `s390x-unknown-linux-gnu`, `powerpc64le-*`/`powerpc64-*`, `riscv64gc-*`, `i686-*`, `armv7-*`, `wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, `wasm64-unknown-unknown`) |
| `--sysroot=<dir>`, `-fuse-ld=<ld>`, `-pthread` | Override cross-compilation C/runtime sysroot, select linker driver (`lld`, `lld-link`, `bfd`, `gold`, `mold`), or link POSIX pthreads |
| `-march=<cpu>`, `-mcpu=<cpu>`, `-mtune=<cpu>` | Select target microarchitecture (`native`, `x86-64`, `x86-64-v2`..`v4`, `apple-m1`, `armv8.2-a`, `z13`..`z16`, `pwr8`..`pwr10`, `generic-rv64`) |
| `-flto`, `-flto=thin`, `-flto=full`, `-static` | Enable Cross-Language ThinLTO/FatLTO bitcode emission (including `libcoblang_rt_lto.a` on WebAssembly) and/or standalone static `coblang_rt` linkage |
| `-fsanitize=address`, `-fsanitize=undefined`, `-fno-sanitize=...` | Enable LLVM AddressSanitizer (`asan`) and/or UndefinedBehaviorSanitizer (`bounds-checking`) instrumentation (`SanitizerSet`) |
| `-g`, `-gdwarf`, `-gdwarf-4`, `-gdwarf-5`, `-gcodeview` | Emit hierarchical `DebugTypeTree` debug info (DWARF v4/v5 `01..49` structs, `REDEFINES` unions, scaled decimals on ELF/Mach-O/WASM; CodeView/`.pdb` on `*-windows-msvc` COFF; inspectable via `scripts/coblang_gdb.py` & `scripts/coblang_lldb.py`) |
| `-j[=<args>]`, `--job[=<args>]`, `--run[=<args>]` | Immediately execute the compiled native binary or WebAssembly `.wasm` module (via `wasmtime run`) after linking |
| `-L <dir>`, `-l <lib>`, `-M <dir>` | Add native/WASM linker search directory, link C/system library, or add dynamic module directory |

### 4.4 WebAssembly Cross-Compilation, Optimization, WIT, & JS/TS Host Glue Flags
| Flag | Description |
| :--- | :--- |
| `--target=wasm32-wasip1` | Compile WASI Preview 1 CLI command (`-x`, `_start`) or reactor module (`-m`, `_initialize`) with `ILP32` (`4`-byte) pointers |
| `--target=wasm32-wasip1-threads` | Compile shared-memory multi-threaded WASI module (`+atomics`, `--shared-memory --import-memory --max-memory`) |
| `--target=wasm32-wasip2` | Compile WASI Preview 2 Component Model artifact (`.wasm` Component via `wasm-tools component new`) |
| `--target=wasm32-unknown-unknown` | Compile zero-syscall freestanding Browser / Edge / Node.js reactor (`--no-entry`) backed by in-memory `MemoryVfs` |
| `--target=wasm64-unknown-unknown` | Compile 64-bit `Memory64` (`LP64` `8`-byte pointers, `> 4 GiB` heap/VFS) freestanding WebAssembly module |
| `-mwasm-profile=<profile>` | Select WebAssembly feature preset: `mvp`, `modern` (default at `-O2`), `max-perf` (default at `-O3`), `threads`, or `memory64` |
| `-msimd128` / `-mno-simd128`, `-mrelaxed-simd` | Enable/disable 128-bit WebAssembly SIMD (`v128`) & relaxed-SIMD vectorization for BCD, Zoned Decimal, & `INSPECT` |
| `-mtail-call` / `-mno-tail-call` | Enable/disable WebAssembly `return_call` / `return_call_indirect` tail-call emission for `PERFORM` helpers |
| `-mbulk-memory` / `-mno-bulk-memory`, `-matomics`, `-mmemory64` | Toggle individual WebAssembly `bulk-memory` (`memory.copy`/`memory.fill`), `atomics`, or `memory64` target features |
| `--wasm-sysroot=<dir>`, `--wasm-ld=<path>` | Override WebAssembly `libcoblang_rt` / WASI sysroot directory (`COBLANG_WASM_SYSROOT`) or `wasm-ld` executable (`COBLANG_WASM_LD`) |
| `-fwasm-opt` / `-fno-wasm-opt` | Require or disable post-link Binaryen `wasm-opt` (`-O2`, `-O3`, `-Os`, `-Oz --converge`) superoptimization |
| `-fwasm-preinit` / `-fno-wasm-preinit` | Export `wizer.initialize` pre-initialization hook for instant zero-cold-start Wizer snapshots |
| `--wasm-stack-size=<bytes>` | Set `--stack-first` linear-memory shadow-stack reservation in bytes (default `8388608` = `8 MiB`) |
| `--wasm-initial-memory=<bytes>`, `--wasm-max-memory=<bytes>` | Configure `64 KiB`-aligned initial and maximum WebAssembly linear-memory bounds |
| `--wasm-component` / `-fno-wasm-component` | Force or suppress WASI Preview 2 Component wrapping (`wasm-tools component new`) |
| `--emit-wit[=<path>]` | Synthesize WASI Preview 2 `.wit` interface types from COBOL `PROGRAM-ID`, `ENTRY`, `FUNCTION-ID`, and `LINKAGE SECTION` records |
| `--emit-js-glue[=<dir>]` | Generate zero-dependency `<stem>.mjs` and `<stem>.d.ts` TypeScript host bindings (`MemoryVfs`, stdio streams, `24x80` `VirtualGridBackend`) |

#### WebAssembly Toolchain Setup, `cobcrun-shim`, & Browser/Node.js ESM Usage
```bash
# Provision SHA-256-verified wasi-sdk, wasmtime, binaryen (wasm-opt), wasm-tools, and build WASM sysroots:
python3 scripts/ci/provision_wasm_toolchain.py
python3 scripts/build_wasm_sysroot.py --locked

# Compile a WASI reactor module (-m) and execute it directly through cobcrun-shim (auto-detects \0asm -> wasmtime):
coblang -m --target=wasm32-wasip1 -O3 -flto=thin taxcalc.cob -o TAXCALC.wasm
cobcrun-shim -M . TAXCALC

# Compile a freestanding Browser / Node.js module with TypeScript bindings:
coblang -m --target=wasm32-unknown-unknown -Oz -flto -fwasm-opt --emit-js-glue=dist/ report_job.cob -o dist/report_job.wasm
node --input-type=module -e '
  import fs from "node:fs";
  import { instantiateCoblangModule } from "./dist/report_job.mjs";
  const mod = await instantiateCoblangModule(fs.readFileSync("./dist/report_job.wasm"));
  mod.mountFile("INPUT.DAT", new TextEncoder().encode("0001ALICE\n"));
  const rc = mod.reportJob();
  console.log({ rc, stdout: mod.takeStdout() });
'
```

---

## 5. Runtime Environment Variables

Compiled executables and `cobcrun-shim` honor standard clean-room runtime environment variables:

| Variable | Subsystem | Behavior |
| :--- | :--- | :--- |
| `COB_LIBRARY_PATH` | `coblang-dynload` | Platform-aware (`;` on Windows, `:` on Unix, drive-letter-safe `C:\...`) directory search list for dynamic `CALL` and `cobcrun-shim` |
| `COB_PRE_LOAD` | `coblang-dynload` | Pre-load shared library modules (`.dll`, `.so`, `.dylib`) at runtime startup (`cob_init`) |
| `COB_CURRENT_DATE` | `coblang-rt-core` | Deterministic date/time override (`YYYY/MM/DD HH:MM:SS` or `YYYYMMDDHHMMSS`) for `ACCEPT ... FROM DATE/TIME` & `FUNCTION CURRENT-DATE` |
| `COB_COPY_DIR` | `coblang-pp` | Fallback copybook search directory list at compile time (drive-letter-safe `;` / `:`) |
| `COB_FILE_PATH` | `coblang-fileio` | Drive-letter-safe directory search path prepended to relative `ASSIGN TO` filenames |
| `DD_<NAME>` / `dd_<name>` / `<NAME>` | `coblang-fileio` | Mainframe JCL-style external file path mapping for `SELECT ... ASSIGN TO <NAME>` |
| `COB_LS_FIXED` / `COB_LS_NULLS` | `coblang-fileio` | Preserve trailing spaces (`COB_LS_FIXED=1`) or escape binary bytes (`COB_LS_NULLS=1`) in `LINE SEQUENTIAL` files |
| `COB_SORT_MEMORY` | `coblang-sort` | Maximum in-memory buffer size in bytes before spilling sorted runs to temporary merge files |
| `COB_MOUSE_FLAGS` | `coblang-screen` | Enable SGR-1006 / X10 terminal mouse tracking and `CRT STATUS` (`2041`..`2099`) / `CURSOR` writebacks |
| `TERMINFO` / `TERM` | `coblang-screen` | Binary `terminfo` (`0x011A` / `0x021E`) capability database search override and terminal type |
| `COB_SWITCH_0` .. `COB_SWITCH_36` | `coblang-rt-core` | Initialize `SPECIAL-NAMES` external `SWITCH-n` (`ON`/`1` vs `OFF`/`0`) |

---

## 6. Running the Conformance Harness (`coblang-test`) & Quality Gates

### Run Filtered Conformance Tests During Feature Development
```bash
# Run a single bundle file
cargo run -p coblang-test-runner --bin coblang-test -- run --bundle tests/ported/gcobol/group1.bundle -j 8

# Filter across all 2,586 tests by name substring or taxonomy FeatureTag
cargo run -p coblang-test-runner --bin coblang-test -- run --bundle-dir tests --tag feature:arith --filter multiply -j 8

# Debug a single test ID with verbose step stdout/stderr
cargo run -p coblang-test-runner --bin coblang-test -- run-one --bundle tests/ported/gnucobol/data_packed.bundle --id gnucobol/data_packed/0001_packed_decimal_dump
```

### Ratchet Baseline Expectations & Regenerate Scoreboard (Native & WebAssembly)
```bash
# Native host conformance ratchet & scoreboard (2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL)
cargo run -p coblang-test-runner --bin coblang-test -- run --bundle-dir tests --baseline tests/expectations/baseline.toml --write-baseline tests/expectations/baseline.toml --ratchet --require-all-pass -j 8
cargo run -p coblang-test-runner --bin coblang-test -- summary --bundle-dir tests --output tests/expectations/SCOREBOARD.md --json tests/expectations/SCOREBOARD.json -j 8

# WebAssembly (wasm32-wasip1 under Wasmtime) conformance ratchet & scoreboard (2,586 PASS / 0 XFAIL / 0 SKIP / 0 FAIL)
cargo run -p coblang-test-runner --bin coblang-test -- run --target wasm32-wasip1 --wasm-runner wasmtime --bundle-dir tests --baseline tests/expectations/baseline-wasm32-wasip1.toml --ratchet --require-all-pass -j 8
cargo run -p coblang-test-runner --bin coblang-test -- summary --target wasm32-wasip1 --wasm-runner wasmtime --bundle-dir tests --output tests/expectations/SCOREBOARD_WASM.md --json tests/expectations/SCOREBOARD_WASM.json -j 8

# Enterprise stress suite (250k-LOC COPY batch, 4-process ISAM WAL contention, external SORT spill)
cargo run --release -p coblang-bench-runner --bin coblang-bench -- run-suite --tier=enterprise
```

### Export LLVM `lit` Suite
```bash
cargo run -p coblang-test-runner --bin coblang-test -- emit-lit --bundle-dir tests --out-dir target/lit-suite
```

### Run Differential Performance Benchmarks (`coblang-bench` / `coblang-test benchmark`)
```bash
# Build release binaries, verify exact stdout parity across all 12 workloads, and update BENCHMARKS.md
./benchmarks/run_benchmarks.sh

# Include WebAssembly (wasm32-wasip1 Wasmtime JIT, Cranelift .cwasm AOT, and -Oz .wasm/.wasm.gz sizes)
python3 benchmarks/run_benchmarks.py --wasm-mode required --update-mode print-only
python3 benchmarks/run_benchmarks.py --platform wasm32-wasip1 --update-mode print-only --json-out target/bench-wasm32-wasip1.json

# Customize hyperfine warmup/runs or filter by workload stem
./benchmarks/run_benchmarks.sh --warmup 2 --runs 5 --filter 01_comp5
```

### Execute All 7 Mandatory Repository Quality Gates
```bash
# Unix (Linux / macOS)
./scripts/check-quality.sh

# Windows PowerShell / cross-platform Python
python scripts/check_quality.py
```
`check_quality.py` (invoked by `check-quality.sh`) enforces: (1) `cargo fmt --check`, (2) strict workspace `cargo clippy --all-targets -- -D warnings`, (3) `RUSTDOCFLAGS="-D warnings ..."` private-item Rustdoc build, (4) `100%` 5-way documentation coverage verification (`scripts/update-readme-shields.py --metric doc --verify-strict-100`), (5) workspace member, unified `CoblangError` (`derive_more`), no-upload, Python/C/C++/TS lints & 100% Python/ESM glue branch coverage, & GPLv3 clean-room audit, (6) `100.00%` function, line, branch, and region coverage via `cargo +nightly llvm-cov --workspace --branch --include-build-script --include-ffi`, and (7) zero-regression `coblang-test --ratchet --require-all-pass` across all 2,586 tests.
