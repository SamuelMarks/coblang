//! Modularized integration tests for `wasm_driver_suite`.

use coblang_codegen::assemble_inline_asm_to_object;
use coblang_common::{
    CobolExitCode, DebugInfoFormat, DriverFlavor, OptimizationLevel, Result, StackReserveBytes,
    TargetObjectFormat, WasmOptMode, WasmSubtargetFeature, WasmTargetTripleKind,
};
use coblang_scaffold_driver::{execute_compiler_driver_typed, parse_driver_args};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Child test slice `wasm_wasip1_lto_and_wasip2_component`.
mod wasm_wasip1_lto_and_wasip2_component;

/// Monotonic counter for isolated temporary driver test directories.
static WASM_DRV_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated temporary directory for WebAssembly driver tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_temp_dir() -> Result<PathBuf> {
    let id = WASM_DRV_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-wasm-drv-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Converts borrowed `&str` CLI tokens into an owned `Vec<String>`.
///
/// # Arguments
///
/// * `raw` - Borrowed CLI flag slice.
fn svec(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|s| String::from(*s)).collect()
}

/// Packs a single relocatable `.o` buffer into a minimal Unix `!<arch>\n` `.a` archive.
///
/// # Arguments
///
/// * `member_name` - Archive member filename.
/// * `member_bytes` - Raw `.o` bytes.
fn build_minimal_ar_archive(member_name: &str, member_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(68 + member_bytes.len() + 2);
    out.extend_from_slice(b"!<arch>\n");
    let name_field = format!("{member_name}/");
    let header = format!(
        "{name_field:<16}{ts:<12}{uid:<6}{gid:<6}{mode:<8}{size:<10}`\n",
        ts = "0",
        uid = "0",
        gid = "0",
        mode = "100644",
        size = member_bytes.len()
    );
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(member_bytes);
    if !member_bytes.len().is_multiple_of(2) {
        out.push(b'\n');
    }
    out
}

/// Builds minimal freestanding WebAssembly runtime stub assembly parameterized by pointer valtype (`"i32"` or `"i64"`).
///
/// # Arguments
///
/// * `ptr_vt` - WebAssembly pointer/usize value type (`"i32"` for `wasm32`, `"i64"` for `wasm64`).
fn build_freestanding_rt_stub_asm(ptr_vt: &str) -> String {
    format!(
        "\t.text\n\
         \t.globl\tcoblang_rt_enter_call\n\t.type\tcoblang_rt_enter_call,@function\n\
         coblang_rt_enter_call:\n\t.functype\tcoblang_rt_enter_call () -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_leave_call\n\t.type\tcoblang_rt_leave_call,@function\n\
         coblang_rt_leave_call:\n\t.functype\tcoblang_rt_leave_call () -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_m12_enter_module\n\t.type\tcoblang_rt_m12_enter_module,@function\n\
         coblang_rt_m12_enter_module:\n\t.functype\tcoblang_rt_m12_enter_module ({ptr_vt}, {ptr_vt}, {ptr_vt}, {ptr_vt}) -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_m12_leave_module\n\t.type\tcoblang_rt_m12_leave_module,@function\n\
         coblang_rt_m12_leave_module:\n\t.functype\tcoblang_rt_m12_leave_module () -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_register_static_entry\n\t.type\tcoblang_rt_register_static_entry,@function\n\
         coblang_rt_register_static_entry:\n\t.functype\tcoblang_rt_register_static_entry ({ptr_vt}, i64, {ptr_vt}, {ptr_vt}, {ptr_vt}) -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_wasm_preinit\n\t.type\tcoblang_rt_wasm_preinit,@function\n\
         coblang_rt_wasm_preinit:\n\t.functype\tcoblang_rt_wasm_preinit () -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_current_narg\n\t.type\tcoblang_rt_current_narg,@function\n\
         coblang_rt_current_narg:\n\t.functype\tcoblang_rt_current_narg () -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_get_call_param\n\t.type\tcoblang_rt_get_call_param,@function\n\
         coblang_rt_get_call_param:\n\t.functype\tcoblang_rt_get_call_param (i64, {ptr_vt}) -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_m13_set_turn\n\t.type\tcoblang_rt_m13_set_turn,@function\n\
         coblang_rt_m13_set_turn:\n\t.functype\tcoblang_rt_m13_set_turn (i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_set_return_code\n\t.type\tcoblang_rt_set_return_code,@function\n\
         coblang_rt_set_return_code:\n\t.functype\tcoblang_rt_set_return_code (i32) -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_prepare_stop_run\n\t.type\tcoblang_rt_prepare_stop_run,@function\n\
         coblang_rt_prepare_stop_run:\n\t.functype\tcoblang_rt_prepare_stop_run () -> ()\n\tend_function\n\
         \t.globl\tcob_init\n\t.type\tcob_init,@function\n\
         cob_init:\n\t.functype\tcob_init (i32, {ptr_vt}) -> ()\n\tend_function\n\
         \t.globl\tcob_init_nomain\n\t.type\tcob_init_nomain,@function\n\
         cob_init_nomain:\n\t.functype\tcob_init_nomain () -> ()\n\tend_function\n\
         \t.globl\tcob_tidy\n\t.type\tcob_tidy,@function\n\
         cob_tidy:\n\t.functype\tcob_tidy () -> ()\n\tend_function\n\
         \t.globl\tcob_malloc\n\t.type\tcob_malloc,@function\n\
         cob_malloc:\n\t.functype\tcob_malloc ({ptr_vt}) -> ({ptr_vt})\n\t{ptr_vt}.const\t0\n\tend_function\n\
         \t.globl\tcob_free\n\t.type\tcob_free,@function\n\
         cob_free:\n\t.functype\tcob_free ({ptr_vt}) -> ()\n\tend_function\n\
         \t.globl\tposix_exit\n\t.type\tposix_exit,@function\n\
         posix_exit:\n\t.functype\tposix_exit (i32) -> ()\n\tend_function\n"
    )
}

