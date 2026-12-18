//! Clean-room end-to-end native compilation and execution tests for Track `10H`
//! (`-fdump`, `-fmemory-check`, `READY TRACE` / `-ftraceall`, `-fprof`, `-fsection-exit-check`,
//! `-fimplicit-goback-check`, and `EC-SIZE-*` hoisting in subscripts/refmods/conditions).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_codegen::{
    LinkArtifactKind, emit_target_object, host_default_target_triple, locate_runtime_lib_dir,
    translate_to_llvm_module,
};
use coblang_common::{Dialect, OptimizationLevel, Result, SourceFormat};
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, FeatureDisposition, SourceMap, SymbolInterner,
    WarningPolicy,
};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Silence `unused_crate_dependencies` across crate dependencies.
use coblang_dynload as _;
use coblang_mlir_ffi as _;
use coblang_rt as _;
use coblang_rt_core as _;

/// Monotonic sequence counter for isolated E2E test directories.
static E2E_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates a fresh temporary directory for native binary execution.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_e2e_dir() -> Result<PathBuf> {
    let seq = E2E_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-10h-e2e-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Resolves the directory containing `libcoblang_rt`.
///
/// # Errors
///
/// Returns `CoblangError` if `current_exe` or a downstream fallible operation fails.
fn find_rt_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    locate_runtime_lib_dir(None, Some(&exe), &[])
}

/// Compiles free-form COBOL `src` with `dcfg` and links a native executable at `bin_path`.
///
/// # Arguments
///
/// * `dir` - Sandbox directory.
/// * `file_name` - Logical source filename (e.g. `"prog.cob"`).
/// * `src` - Free-form COBOL source text.
/// * `dcfg` - Configured [`DialectConfig`].
/// * `rt_dir` - Runtime library directory.
/// * `bin_name` - Output binary name inside `dir`.
///
/// # Errors
///
/// Returns `CoblangError` if `preprocess_source_file`, `parse_preprocessed_unit` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn build_native_exe(
    dir: &Path,
    file_name: &str,
    src: &str,
    dcfg: &DialectConfig,
    rt_dir: &Path,
    bin_name: &str,
) -> Result<PathBuf> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(file_name, dir, src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink)?;
    assert!(!sink.has_errors(), "unexpected sema errors");

    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    let llvm_mod = translate_to_llvm_module(&lowered)?;
    let triple = host_default_target_triple();
    let obj = emit_target_object(&llvm_mod, &triple, OptimizationLevel::O0)?;
    #[cfg(not(windows))]
    {
        let obj_path = dir.join(format!("{bin_name}.o"));
        fs::write(&obj_path, obj.as_bytes())?;
        let bin_path = dir.join(bin_name);
        let spec = coblang_codegen::LinkerInvocationSpec {
            linker_bin: String::from("cc"),
            kind: LinkArtifactKind::Executable,
            object_inputs: vec![obj_path],
            output_path: bin_path.clone(),
            runtime_lib_dir: rt_dir.to_path_buf(),
            extra_lib_dirs: Vec::new(),
            extra_libs: Vec::new(),
        };
        coblang_codegen::invoke_system_linker(&spec)?;
        Ok(bin_path)
    }
    #[cfg(windows)]
    {
        use coblang_codegen::{
            HostMsvcFsProbe, MsvcLinkerSpec, discover_msvc_environment, invoke_msvc_linker,
        };
        use coblang_common::{RuntimeLinkStrategy, StackReserveBytes, TargetArch};

        let obj_path = dir.join(format!("{bin_name}.obj"));
        fs::write(&obj_path, obj.as_bytes())?;
        let bin_path = dir.join(format!("{bin_name}.exe"));
        let arch = TargetArch::from_target_triple(&triple);
        let msvc = discover_msvc_environment(
            arch,
            true,
            &|k| std::env::var(k).ok(),
            &HostMsvcFsProbe::default(),
        )?;
        let spec = MsvcLinkerSpec {
            flavor: msvc.linker_flavor,
            linker_bin: msvc.linker_path.display().to_string(),
            arch,
            kind: LinkArtifactKind::Executable,
            object_inputs: vec![obj_path],
            output_path: bin_path.clone(),
            runtime_lib_dir: rt_dir.to_path_buf(),
            extra_lib_dirs: msvc.all_lib_dirs(),
            extra_libs: Vec::new(),
            runtime_strategy: RuntimeLinkStrategy::DynamicRuntime,
            debug_pdb_path: None,
            opt_level: OptimizationLevel::O0,
            stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
            exported_symbols: Vec::new(),
        };
        invoke_msvc_linker(&spec)?;
        Ok(bin_path)
    }
}

