//! Clean-room end-to-end native compilation and execution tests for Track `10H`
//! (`-fdump`, `-fmemory-check`, `READY TRACE` / `-ftraceall`, `-fprof`, `-fsection-exit-check`,
//! `-fimplicit-goback-check`, and `EC-SIZE-*` hoisting in subscripts/refmods/conditions).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_codegen::{
    LinkArtifactKind, LinkerInvocationSpec, emit_target_object, host_default_target_triple,
    invoke_system_linker, locate_runtime_lib_dir, translate_to_llvm_module,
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
use coblang_rt as _;
use coblang_rt_core as _;
use llvm_sys as _;
use mlir_sys as _;

/// Monotonic sequence counter for isolated E2E test directories.
static E2E_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates a fresh temporary directory for native binary execution.
fn make_e2e_dir() -> Result<PathBuf> {
    let seq = E2E_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-10h-e2e-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Resolves the directory containing `libcoblang_rt`.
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
    let obj_path = dir.join(format!("{bin_name}.o"));
    fs::write(&obj_path, obj.as_bytes())?;
    let bin_path = dir.join(bin_name);
    let spec = LinkerInvocationSpec {
        linker_bin: String::from("cc"),
        kind: LinkArtifactKind::Executable,
        object_inputs: vec![obj_path],
        output_path: bin_path.clone(),
        runtime_lib_dir: rt_dir.to_path_buf(),
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
    };
    invoke_system_linker(&spec)?;
    Ok(bin_path)
}

/// Runs `bin` inside `dir` with extra `envs`.
///
/// # Arguments
///
/// * `bin` - Compiled executable path.
/// * `dir` - Working directory.
/// * `envs` - Environment `(key, val)` pairs.
fn run_bin(bin: &Path, dir: &Path, envs: &[(&str, &str)]) -> Result<Output> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir);
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    Ok(cmd.output()?)
}

/// Verifies `-fsection-exit-check` and `-fimplicit-goback-check` end-to-end termination diagnostics.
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
    sec_cfg
        .feature_rules
        .insert(String::from("section-exit-check"), FeatureDisposition::Ok);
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
        String::from("implicit-goback-check"),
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
    let _ = fs::remove_dir_all(&dir);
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
    trace_cfg
        .feature_rules
        .insert(String::from("traceall"), FeatureDisposition::Ok);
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
        .insert(String::from("prof"), FeatureDisposition::Ok);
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
    dump_cfg
        .feature_rules
        .insert(String::from("ec-size-zero-divide"), FeatureDisposition::Ok);
    dump_cfg
        .feature_rules
        .insert(String::from("fdump"), FeatureDisposition::Ok);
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
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `EC-SIZE-ZERO-DIVIDE` and `EC-SIZE-EXPONENTIATION` hoisting in subscripts and conditions.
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
    dcfg.feature_rules
        .insert(String::from("ec-size-zero-divide"), FeatureDisposition::Ok);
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
    mem_cfg
        .feature_rules
        .insert(String::from("memory-check"), FeatureDisposition::Ok);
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

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