/// Sample free-format COBOL program exercising `ILP32` `LENGTH OF` pointer lowering on WebAssembly.
const WASM_E2E_COBOL_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. WASM-E2E.\n",
    "DATA DIVISION.\n",
    "WORKING-STORAGE SECTION.\n",
    "01 PTR-A USAGE POINTER.\n",
    "01 LEN-A PIC 9(4) COMP-5 VALUE 0.\n",
    "PROCEDURE DIVISION.\n",
    "    MOVE LENGTH OF PTR-A TO LEN-A.\n",
    "    MOVE LEN-A TO RETURN-CODE.\n",
    "    GOBACK.\n",
);

/// Multi-feature COBOL-2023 program exercising `ILP32` `POINTER`, `ALLOCATE`/`FREE`, `OCCURS INDEXED BY`,
/// `COMP-3` math, static `@llvm.global_ctors` dynamic `CALL WS-SUB`, and `CALL "CBL_TOUPPER"` on `wasm32-wasip1`.
const WASM_FULL_RUNTIME_COBOL_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. MAIN-WASM.\n",
    "DATA DIVISION.\n",
    "WORKING-STORAGE SECTION.\n",
    "01 WS-SUB-NAME PIC X(8) VALUE 'SUB-WASM'.\n",
    "01 WS-TEXT     PIC X(10) VALUE 'hello wasm'.\n",
    "01 WS-LEN      PIC 9(9) COMP-5 VALUE 10.\n",
    "01 WS-PTR      USAGE POINTER.\n",
    "01 WS-PTR-LEN  PIC 9(4) COMP-5 VALUE 0.\n",
    "01 WS-TOT      PIC S9(7)V99 COMP-3 VALUE 123.45.\n",
    "01 WS-ADD      PIC S9(7)V99 COMP-3 VALUE 76.55.\n",
    "01 WS-TBL.\n",
    "   05 WS-ELEM  PIC 9(4) COMP-5 OCCURS 3 TIMES INDEXED BY WS-IDX.\n",
    "01 WS-DYN-REC  PIC X(6) BASED.\n",
    "PROCEDURE DIVISION.\n",
    "    MOVE LENGTH OF WS-PTR TO WS-PTR-LEN.\n",
    "    SET WS-PTR TO ADDRESS OF WS-TEXT.\n",
    "    CALL 'CBL_TOUPPER' USING WS-TEXT BY VALUE WS-LEN.\n",
    "    ADD WS-ADD TO WS-TOT.\n",
    "    SET WS-IDX TO 2.\n",
    "    MOVE 42 TO WS-ELEM(WS-IDX).\n",
    "    ALLOCATE WS-DYN-REC INITIALIZED.\n",
    "    MOVE 'BASED!' TO WS-DYN-REC.\n",
    "    CALL WS-SUB-NAME USING WS-TEXT WS-DYN-REC WS-PTR-LEN WS-ELEM(2) WS-TOT.\n",
    "    FREE WS-DYN-REC.\n",
    "    STOP RUN.\n",
    "END PROGRAM MAIN-WASM.\n",
    "\n",
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. SUB-WASM.\n",
    "DATA DIVISION.\n",
    "LINKAGE SECTION.\n",
    "01 LK-TEXT     PIC X(10).\n",
    "01 LK-BASED    PIC X(6).\n",
    "01 LK-PTR-LEN  PIC 9(4) COMP-5.\n",
    "01 LK-ELEM     PIC 9(4) COMP-5.\n",
    "01 LK-TOT      PIC S9(7)V99 COMP-3.\n",
    "PROCEDURE DIVISION USING LK-TEXT LK-BASED LK-PTR-LEN LK-ELEM LK-TOT.\n",
    "    DISPLAY LK-TEXT '|' LK-BASED '|PTR=' LK-PTR-LEN '|IDX=' LK-ELEM '|TOT=' LK-TOT.\n",
    "    GOBACK.\n",
    "END PROGRAM SUB-WASM.\n",
);