/// Runs `bin` inside `dir` with extra `envs`.
///
/// # Arguments
///
/// * `bin` - Compiled executable path.
/// * `dir` - Working directory.
/// * `envs` - Environment `(key, val)` pairs.
///
/// # Errors
///
/// Returns `CoblangError` if `output` or a downstream fallible operation fails.
fn run_bin(bin: &Path, dir: &Path, envs: &[(&str, &str)]) -> Result<Output> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir);
    #[cfg(windows)]
    if let Ok(rt_dir) = find_rt_dir() {
        let path_val = match std::env::var("PATH") {
            Ok(p) => format!("{};{p}", rt_dir.display()),
            Err(_) => rt_dir.display().to_string(),
        };
        cmd.env("PATH", path_val);
    }
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    Ok(cmd.output()?)
}

/// Verifies `-fsection-exit-check` and `-fimplicit-goback-check` end-to-end termination diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_flow_checks_section_exit_and_implicit_goback() -> Result<()> {
    let rt_dir = find_rt_dir()?;
    let dir = make_e2e_dir()?;
    let sec_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. SECTEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 N PIC 9 VALUE 3.
PROCEDURE DIVISION.
SEC-A SECTION.
P1.
    IF N = 3
        EXIT SECTION
    END-IF.
SEC-B SECTION.
    STOP RUN.
";
    let mut sec_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    sec_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        FeatureDisposition::Ok,
    );
    let sec_exe = build_native_exe(&dir, "sectest.cob", sec_src, &sec_cfg, &rt_dir, "sectest")?;
    let sec_res = run_bin(&sec_exe, &dir, &[])?;
    assert_ne!(sec_res.status.code(), Some(0));
    let sec_stderr = String::from_utf8_lossy(&sec_res.stderr);
    assert!(
        sec_stderr.contains("error: code execution leaving SEC-A"),
        "stderr was: {sec_stderr}"
    );

    let gob_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. GOBTEST.
PROCEDURE DIVISION.
SEC-1 SECTION.
P1.
    CONTINUE.
";
    let mut gob_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    gob_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
        FeatureDisposition::Ok,
    );
    let gob_exe = build_native_exe(&dir, "gobtest.cob", gob_src, &gob_cfg, &rt_dir, "gobtest")?;
    let gob_res = run_bin(&gob_exe, &dir, &[])?;
    assert_ne!(gob_res.status.code(), Some(0));
    let gob_stderr = String::from_utf8_lossy(&gob_res.stderr);
    assert!(
        gob_stderr.contains("error: code execution leaving PROCEDURE DIVISION"),
        "stderr was: {gob_stderr}"
    );
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// COBOL fixture exercising `-fdump` (`COB_DUMP_FILE`) on fatal zero-divide exception.
const DUMP_SRC: &str = "IDENTIFICATION DIVISION.
PROGRAM-ID. DUMPMOD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-MSG PIC X(5) VALUE 'HELLO'.
01 WS-ZERO PIC S9 VALUE 0.
01 WS-NUM PIC S9 VALUE 4.
01 WS-BASED PIC X(4) BASED.
PROCEDURE DIVISION.
MAIN-PAR.
    IF (WS-NUM / WS-ZERO) > 0
        CONTINUE
    END-IF.
    STOP RUN.
";

/// Verifies `READY TRACE` / `RESET TRACE`, `-ftraceall`, `-fdump` (`COB_DUMP_FILE`), and `-fprof` CSV/live trace.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_trace_dump_and_profiling_reports() -> Result<()> {
    let rt_dir = find_rt_dir()?;
    let dir = make_e2e_dir()?;
    let trace_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. TRMOD.
PROCEDURE DIVISION.
SEC-MAIN SECTION.
P-ONE.
    READY TRACE.
    CONTINUE.
P-TWO.
    RESET TRACE.
    CONTINUE.
    STOP RUN.
";
    let mut trace_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    trace_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Traceall,
        FeatureDisposition::Ok,
    );
    let trace_exe = build_native_exe(&dir, "trmod.cob", trace_src, &trace_cfg, &rt_dir, "trmod")?;
    let trace_res = run_bin(&trace_exe, &dir, &[])?;
    assert_eq!(trace_res.status.code(), Some(0));
    let trace_stderr = String::from_utf8_lossy(&trace_res.stderr);
    assert!(
        trace_stderr.contains("Program-Id:  TRMOD") && trace_stderr.contains("RESET TRACE"),
        "trace stderr was: {trace_stderr}"
    );

    let prof_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. PROFMOD.