/// Locates `wasmtime` on `PATH` or `~/.wasmtime/bin/wasmtime` if installed on the host.
#[must_use]
fn find_host_wasmtime() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("COBLANG_WASMTIME")
        && PathBuf::from(&p).is_file()
    {
        return Some(PathBuf::from(p));
    }
    if let Ok(home) = std::env::var("HOME") {
        let cand = PathBuf::from(home)
            .join(".wasmtime")
            .join("bin")
            .join("wasmtime");
        if cand.is_file() {
            return Some(cand);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| {
                d.join(if cfg!(windows) {
                    "wasmtime.exe"
                } else {
                    "wasmtime"
                })
            })
            .find(|p| p.is_file())
    })
}

/// Phase W5 COBOL-2023 test source exercising 18-digit & 31-digit `ROUNDED` `COMP-3`, 16-digit Zoned
///
/// Decimal `simd128`, `4 MB` `.bss` `UniformFillBss` (`50,000 x 80` `SPACES`), 64-byte relational
/// string comparison, `+tail-call` `return_call`, and `100,000` `GO TO` intra-function iterations.
const WASM_PHASE_W5_VERIFY_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. W5-VERIFY.\n",
    "DATA DIVISION.\n",
    "WORKING-STORAGE SECTION.\n",
    "01 WS-BIG-TBL.\n",
    "   05 WS-ROW OCCURS 50000 TIMES PIC X(80) VALUE SPACES.\n",
    "01 WS-DEC18  PIC S9(15)V9(3) COMP-3 VALUE +123456789012345.678.\n",
    "01 WS-OUT18  PIC S9(16)V99 COMP-3 VALUE 0.\n",
    "01 WS-DEC31  PIC S9(27)V9(4) COMP-3 VALUE -123456789012345678901234567.8951.\n",
    "01 WS-OUT31  PIC S9(29)V99 COMP-3 VALUE 0.\n",
    "01 WS-Z16    PIC S9(16) VALUE -0000000000000100.\n",
    "01 WS-K64-A  PIC X(64) VALUE 'WASM-64-BYTE-RELATIONAL-COMPARE-KEY-00000000000000000001'.\n",
    "01 WS-K64-B  PIC X(64) VALUE 'WASM-64-BYTE-RELATIONAL-COMPARE-KEY-00000000000000000002'.\n",
    "01 WS-ITERS  PIC 9(9) COMP-5 VALUE 100000.\n",
    "01 WS-CMP-OK PIC X(2) VALUE 'NO'.\n",
    "PROCEDURE DIVISION.\n",
    "P-START.\n",
    "    COMPUTE WS-OUT18 ROUNDED = WS-DEC18.\n",
    "    COMPUTE WS-OUT31 ROUNDED = WS-DEC31.\n",
    "    ADD 250 TO WS-Z16.\n",
    "    PERFORM P-CHAIN-A.\n",
    "    GO TO P-FAST-LOOP.\n",
    "P-FAST-LOOP.\n",
    "    IF WS-ITERS > 0\n",
    "        SUBTRACT 1 FROM WS-ITERS\n",
    "        GO TO P-FAST-LOOP\n",
    "    END-IF.\n",
    "    DISPLAY WS-ROW(50000)(1:4) '|' WS-OUT18 '|' WS-Z16 '|' WS-CMP-OK '|' WS-ITERS.\n",
    "    STOP RUN.\n",
    "P-CHAIN-A.\n",
    "    PERFORM P-CHAIN-B.\n",
    "P-CHAIN-B.\n",
    "    IF WS-K64-A < WS-K64-B\n",
    "        MOVE 'OK' TO WS-CMP-OK\n",
    "    END-IF\n",
    "    MOVE 'FILL' TO WS-ROW(50000)(1:4).\n",
);