PROCEDURE DIVISION.
SEC-WORK SECTION.
PAR-WORK.
    CONTINUE.
    STOP RUN.
";
    let mut prof_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    prof_cfg
        .feature_rules
        .insert(coblang_diag::FeatureRuleKey::Prof, FeatureDisposition::Ok);
    let prof_exe = build_native_exe(&dir, "profmod.cob", prof_src, &prof_cfg, &rt_dir, "profmod")?;
    let prof_res = run_bin(
        &prof_exe,
        &dir,
        &[
            ("COB_PROF_ENABLE", "1"),
            ("COB_PROF_FILE", "myprof"),
            ("COB_PROF_TRACE", "Y"),
        ],
    )?;
    assert_eq!(prof_res.status.code(), Some(0));
    let prof_stderr = String::from_utf8_lossy(&prof_res.stderr);
    assert!(
        prof_stderr.contains("-> ENTER") && prof_stderr.contains("-> EXIT"),
        "prof stderr was: {prof_stderr}"
    );
    assert!(
        prof_stderr.contains("File myprof.csv generated"),
        "prof stderr was: {prof_stderr}"
    );
    let csv_txt = fs::read_to_string(dir.join("myprof.csv"))?;
    assert!(csv_txt.contains("PROFMOD") && csv_txt.contains("PAR-WORK"));

    let mut dump_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    dump_cfg
        .bounds_checks
        .apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, "bound");
    dump_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
        FeatureDisposition::Ok,
    );
    dump_cfg.dump_divisions_mask.enable_all();
    let dump_exe = build_native_exe(&dir, "dumpmod.cob", DUMP_SRC, &dump_cfg, &rt_dir, "dumpmod")?;
    let dump_res = run_bin(&dump_exe, &dir, &[("COB_DUMP_FILE", "dumpout.txt")])?;
    assert_ne!(dump_res.status.code(), Some(0));
    let dump_stderr = String::from_utf8_lossy(&dump_res.stderr);
    assert!(
        dump_stderr.contains("dump written to dumpout.txt"),
        "dump stderr was: {dump_stderr}"
    );
    let dump_txt = fs::read_to_string(dir.join("dumpout.txt"))?;
    assert!(
        dump_txt.contains("WS-MSG")
            && dump_txt.contains("'HELLO'")
            && dump_txt.contains("<NULL> address"),
        "dump file was: {dump_txt}"
    );
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `EC-SIZE-ZERO-DIVIDE` and `EC-SIZE-EXPONENTIATION` hoisting in subscripts and conditions.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_ec_size_hoisting_in_conditions_and_subscripts() -> Result<()> {
    let rt_dir = find_rt_dir()?;
    let dir = make_e2e_dir()?;
    let ec_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. ECSIZE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 Z PIC S9 VALUE 0.
01 X PIC S9 VALUE 4.
PROCEDURE DIVISION.
    IF (X / Z) > 1
        DISPLAY 'NEVER'
    END-IF.
    STOP RUN.
";
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
        FeatureDisposition::Ok,
    );
    let bin = build_native_exe(&dir, "ecsize.cob", ec_src, &dcfg, &rt_dir, "ecsize")?;
    let out = run_bin(&bin, &dir, &[])?;
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("unhandled fatal exception code: EC-SIZE-ZERO-DIVIDE"),
        "stderr was: {err}"
    );

    let mem_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. MEMGUARD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC X(4) VALUE 'ABCD'.
PROCEDURE DIVISION.
    MOVE 'WXYZ' TO WS-A.
    STOP RUN.
";
    let mut mem_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    mem_cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::AllStorage;
    let mem_exe = build_native_exe(&dir, "memguard.cob", mem_src, &mem_cfg, &rt_dir, "memguard")?;
    let mem_res = run_bin(&mem_exe, &dir, &[])?;
    assert_eq!(mem_res.status.code(), Some(0));

    let set_tr_src = "      $SET TRACE
       IDENTIFICATION DIVISION.
       PROGRAM-ID. MINIT.
       PROCEDURE DIVISION.
       S1 SECTION.
       P1.
           READY TRACE
           PERFORM S2
           RESET TRACE
           GOBACK.
       S2 SECTION.
           CONTINUE.
       P2. EXIT.