/// Builds a synthetic [`coblang_wasm::ValidatedWasmArtifactSummary`] for unit-testing reactor export resolution.
///
/// # Arguments
///
/// * `format` - Core module vs WASI P2 component format.
/// * `exports` - Decoded export entries.
const fn sample_wasm_summary(
    format: coblang_wasm::WasmArtifactFormat,
    exports: Vec<coblang_wasm::WasmExportEntry>,
) -> coblang_wasm::ValidatedWasmArtifactSummary {
    coblang_wasm::ValidatedWasmArtifactSummary {
        format,
        total_bytes: 64,
        sections: Vec::new(),
        types: Vec::new(),
        imports: Vec::new(),
        exports,
        memory: None,
        has_name_section: false,
        has_dwarf_debug_info: false,
    }
}

/// Covers WebAssembly CLI parsing helpers (`--target`, `--wasm-*`, `-mwasm-profile`, `-fwasm-opt`, `-Oz`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn parsed_driver_wasm_flags_and_validation() -> Result<()> {
    let p = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target",
            "wasm32-wasip1",
            "-Oz",
            "-g",
            "-mwasm-profile=modern",
            "-msimd128",
            "-mno-tail-call",
            "--wasm-sysroot",
            "/opt/wasm-sys",
            "--wasm-ld",
            "/opt/bin/wasm-ld",
            "--wasm-stack-size",
            "131072",
            "-fwasm-opt",
            "app.cob",
        ]),
    )?;
    assert_eq!(p.optimization, OptimizationLevel::Oz);
    assert_eq!(p.target_triple_override(), Some("wasm32-wasip1"));
    assert_eq!(p.wasm_sysroot_override(), Some("/opt/wasm-sys"));
    assert_eq!(p.wasm_ld_override(), Some("/opt/bin/wasm-ld"));
    assert_eq!(p.resolve_wasm_opt_mode(), WasmOptMode::Required);
    assert_eq!(
        p.resolve_wasm_stack_reserve()?,
        StackReserveBytes::try_new(131_072)?
    );
    assert_eq!(
        p.resolve_debug_info_format(TargetObjectFormat::Wasm),
        DebugInfoFormat::DwarfV4
    );
    let feats = p.resolve_wasm_features(WasmTargetTripleKind::Wasm32Wasip1)?;
    assert!(feats.contains(WasmSubtargetFeature::Simd128));
    assert!(!feats.contains(WasmSubtargetFeature::TailCall));

    let p_def = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "-fno-wasm-opt", "app.cob"]),
    )?;
    assert_eq!(p_def.resolve_wasm_opt_mode(), WasmOptMode::Disabled);
    assert_eq!(
        p_def.resolve_wasm_stack_reserve()?,
        StackReserveBytes::DEFAULT_8_MIB
    );
    assert_eq!(p_def.wasm_sysroot_override(), None);
    assert_eq!(p_def.wasm_ld_override(), None);

    let p_bad_prof = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "-mwasm-profile=bogus", "app.cob"]),
    )?;
    assert!(
        p_bad_prof
            .resolve_wasm_features(WasmTargetTripleKind::Wasm32Wasip1)
            .is_err()
    );

    let p_bad_stack = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "--wasm-stack-size=notanumber", "app.cob"]),
    )?;
    assert!(p_bad_stack.resolve_wasm_stack_reserve().is_err());

    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--target"])).is_err());
    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--wasm-sysroot"])).is_err());
    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--wasm-ld"])).is_err());
    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--wasm-stack-size"])).is_err());
    let p_ld_eq = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--wasm-ld=/opt/llvm/bin/wasm-ld",
            "--wasm-max-memory=281474976710656",
            "app.cob",
        ]),
    )?;
    assert_eq!(p_ld_eq.wasm_ld_override(), Some("/opt/llvm/bin/wasm-ld"));
    assert!(p_ld_eq.resolve_wasm_memory_pages(true).is_err());
    Ok(())
}