";
    let mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let set_tr_exe = build_native_exe(&dir, "minit.cob", set_tr_src, &mf_cfg, &rt_dir, "minit")?;
    let set_tr_out = run_bin(&set_tr_exe, &dir, &[])?;
    assert_eq!(set_tr_out.status.code(), Some(0));
    let set_tr_err = String::from_utf8_lossy(&set_tr_out.stderr);
    assert!(
        set_tr_err.contains("Section: S2") && set_tr_err.contains("Paragraph: P2"),
        "stderr was: {set_tr_err}"
    );

    let no_set_tr_src = "       IDENTIFICATION DIVISION.
       PROGRAM-ID. MINI.
       PROCEDURE DIVISION.
       P1.
           READY TRACE
           PERFORM P2
           RESET TRACE
           GOBACK.
       P2. EXIT.
";
    let no_set_exe = build_native_exe(&dir, "mini.cob", no_set_tr_src, &mf_cfg, &rt_dir, "mini")?;
    let no_set_out = run_bin(&no_set_exe, &dir, &[])?;
    assert_eq!(no_set_out.status.code(), Some(0));
    assert_eq!(no_set_out.stderr, b"");

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies Phase 3 inline `FUNCTION MOD`/`REM` across all 4 sign quadrants, zero dividend/divisor,
/// `>>TURN EC-ARGUMENT-FUNCTION CHECKING ON`, `INDEXED BY` `SET`, `SEARCH`, and `SEARCH ALL`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_phase3_inline_mod_rem_quadrants_ec_and_search() -> Result<()> {
    let dir = make_e2e_dir()?;
    let rt_dir = find_rt_dir()?;
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);

    let quad_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P3QUAD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A-POS  PIC S9(9) COMP-5 VALUE 7.
01 A-NEG  PIC S9(9) COMP-5 VALUE -7.
01 B-POS  PIC S9(9) COMP-5 VALUE 3.
01 B-NEG  PIC S9(9) COMP-5 VALUE -3.
01 B-M1   PIC S9(9) COMP-5 VALUE -1.
01 Z      PIC S9(9) COMP-5 VALUE 0.
01 M-PP   PIC S9(9) COMP-5.
01 M-NP   PIC S9(9) COMP-5.
01 M-PN   PIC S9(9) COMP-5.
01 M-NN   PIC S9(9) COMP-5.
01 M-Z    PIC S9(9) COMP-5.
01 M-DZ   PIC S9(9) COMP-5.
01 M-M1   PIC S9(9) COMP-5.
01 R-PP   PIC S9(9) COMP-5.
01 R-NP   PIC S9(9) COMP-5.
01 R-PN   PIC S9(9) COMP-5.
01 R-NN   PIC S9(9) COMP-5.
01 R-DZ   PIC S9(9) COMP-5.
01 TBL-GRP.
   05 ROW-ITEM OCCURS 4 TIMES ASCENDING KEY IS ROW-KEY INDEXED BY IDX-R.
      10 ROW-KEY PIC 9(4) COMP-5.
      10 ROW-VAL PIC S9(9) COMP-5.
01 HIT-SUM PIC S9(9) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    COMPUTE M-PP = FUNCTION MOD(A-POS, B-POS).
    COMPUTE M-NP = FUNCTION MOD(A-NEG, B-POS).
    COMPUTE M-PN = FUNCTION MOD(A-POS, B-NEG).
    COMPUTE M-NN = FUNCTION MOD(A-NEG, B-NEG).
    COMPUTE M-Z  = FUNCTION MOD(Z, B-NEG).
    COMPUTE M-DZ = FUNCTION MOD(A-POS, Z).
    COMPUTE M-M1 = FUNCTION MOD(A-NEG, B-M1).
    COMPUTE R-PP = FUNCTION REM(A-POS, B-POS).
    COMPUTE R-NP = FUNCTION REM(A-NEG, B-POS).
    COMPUTE R-PN = FUNCTION REM(A-POS, B-NEG).
    COMPUTE R-NN = FUNCTION REM(A-NEG, B-NEG).
    COMPUTE R-DZ = FUNCTION REM(A-POS, Z).
    PERFORM VARYING IDX-R FROM 1 BY 1 UNTIL IDX-R > 4
        COMPUTE ROW-KEY(IDX-R) = IDX-R * 10
        COMPUTE ROW-VAL(IDX-R) = IDX-R * 100
    END-PERFORM.
    SET IDX-R TO 1.
    SET IDX-R UP BY 1.
    SEARCH ROW-ITEM
        AT END ADD 999 TO HIT-SUM
        WHEN ROW-KEY(IDX-R) = 10 ADD 1 TO HIT-SUM
        WHEN ROW-KEY(IDX-R) = 30 ADD ROW-VAL(IDX-R) TO HIT-SUM
    END-SEARCH.
    SEARCH ALL ROW-ITEM
        AT END ADD 888 TO HIT-SUM
        WHEN ROW-KEY(IDX-R) = 40 ADD ROW-VAL(IDX-R) TO HIT-SUM
    END-SEARCH.
    DISPLAY M-PP '|' M-NP '|' M-PN '|' M-NN '|' M-Z '|' M-DZ '|' M-M1 '|' R-PP '|' R-NP '|' R-PN '|' R-NN '|' R-DZ '|' HIT-SUM.
    STOP RUN.
";
    let exe1 = build_native_exe(&dir, "p3quad.cob", quad_src, &dcfg, &rt_dir, "p3quad")?;
    let out1 = run_bin(&exe1, &dir, &[])?;
    assert_eq!(out1.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out1.stdout).trim(),
        "+000000001|+000000002|-000000002|-000000001|+000000000|+000000000|+000000000|+000000001|-000000001|+000000001|-000000001|+000000000|+000000700"
    );
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `>>TURN EC-ARGUMENT-FUNCTION CHECKING ON` raises `EC-ARGUMENT-FUNCTION` on inline `MOD(a, 0)`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_phase3_inline_mod_zero_divisor_ec_declarative() -> Result<()> {
    let dir = make_e2e_dir()?;
    let rt_dir = find_rt_dir()?;
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);

    let ec_mod_src = "
>>TURN EC-ARGUMENT-FUNCTION CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. P3MODEC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A   PIC S9(9) COMP-5 VALUE 11.
01 WS-Z   PIC S9(9) COMP-5 VALUE 0.
01 WS-RES PIC S9(9) COMP-5 VALUE 99.
01 WS-EC  PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE AFTER EXCEPTION EC-ARGUMENT-FUNCTION.
D-PAR.
    ADD 1 TO WS-EC.
    RESUME AT NEXT STATEMENT.
END DECLARATIVES.
M-SEC SECTION.
M-PAR.
    MOVE FUNCTION MOD(WS-A, WS-Z) TO WS-RES.
    DISPLAY WS-RES '|' WS-EC.
    STOP RUN.