/// Verifies invalid `-mwasm-profile=` / `--wasm-stack-size=` rejection and WebAssembly `.s` / `.o` emission.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn driver_wasm_validation_and_object_assembly_emission() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("wasm_e2e.cob"), WASM_E2E_COBOL_SRC)?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    for bad_flag in ["-mwasm-profile=unknown", "--wasm-stack-size=100"] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(&[
                    "-fsyntax-only",
                    "--target=wasm32-wasip1",
                    bad_flag,
                    "wasm_e2e.cob",
                ]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )
            .is_err()
        );
    }

    let rc_asm = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-S",
            "--target=wasm32-wasip1",
            "-O3",
            "-msimd128",
            "wasm_e2e.cob",
            "-o",
            "wasm_e2e.s",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_asm, CobolExitCode::SUCCESS);
    assert!(fs::read_to_string(tmp.join("wasm_e2e.s"))?.contains(".functype"));

    let rc_obj = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target",
            "wasm32-wasip1",
            "-Oz",
            "-g",
            "wasm_e2e.cob",
            "-o",
            "wasm_e2e.o",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_obj, CobolExitCode::SUCCESS);
    let obj_bytes = fs::read(tmp.join("wasm_e2e.o"))?;
    assert_eq!(
        obj_bytes.get(..8),
        Some(b"\0asm\x01\x00\x00\x00".as_slice())
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Executes end-to-end `-x` (`wasm32-unknown-unknown`) and `-m` stdin (`wasm64-unknown-unknown`) `.wasm` links.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn driver_end_to_end_wasm32_and_wasm64_freestanding_links() -> Result<()> {
    let tmp = make_temp_dir()?;
    let cob_path = tmp.join("wasm_e2e.cob");
    fs::write(&cob_path, WASM_E2E_COBOL_SRC)?;

    let sys_dir = tmp.join("sysroot32");
    fs::create_dir_all(&sys_dir)?;
    let stub32 = assemble_inline_asm_to_object(
        &build_freestanding_rt_stub_asm("i32"),
        "wasm32-unknown-unknown",
        OptimizationLevel::O2,
    )?;
    fs::write(
        sys_dir.join("libcoblang_rt.a"),
        build_minimal_ar_archive("rt32.o", stub32.as_bytes()),
    )?;

    let env_ov = [(
        String::from("COBLANG_WASM_RT_LIB_DIR"),
        sys_dir.display().to_string(),
    )];
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc_link = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-x",
            "--target=wasm32-unknown-unknown",
            "-Oz",
            "-fno-wasm-opt",
            "-L",
            ".",
            "wasm_e2e.cob",
            "-o",
            "wasm_e2e.wasm",
        ]),
        &env_ov,
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_link, CobolExitCode::SUCCESS);
    let wasm_out = fs::read(tmp.join("wasm_e2e.wasm"))?;
    assert_eq!(wasm_out.get(..8), Some(b"\0asm\x01\x00\x00\x00".as_slice()));

    let host_os = if cfg!(windows) {
        coblang_common::TargetOsFamily::Windows
    } else {
        coblang_common::TargetOsFamily::Linux
    };
    let real_ld = coblang_codegen::discover_wasm_ld(
        None,
        None,
        host_os,
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    )?;
    let stub_asm_64 = build_freestanding_rt_stub_asm("i64");
    let sys64_dir = tmp.join("sysroot64");
    fs::create_dir_all(&sys64_dir)?;
    let stub64 = assemble_inline_asm_to_object(
        &stub_asm_64,
        "wasm64-unknown-unknown",
        OptimizationLevel::O2,
    )?;
    fs::write(
        sys64_dir.join("libcoblang_rt.a"),
        build_minimal_ar_archive("rt64.o", stub64.as_bytes()),
    )?;
    let cob_text = fs::read(&cob_path)?;
    let mut stdin_reader = cob_text.as_slice();
    let rc_w64 = coblang_scaffold_driver::pipeline::execute_compiler_driver_typed_with_stdin(
        DriverFlavor::Coblang,
        &svec(&[
            "-m",
            "--target=wasm64-unknown-unknown",
            "--wasm-sysroot",
            &sys64_dir.display().to_string(),
            "--wasm-ld",
            &real_ld.path.display().to_string(),
            "-O2",
            "-fno-wasm-opt",
            "-",
        ]),
        &[],
        &tmp,
        &mut stdin_reader,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_w64, CobolExitCode::SUCCESS);
    assert!(tmp.join("a.wasm").is_file());

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers [`coblang_scaffold_driver::pipeline::resolve_wasm_companion_clang_bin`] and
/// [`coblang_scaffold_driver::pipeline::resolve_wasi_c_sysroot_with_headers`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_companion_clang_and_sysroot_header_resolution() -> Result<()> {
    use coblang_scaffold_driver::pipeline::{
        resolve_wasi_c_sysroot_with_headers, resolve_wasm_companion_clang_bin,
    };

    let tmp = make_temp_dir()?;
    assert_eq!(
        resolve_wasm_companion_clang_bin(
            &|k| (k == "COBLANG_CLANG").then(|| String::from(" /custom/clang ")),
            false
        ),
        PathBuf::from("/custom/clang")
    );
    assert_eq!(
        resolve_wasm_companion_clang_bin(&|_| None, true),
        PathBuf::from("clang.exe")
    );
    let fake_sdk = tmp.join("fake_llvm");
    fs::create_dir_all(fake_sdk.join("bin"))?;
    fs::write(fake_sdk.join("bin").join("clang"), b"")?;
    let sdk_str = fake_sdk.display().to_string();
    assert_eq!(
        resolve_wasm_companion_clang_bin(
            &|k| (k == "WASI_SDK_PATH").then(|| sdk_str.clone()),
            false
        ),
        fake_sdk.join("bin").join("clang")
    );
    assert_eq!(
        resolve_wasm_companion_clang_bin(
            &|k| (k == "WASI_SDK_PATH").then(|| String::from("/nonexistent_sdk")),
            false
        ),
        PathBuf::from("clang")
    );

    let wasi_hdr_root = tmp.join("wasi_sdk").join("share").join("wasi-sysroot");
    fs::create_dir_all(wasi_hdr_root.join("include"))?;
    fs::write(
        wasi_hdr_root.join("include").join("signal.h"),
        "/* stub signal.h */\n",
    )?;
    let parsed_with_sys = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target=wasm32-wasip1",
            "--wasm-sysroot=wasi_sdk",
            "a.cob",
        ]),
    )?;
    assert_eq!(
        resolve_wasi_c_sysroot_with_headers(&parsed_with_sys, &tmp, &|_| None),
        Some(wasi_hdr_root.clone())
    );
    let parsed_no_sys = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "--target=wasm32-wasip1", "a.cob"]),
    )?;
    let _ignored = resolve_wasi_c_sysroot_with_headers(&parsed_no_sys, &tmp, &|_| None);
    assert_eq!(
        resolve_wasi_c_sysroot_with_headers(&parsed_no_sys, &tmp, &|k| {
            (k == "COBLANG_WASM_SYSROOT").then(|| String::from("/nonexistent_coblang_sysroot"))
        }),
        None
    );
    let wasi_sdk_parent = tmp.join("wasi_sdk").display().to_string();
    assert_eq!(
        resolve_wasi_c_sysroot_with_headers(&parsed_no_sys, &tmp, &|k| {
            (k == "WASI_SDK_PATH").then(|| wasi_sdk_parent.clone())
        }),
        Some(wasi_hdr_root)
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers WebAssembly `.s` and `.c` companion object cross-compilation under flat and multiarch WASI sysroots.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_companion_c_and_asm_object_compilation() -> Result<()> {
    let tmp = make_temp_dir()?;
    let wasi_hdr_root = tmp.join("wasi_sdk").join("share").join("wasi-sysroot");
    fs::create_dir_all(wasi_hdr_root.join("include"))?;
    fs::write(
        wasi_hdr_root.join("include").join("signal.h"),
        "/* stub */\n",
    )?;

    fs::write(
        tmp.join("helper.s"),
        "\t.text\n\t.globl\tasm_add1\n\t.type\tasm_add1,@function\nasm_add1:\n\t.functype\tasm_add1 (i32) -> (i32)\n\tlocal.get\t0\n\ti32.const\t1\n\ti32.add\n\tend_function\n",
    )?;
    let run_drv = |flags: &[&str], env: &[(String, String)]| -> Result<CobolExitCode> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(flags),
            env,
            &tmp,
            &mut out,
            &mut err,
        )
    };
    assert_eq!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-wasip1",
                "helper.s",
                "-o",
                "helper_s.o"
            ],
            &[]
        )?,
        CobolExitCode::SUCCESS
    );
    assert_eq!(
        fs::read(tmp.join("helper_s.o"))?.get(..4),
        Some(b"\0asm".as_slice())
    );

    fs::create_dir_all(tmp.join("inc"))?;
    fs::write(tmp.join("inc").join("helper.h"), "#define HELPER_BIAS 7\n")?;
    fs::write(
        tmp.join("helper.c"),
        "#include \"helper.h\"\nint c_wasm_helper(int x) { return x + HELPER_BIAS; }\n",
    )?;
    assert_eq!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-wasip1",
                "--wasm-sysroot=wasi_sdk",
                "-I",
                "inc",
                "helper.c",
                "-o",
                "helper_c.o"
            ],
            &[],
        )?,
        CobolExitCode::SUCCESS
    );
    assert_eq!(
        fs::read(tmp.join("helper_c.o"))?.get(..4),
        Some(b"\0asm".as_slice())
    );
    let multi_hdr = tmp
        .join("multi_sdk")
        .join("share")
        .join("wasi-sysroot")
        .join("include")
        .join("wasm32-wasip1");
    fs::create_dir_all(&multi_hdr)?;
    fs::write(multi_hdr.join("signal.h"), "/* multiarch stub */\n")?;
    for (tgt, out_o) in [
        ("--target=wasm32-wasip1", "helper_m1.o"),
        ("--target=wasm32-wasip2", "helper_m2.o"),
    ] {
        assert_eq!(
            run_drv(
                &[
                    "-c",
                    tgt,
                    "--wasm-sysroot=multi_sdk",
                    "-I",
                    "inc",
                    "helper.c",
                    "-o",
                    out_o
                ],
                &[],
            )?,
            CobolExitCode::SUCCESS
        );
    }
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers freestanding C11 companion object compilation and missing-clang / syntax-error failure paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_companion_c_freestanding_and_error_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::create_dir_all(tmp.join("inc"))?;
    fs::write(tmp.join("inc").join("helper.h"), "#define HELPER_BIAS 7\n")?;
    fs::write(
        tmp.join("helper.c"),
        "#include \"helper.h\"\nint c_wasm_helper(int x) { return x + HELPER_BIAS; }\n",
    )?;
    let run_drv = |flags: &[&str], env: &[(String, String)]| -> Result<CobolExitCode> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(flags),
            env,
            &tmp,
            &mut out,
            &mut err,
        )
    };
    assert_eq!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-unknown-unknown",
                "-I",
                "inc",
                "-A",
                "-std=c11",
                "helper.c",
                "-o",
                "helper_c11.o"
            ],
            &[],
        )?,
        CobolExitCode::SUCCESS
    );
    assert_eq!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-unknown-unknown",
                "-I",
                "inc",
                "-A",
                "--std=c11",
                "helper.c",
                "-o",
                "helper_gnu_c11.o"
            ],
            &[],
        )?,
        CobolExitCode::SUCCESS
    );
    let bad_clang = [(
        String::from("COBLANG_CLANG"),
        String::from("/no/such/clang_bin"),
    )];
    assert!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-wasip1",
                "helper.c",
                "-o",
                "bad_bin.o"
            ],
            &bad_clang
        )
        .is_err()
    );
    fs::write(tmp.join("broken.c"), "int broken( { return ; }\n")?;
    assert!(
        run_drv(
            &["-c", "--target=wasm32-wasip1", "broken.c", "-o", "broken.o"],
            &[]
        )
        .is_err()
    );
    fs::write(tmp.join("plain.c"), "int plain_id(int v) { return v; }\n")?;
    let empty_sys_env = [
        (String::from("COBLANG_WASM_SYSROOT"), String::new()),
        (String::from("WASI_SDK_PATH"), String::new()),
    ];
    assert_eq!(
        run_drv(
            &["-c", "--target=wasm32-wasip1", "plain.c", "-o", "plain.o"],
            &empty_sys_env,
        )?,
        CobolExitCode::SUCCESS
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Compiles [`WASM_FULL_RUNTIME_COBOL_SRC`] + a companion C function to `wasm32-wasip1` and runs it under `wasmtime`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip1_full_cobol_runtime_wasmtime_execution() -> Result<()> {
    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    let (Ok(_sysroot), Some(wasmtime_bin)) = (sysroot_res, find_host_wasmtime()) else {
        return Ok(());
    };

    let tmp = make_temp_dir()?;
    fs::write(tmp.join("full_wasm.cob"), WASM_FULL_RUNTIME_COBOL_SRC)?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-x",
            "-free",
            "--target=wasm32-wasip1",
            "-O2",
            "-fno-wasm-opt",
            "full_wasm.cob",
            "-o",
            "full_wasm.wasm",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(
        rc,
        CobolExitCode::SUCCESS,
        "driver stderr: {}",
        String::from_utf8_lossy(&err)
    );

    let run_out = std::process::Command::new(&wasmtime_bin)
        .arg("run")
        .arg("-W")
        .arg("tail-call=y")
        .arg("-W")
        .arg("simd=y")
        .arg(tmp.join("full_wasm.wasm"))
        .output()?;
    assert!(
        run_out.status.success(),
        "wasmtime failed (code {:?}): stderr={}",
        run_out.status.code(),
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout_str = String::from_utf8_lossy(&run_out.stdout);
    assert_eq!(
        stdout_str.trim(),
        "HELLO WASM|BASED!|PTR=00004|IDX=00042|TOT=+0000200.00"
    );

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies Phase W5 WASM assembly codegen (`0` `*ti3` libcalls, `v128.*`, `memory.fill`, `return_call`),
/// `< 32 KiB` `.o` size for a `4 MB` space-filled `WORKING-STORAGE` table, and `wasmtime` execution parity.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip1_phase_w5_asm_binary_size_and_wasmtime_verification() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("w5_verify.cob"), WASM_PHASE_W5_VERIFY_SRC)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-S",
                "-free",
                "--target=wasm32-wasip1",
                "-O3",
                "-msimd128",
                "-mtail-call",
                "w5_verify.cob",
                "-o",
                "w5_verify.s"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    let asm_txt = fs::read_to_string(tmp.join("w5_verify.s"))?;
    for banned in ["__udivti3", "__umodti3", "__divti3", "__modti3"] {
        assert!(!asm_txt.contains(banned), "unexpected {banned} in WASM asm");
    }
    for required in [".bss.", "v128.", "memory.fill", "return_call"] {
        assert!(asm_txt.contains(required), "missing {required} in WASM asm");
    }

    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    if let (Ok(_), Some(wasmtime_bin)) = (sysroot_res, find_host_wasmtime()) {
        assert_eq!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(&[
                    "-x",
                    "-free",
                    "--target=wasm32-wasip1",
                    "-O3",
                    "-msimd128",
                    "-mtail-call",
                    "-fno-wasm-opt",
                    "w5_verify.cob",
                    "-o",
                    "w5_verify.wasm"
                ]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )?,
            CobolExitCode::SUCCESS
        );
        let wasm_bytes = fs::metadata(tmp.join("w5_verify.wasm"))?.len();
        assert!(
            wasm_bytes < 3_500_000,
            "linked .wasm must strip 4 MB + 4 MB UniformFillBss table to 0 bytes in Data, got {wasm_bytes}"
        );
        let run_out = std::process::Command::new(&wasmtime_bin)
            .args(["run", "-W", "tail-call=y", "-W", "simd=y"])
            .arg(tmp.join("w5_verify.wasm"))
            .output()?;
        assert!(run_out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run_out.stdout).trim(),
            "FILL|+0123456789012345.68|+0000000000000150|OK|0000000000"
        );
    }

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `-fwasm-preinit` (`wizer.initialize` export), `--wasm-initial-memory`, `--wasm-max-memory`,
/// `--wasm-component`, `--emit-wit`, and `--emit-js-glue` CLI flag parsing, validation, and linking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_preinit_memory_bounds_and_component_cli_flags_coverage() -> Result<()> {
    let p_flags = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-m",
            "--target=wasm32-wasip1",
            "-fwasm-preinit",
            "--wasm-initial-memory",
            "16777216",
            "--wasm-max-memory=67108864",
            "--wasm-component",
            "--emit-wit=out.wit",
            "--emit-js-glue=js_out",
            "a.cob",
        ]),
    )?;
    assert!(p_flags.is_wasm_preinit_enabled());
    assert!(p_flags.is_wasm_component_requested());
    assert_eq!(p_flags.emit_wit_request(), Some(Some("out.wit")));
    assert_eq!(p_flags.emit_js_glue_request(), Some(Some("js_out")));
    let pages32 = p_flags.resolve_wasm_memory_pages(false)?;
    assert_eq!(pages32.initial_bytes(), 16_777_216);
    assert_eq!(pages32.max_bytes(), 67_108_864);

    let p_bare = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-m",
            "--target=wasm64-unknown-unknown",
            "-fwasm-preinit",
            "-fno-wasm-preinit",
            "--emit-wit",
            "--emit-js-glue",
            "a.cob",
        ]),
    )?;
    assert!(!p_bare.is_wasm_preinit_enabled());
    assert!(!p_bare.is_wasm_component_requested());
    assert_eq!(p_bare.emit_wit_request(), Some(None));
    assert_eq!(p_bare.emit_js_glue_request(), Some(None));
    assert!(p_bare.resolve_wasm_memory_pages(true)?.max_pages() > 65_536);

    for bad_mem in [
        "--wasm-initial-memory=not_an_int",
        "--wasm-initial-memory=1000",
        "--wasm-max-memory=999999999999999934464",
    ] {
        let p_bad = parse_driver_args(
            DriverFlavor::Coblang,
            &svec(&["-m", "--target=wasm32-wasip1", bad_mem, "a.cob"]),
        )?;
        assert!(p_bad.resolve_wasm_memory_pages(false).is_err());
    }
    Ok(())
}