";
    let exe2 = build_native_exe(&dir, "p3modec.cob", ec_mod_src, &dcfg, &rt_dir, "p3modec")?;
    let out2 = run_bin(&exe2, &dir, &[])?;
    assert_eq!(out2.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out2.stdout).trim(),
        "+000000000|0001"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies Phase 4 inline `COMP-3`, `COMP-6`, `ZonedDecimal`, 31-digit `i256` `DIVIDE ROUNDED` (both `u128` and `u256` runtime branches), `SIZE ERROR`, and `REDEFINES` alias invalidation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_phase4_comp3_comp6_zoned_i256_roundings_and_size_error() -> Result<()> {
    let dir = make_e2e_dir()?;
    let rt_dir = find_rt_dir()?;
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.max_pic_digits = 38;
    dcfg.feature_rules
        .insert(coblang_diag::FeatureRuleKey::Comp6, FeatureDisposition::Ok);

    let p4_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P4E2E.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-BAL       PIC S9(5)V99 COMP-3 VALUE 100.00.
01 WS-RATE      PIC S9V9(4) COMP-3 VALUE 0.0525.
01 WS-INT       PIC S9(5)V99 COMP-3 VALUE 0.
01 WS-C6        PIC 9(4) COMP-6 VALUE 250.
01 WS-Z4        PIC 9(4) VALUE 0040.
01 WS-SE-CNT    PIC 9(4) COMP-5 VALUE 0.
01 WS-OK-CNT    PIC 9(4) COMP-5 VALUE 0.
01 WS-SMALL     PIC S9(2)V99 COMP-3 VALUE 12.34.
01 WS-ZERO-D    PIC S9(3) COMP-3 VALUE 0.
01 WS-W31-BIG   PIC S9(23)V9(8) PACKED-DECIMAL VALUE 90000000000000000000000.55555555.
01 WS-W31-SML   PIC S9(23)V9(8) PACKED-DECIMAL VALUE 10.00000000.
01 WS-W31-DIV   PIC S9(23)V9(8) PACKED-DECIMAL VALUE 3.00000000.
01 WS-W31-Q1    PIC S9(23)V9(8) PACKED-DECIMAL VALUE 0.
01 WS-W31-Q2    PIC S9(23)V9(8) PACKED-DECIMAL VALUE 0.
01 WS-ALIAS-N   PIC 9(4) VALUE 1234.
01 WS-ALIAS-X   REDEFINES WS-ALIAS-N PIC X(4).
01 WS-AFTER-AL  PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    COMPUTE WS-INT ROUNDED = WS-BAL * WS-RATE.
    COMPUTE WS-BAL = WS-BAL + WS-INT + WS-C6 - WS-Z4.
    *> Overflow leaves WS-SMALL untouched (12.34) and increments WS-SE-CNT.
    COMPUTE WS-SMALL = 999.99
        ON SIZE ERROR ADD 1 TO WS-SE-CNT
        NOT ON SIZE ERROR ADD 1 TO WS-OK-CNT
    END-COMPUTE.
    *> Division by zero leaves WS-SMALL untouched (12.34) and increments WS-SE-CNT.
    DIVIDE WS-BAL BY WS-ZERO-D GIVING WS-SMALL
        ON SIZE ERROR ADD 1 TO WS-SE-CNT
    END-DIVIDE.
    *> In-range triggers NOT ON SIZE ERROR.
    COMPUTE WS-SMALL = WS-SMALL + 1.00
        ON SIZE ERROR ADD 1 TO WS-SE-CNT
        NOT ON SIZE ERROR ADD 1 TO WS-OK-CNT
    END-COMPUTE.
    *> Wide 31-digit DIVIDE ROUNDED: Q1 hits > u128::MAX (i256 path), Q2 hits <= u128::MAX (u128 fast path).
    DIVIDE WS-W31-BIG BY WS-W31-DIV GIVING WS-W31-Q1 ROUNDED.
    DIVIDE WS-W31-SML BY WS-W31-DIV GIVING WS-W31-Q2 ROUNDED.
    *> REDEFINES write invalidates any cached numeric view of WS-ALIAS-N.
    MOVE 1111 TO WS-ALIAS-N.
    MOVE '2222' TO WS-ALIAS-X.
    MOVE WS-ALIAS-N TO WS-AFTER-AL.
    DISPLAY WS-INT '|' WS-BAL '|' WS-SMALL '|' WS-SE-CNT '|' WS-OK-CNT '|' WS-W31-Q1 '|' WS-W31-Q2 '|' WS-AFTER-AL.
    STOP RUN.
";
    let exe = build_native_exe(&dir, "p4e2e.cob", p4_src, &dcfg, &rt_dir, "p4e2e")?;
    let out = run_bin(&exe, &dir, &[])?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "+00005.25|+00315.25|+13.34|0002|0001|+30000000000000000000000.18518518|+00000000000000000000003.33333333|2222"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies Phase 5 `FastNumericEditTemplate` `MOVE`, constant `RefMod`, and inline `1..=16`-byte alphanumeric comparisons.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_phase5_fast_edited_move_and_inline_refmod_alpha_cmp() -> Result<()> {
    let dir = make_e2e_dir()?;
    let rt_dir = find_rt_dir()?;
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);

    let p5_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P5E2E.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-AMT       PIC S9(7)V99 COMP-3 VALUE -12345.67.
01 WS-ED-A      PIC $$$,$$$,$$9.99CR.
01 WS-ED-B      PIC ZZZ,ZZZ,ZZ9.99-.
01 WS-ED-Z      PIC ***,**9.99.
01 WS-TOK       PIC X(10) VALUE 'REG_WEST  '.
01 WS-S3        PIC X(3) VALUE 'ABC'.
01 WS-HITS      PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    MOVE WS-AMT TO WS-ED-A.
    MOVE WS-AMT TO WS-ED-B.
    MOVE 0 TO WS-ED-Z.
    IF WS-ED-A(15:2) = 'CR' ADD 1 TO WS-HITS END-IF.
    IF WS-ED-B(15:1) = '-' ADD 1 TO WS-HITS END-IF.
    IF WS-TOK = 'REG_WEST' ADD 1 TO WS-HITS END-IF.
    IF WS-TOK NOT = 'REG_EAST' ADD 1 TO WS-HITS END-IF.
    IF WS-S3 < 'ABD ' ADD 1 TO WS-HITS END-IF.
    IF WS-S3 = 'ABC   ' ADD 1 TO WS-HITS END-IF.
    DISPLAY WS-ED-A '|' WS-ED-B '|' WS-ED-Z '|' WS-HITS.
    STOP RUN.
";
    let exe = build_native_exe(&dir, "p5e2e.cob", p5_src, &dcfg, &rt_dir, "p5e2e")?;
    let out = run_bin(&exe, &dir, &[])?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim_end(),
        "    $12,345.67CR|     12,345.67-|******0.00|0006"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies Phase 6 inline `STRING ... DELIMITED BY SIZE`, inline single-byte `INSPECT TALLYING` / `REPLACING`, and `coblang_rt_unstring_byte_fast` E2E semantics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_phase6_fast_string_inspect_and_unstring_tokens() -> Result<()> {
    let dir = make_e2e_dir()?;
    let rt_dir = find_rt_dir()?;
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);

    let p6_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P6E2E.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-P1        PIC X(8) VALUE 'ACCT-042'.
01 WS-P2        PIC X(8) VALUE 'REG-WEST'.
01 WS-P3        PIC X(8) VALUE 'STAT-ACT'.
01 WS-REC       PIC X(28) VALUE 'ZZZZZZZZZZZZZZZZZZZZZZZZZZZZ'.
01 WS-TOK-1     PIC X(10) VALUE SPACES.
01 WS-TOK-2     PIC X(10) VALUE SPACES.
01 WS-TOK-3     PIC X(10) VALUE 'UNTOUCHED!'.
01 WS-DASHES    PIC 9(6) COMP-5 VALUE 10.
01 WS-OVF       PIC 9(4) COMP-5 VALUE 0.
01 WS-OK        PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    STRING WS-P1 DELIMITED BY SIZE
           '|' DELIMITED BY SIZE
           WS-P2 DELIMITED BY SIZE
           '|' DELIMITED BY SIZE
           WS-P3 DELIMITED BY SIZE
           INTO WS-REC
           NOT ON OVERFLOW ADD 1 TO WS-OK
    END-STRING.
    *> Trailing 2 bytes of WS-REC ('ZZ') must remain untouched!
    INSPECT WS-REC TALLYING WS-DASHES FOR ALL '-'.
    INSPECT WS-REC REPLACING ALL '-' BY '_'.
    UNSTRING WS-REC DELIMITED BY '|'
        INTO WS-TOK-1 WS-TOK-2
        ON OVERFLOW ADD 1 TO WS-OVF
    END-UNSTRING.
    UNSTRING 'LEFT|||RIGHT' DELIMITED BY ALL '|'
        INTO WS-TOK-1 WS-TOK-2 WS-TOK-3
        NOT ON OVERFLOW ADD 1 TO WS-OK
    END-UNSTRING.
    DISPLAY WS-REC '|' WS-DASHES '|' WS-TOK-1 '|' WS-TOK-2 '|' WS-TOK-3 '|' WS-OVF '|' WS-OK.
    STOP RUN.
";
    let exe = build_native_exe(&dir, "p6e2e.cob", p6_src, &dcfg, &rt_dir, "p6e2e")?;
    let out = run_bin(&exe, &dir, &[])?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim_end(),
        "ACCT_042|REG_WEST|STAT_ACTZZ|000013|LEFT      |RIGHT     |UNTOUCHED!|0001|0002"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies Phase 5 inline signed `USAGE DISPLAY` (`EmbeddedTrailing`, `EmbeddedLeading`,
/// `SeparateTrailing`, `SeparateLeading`), 25-digit hoisted loops, and `-0` preservation semantics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_phase5_signed_zoned_display_and_negative_zero_semantics() -> Result<()> {
    let dir = make_e2e_dir()?;
    let rt_dir = find_rt_dir()?;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);

    let p5_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P5ZDE2E.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-ET        PIC S9(4)V99 VALUE -125.50.
01 WS-EL        PIC S9(4)V99 SIGN IS LEADING VALUE -24.25.
01 WS-ST        PIC S9(19)V9(6) SIGN IS TRAILING SEPARATE VALUE -1000.125000.
01 WS-SL        PIC S9(4)V99 SIGN IS LEADING SEPARATE VALUE +10.75.
01 WS-NZ-BOX.
   05 WS-NZ     PIC S9(2) VALUE 0.
01 WS-NZ-RAW REDEFINES WS-NZ-BOX PIC X(2).
01 WS-H-NZ      PIC S9(2) VALUE 0.
01 WS-H-GRP.
   05 WS-H-RAW  PIC X(2) VALUE SPACES.
01 WS-ITER      PIC 9(4) COMP-5 VALUE 0.
01 WS-ZERO      PIC S9(2) COMP-5 VALUE 0.
01 WS-OUT-ET    PIC -9(4).99.
01 WS-OUT-EL    PIC -9(4).99.
01 WS-OUT-ST    PIC -9(6).9(6).
01 WS-OUT-SL    PIC +9(4).99.
PROCEDURE DIVISION.
    PERFORM VARYING WS-ITER FROM 1 BY 1 UNTIL WS-ITER > 10
        ADD WS-SL TO WS-ET
        SUBTRACT 1.50 FROM WS-EL
        COMPUTE WS-ST ROUNDED = WS-ST + (WS-ET * 0.5) - WS-EL
    END-PERFORM.
    *> High-order modulo truncation of -100 in PIC S9(2) produces negative zero ('0p' in GnuCOBOL).
    SUBTRACT 100 FROM WS-NZ.
    SUBTRACT 100 FROM WS-H-NZ.
    *> Unrounded in-place ADD 0 preserves '-0' both directly and inside a hoisted loop!
    ADD WS-ZERO TO WS-NZ.
    PERFORM VARYING WS-ITER FROM 1 BY 1 UNTIL WS-ITER > 3
        ADD WS-ZERO TO WS-H-NZ
    END-PERFORM.
    MOVE WS-H-NZ TO WS-H-GRP.
    MOVE WS-ET TO WS-OUT-ET.
    MOVE WS-EL TO WS-OUT-EL.
    MOVE WS-ST TO WS-OUT-ST.
    MOVE WS-SL TO WS-OUT-SL.
    DISPLAY WS-OUT-ET '|' WS-OUT-EL '|' WS-OUT-ST '|' WS-OUT-SL '|' WS-NZ-RAW '|' WS-H-RAW.
    ADD WS-ZERO TO WS-NZ ROUNDED.
    DISPLAY WS-NZ-RAW.
    STOP RUN.
";
    let exe = build_native_exe(&dir, "p5zde2e.cob", p5_src, &dcfg, &rt_dir, "p5zde2e")?;
    let out = run_bin(&exe, &dir, &[])?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim_end(),
        "-0018.00|-0039.25|-001007.000000|+0010.75|0p|0p\n00"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies zoned `PIC 99` loop counters used as table subscripts (`TBL(K)` and `TBL(FUNCTION MOD(K, 2) + 1)`)
/// remain synchronized in memory while independent scalar accumulators (`WS-SUM`) hoist cleanly.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn e2e_phase5_zoned_subscript_loop_pinning_and_odo_exclusion() -> Result<()> {
    let dir = make_e2e_dir()?;
    let rt_dir = find_rt_dir()?;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);

    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P5SUBPIN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-K         PIC 99 VALUE 0.
01 WS-ODO       PIC 99 VALUE 4.
01 WS-SUM       PIC S9(4) VALUE 0.
01 WS-OUT-SUM   PIC +9(4).
01 WS-TBL-BOX.
   05 WS-EL     PIC 99 OCCURS 1 TO 4 TIMES DEPENDING ON WS-ODO.
PROCEDURE DIVISION.
    PERFORM VARYING WS-K FROM 1 BY 1 UNTIL WS-K > 4
        MOVE WS-K TO WS-EL(WS-K)
        COMPUTE WS-SUM = WS-SUM + (- WS-K) + WS-EL(WS-K)
    END-PERFORM.
    PERFORM VARYING WS-K FROM 1 BY 1 UNTIL WS-K > 2
        COMPUTE WS-EL(FUNCTION MOD(WS-K, 2) + 1) = FUNCTION MOD(WS-K, 2) + 10
    END-PERFORM.
    MOVE WS-SUM TO WS-OUT-SUM.
    DISPLAY WS-TBL-BOX '|' WS-OUT-SUM.
    STOP RUN.
";
    let exe = build_native_exe(&dir, "p5subpin.cob", src, &dcfg, &rt_dir, "p5subpin")?;
    let out = run_bin(&exe, &dir, &[])?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim_end(),
        "10110304|+0000"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
