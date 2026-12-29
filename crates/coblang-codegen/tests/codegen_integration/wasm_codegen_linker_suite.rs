//! Integration tests for `wasm_codegen_linker_suite` (wasm codegen linker suite).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_codegen::{
    CodegenEmissionOptions, DiscoveredWasmLd, DiscoveredWasmSysroot, HostWasmFsProbe,
    OwnedLlvmModule, WasmFsProbe, WasmLdDriverKind, WasmLinkerSpec, WasmOptSpec,
    classify_wasm_ld_driver_kind, discover_msvc_environment, discover_wasm_ld, discover_wasm_opt,
    discover_wasm_sysroot, emit_llvm_ir_text, emit_target_assembly,
    emit_target_object_with_options, invoke_wasm_linker, invoke_wasm_opt, maybe_run_wasm_opt,
    normalize_llvm_target_triple, query_rustc_sysroot_from_bin,
    resolve_target_cpu_and_features_for_opt, select_baseline_features_for_triple,
    select_lto_pre_link_pipeline, translate_to_llvm_module,
};
use coblang_common::{
    CoblangError, Dialect, LtoMode, OptimizationLevel, Result, RuntimeLinkStrategy, SourceFormat,
    StackReserveBytes, TargetArch, TargetCpuSpec, TargetOsFamily, WasmExecutionModel,
    WasmFeatureProfile, WasmFeatureSet, WasmMemoryPages, WasmOptMode, WasmSubtargetFeature,
    WasmTargetTripleKind,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir_for_target, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Monotonic counter for isolated temporary test directories.
static WASM_CG_SEQ: AtomicU64 = AtomicU64::new(1);

/// Minimal freestanding WebAssembly runtime stub assembly satisfying `--no-entry` reactor imports.
const FREESTANDING_RT_STUB_ASM: &str = concat!(
    "\t.text\n",
    "\t.globl\tcoblang_rt_enter_call\n",
    "\t.type\tcoblang_rt_enter_call,@function\n",
    "coblang_rt_enter_call:\n",
    "\t.functype\tcoblang_rt_enter_call () -> ()\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_leave_call\n",
    "\t.type\tcoblang_rt_leave_call,@function\n",
    "coblang_rt_leave_call:\n",
    "\t.functype\tcoblang_rt_leave_call () -> ()\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_m12_enter_module\n",
    "\t.type\tcoblang_rt_m12_enter_module,@function\n",
    "coblang_rt_m12_enter_module:\n",
    "\t.functype\tcoblang_rt_m12_enter_module (i32, i32, i32, i32) -> (i32)\n",
    "\ti32.const\t0\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_register_static_entry\n",
    "\t.type\tcoblang_rt_register_static_entry,@function\n",
    "coblang_rt_register_static_entry:\n",
    "\t.functype\tcoblang_rt_register_static_entry (i32, i64, i32, i32, i32) -> ()\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_wasm_preinit\n",
    "\t.type\tcoblang_rt_wasm_preinit,@function\n",
    "coblang_rt_wasm_preinit:\n",
    "\t.functype\tcoblang_rt_wasm_preinit () -> ()\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_current_narg\n",
    "\t.type\tcoblang_rt_current_narg,@function\n",
    "coblang_rt_current_narg:\n",
    "\t.functype\tcoblang_rt_current_narg () -> (i32)\n",
    "\ti32.const\t0\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_get_call_param\n",
    "\t.type\tcoblang_rt_get_call_param,@function\n",
    "coblang_rt_get_call_param:\n",
    "\t.functype\tcoblang_rt_get_call_param (i64, i32) -> (i32)\n",
    "\ti32.const\t0\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_m13_set_turn\n",
    "\t.type\tcoblang_rt_m13_set_turn,@function\n",
    "coblang_rt_m13_set_turn:\n",
    "\t.functype\tcoblang_rt_m13_set_turn (i32, i32) -> (i32)\n",
    "\ti32.const\t0\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_set_return_code\n",
    "\t.type\tcoblang_rt_set_return_code,@function\n",
    "coblang_rt_set_return_code:\n",
    "\t.functype\tcoblang_rt_set_return_code (i32) -> ()\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_prepare_stop_run\n",
    "\t.type\tcoblang_rt_prepare_stop_run,@function\n",
    "coblang_rt_prepare_stop_run:\n",
    "\t.functype\tcoblang_rt_prepare_stop_run () -> ()\n",
    "\tend_function\n",
    "\t.globl\tcoblang_rt_m12_leave_module\n",
    "\t.type\tcoblang_rt_m12_leave_module,@function\n",
    "coblang_rt_m12_leave_module:\n",
    "\t.functype\tcoblang_rt_m12_leave_module () -> (i32)\n",
    "\ti32.const\t0\n",
    "\tend_function\n",
    "\t.globl\tcob_init_nomain\n",
    "\t.type\tcob_init_nomain,@function\n",
    "cob_init_nomain:\n",
    "\t.functype\tcob_init_nomain () -> ()\n",
    "\tend_function\n",
    "\t.globl\tcob_tidy\n",
    "\t.type\tcob_tidy,@function\n",
    "cob_tidy:\n",
    "\t.functype\tcob_tidy () -> ()\n",
    "\tend_function\n",
    "\t.globl\tcob_malloc\n",
    "\t.type\tcob_malloc,@function\n",
    "cob_malloc:\n",
    "\t.functype\tcob_malloc (i32) -> (i32)\n",
    "\ti32.const\t0\n",
    "\tend_function\n",
    "\t.globl\tcob_free\n",
    "\t.type\tcob_free,@function\n",
    "cob_free:\n",
    "\t.functype\tcob_free (i32) -> ()\n",
    "\tend_function\n",
);

/// Creates an isolated temporary directory for WebAssembly codegen/linker tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_temp_dir() -> Result<PathBuf> {
    let id = WASM_CG_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-wasm-cg-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Deterministic in-memory [`WasmFsProbe`] double for testing every filesystem and sysroot branch.
#[derive(Default)]
struct FakeWasmFsProbe {
    /// Regular files considered present.
    files: BTreeSet<PathBuf>,
    /// Directories considered present.
    dirs: BTreeSet<PathBuf>,
    /// Simulated directory child entry listings.
    dir_entries: BTreeMap<PathBuf, Vec<String>>,
    /// Optional simulated `rustc --print sysroot` result.
    rustc_sysroot: Option<PathBuf>,
}

impl WasmFsProbe for FakeWasmFsProbe {
    /// Checks membership in `self.files`.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &Path) -> bool {
        self.files.contains(path)
    }

    /// Checks membership in `self.dirs`.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &Path) -> bool {
        self.dirs.contains(path)
    }

    /// Returns simulated child names for `dir`.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to enumerate.
    fn list_dir_names(&self, dir: &Path) -> Vec<String> {
        self.dir_entries.get(dir).cloned().unwrap_or_default()
    }

    /// Returns `self.rustc_sysroot`.
    fn query_rustc_sysroot(&self) -> Option<PathBuf> {
        self.rustc_sysroot.clone()
    }
}

/// Compiles `src` for `target_triple` into a translated [`OwnedLlvmModule`].
///
/// # Arguments
///
/// * `src` - Free-format COBOL source program.
/// * `target_triple` - Target triple string.
/// * `opt` - Active [`OptimizationLevel`].
/// * `main_mode` - Whether to synthesize `@main`.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_preprocessed_unit`, `lower_compilation_group` or a downstream fallible operation fails.
fn compile_cobol_for_wasm_mod(
    src: &str,
    target_triple: &str,
    opt: OptimizationLevel,
    main_mode: MainEntryMode,
) -> Result<OwnedLlvmModule> {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.apply_target_triple(target_triple);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "wasm_prog.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    let mlir_ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&mlir_ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir_for_target(
        &mlir_ctx,
        &verified,
        opt,
        main_mode,
        Some(target_triple),
    )?;
    translate_to_llvm_module(&lowered)
}

/// Packs a single `.o` byte buffer into a standard Unix `!<arch>\n` `.a` archive with zero external tools.
///
/// # Arguments
///
/// * `member_name` - Archive member filename (up to 15 ASCII characters).
/// * `member_bytes` - Raw relocatable `.o` bytes.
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

/// Verifies WebAssembly triple normalization, subtarget feature selection, and MSVC SDK WASM rejection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_wasm_triple_normalization_and_feature_resolution() -> Result<()> {
    assert_eq!(normalize_llvm_target_triple("wasm32-wasip1"), "wasm32-wasi");
    assert_eq!(
        normalize_llvm_target_triple("wasm32-wasip1-threads"),
        "wasm32-wasi"
    );
    assert_eq!(normalize_llvm_target_triple("wasm32-wasip2"), "wasm32-wasi");
    assert_eq!(
        normalize_llvm_target_triple("wasm32-unknown-unknown"),
        "wasm32-unknown-unknown"
    );
    assert_eq!(
        normalize_llvm_target_triple("x86_64-unknown-linux-gnu"),
        "x86_64-unknown-linux-gnu"
    );
    assert_eq!(
        normalize_llvm_target_triple("riscv64gc-unknown-linux-gnu"),
        "riscv64-unknown-linux-gnu"
    );
    assert!(
        select_baseline_features_for_triple("wasm32-wasip1")
            .to_string_lossy()
            .contains("+bulk-memory")
    );
    assert!(
        select_baseline_features_for_triple("wasm64-unknown-unknown")
            .to_string_lossy()
            .contains("+memory64")
    );

    let (cpu_o3, feat_o3) = resolve_target_cpu_and_features_for_opt(
        "wasm32-wasip1",
        &TargetCpuSpec::BaselineForTriple,
        OptimizationLevel::O3,
        None,
    )?;
    assert_eq!(cpu_o3.to_string_lossy(), "generic");
    assert!(feat_o3.to_string_lossy().contains("+simd128"));
    assert!(feat_o3.to_string_lossy().contains("+tail-call"));

    let mut custom_ws = WasmFeatureSet::from_profile(WasmFeatureProfile::Mvp);
    custom_ws.enable(WasmSubtargetFeature::BulkMemory);
    let (cpu_exp, feat_exp) = resolve_target_cpu_and_features_for_opt(
        "wasm32-unknown-unknown",
        &TargetCpuSpec::ExplicitCpu(String::from("bleeding-edge")),
        OptimizationLevel::O2,
        Some(custom_ws),
    )?;
    assert_eq!(cpu_exp.to_string_lossy(), "bleeding-edge");
    assert_eq!(feat_exp.to_string_lossy(), "+bulk-memory");

    assert_eq!(
        select_lto_pre_link_pipeline(LtoMode::Thin, OptimizationLevel::Oz),
        Some("thinlto-pre-link<O2>")
    );
    assert_eq!(
        select_lto_pre_link_pipeline(LtoMode::Fat, OptimizationLevel::Oz),
        Some("lto-pre-link<O2>")
    );

    let host_msvc = coblang_codegen::HostMsvcFsProbe::default();
    assert!(discover_msvc_environment(TargetArch::Wasm32, true, &|_| None, &host_msvc).is_err());
    assert!(discover_msvc_environment(TargetArch::Wasm64, true, &|_| None, &host_msvc).is_err());
    Ok(())
}

/// Verifies LLVM 20/23 WebAssembly `TargetMachine` object, assembly, `-Oz`, and LTO bitcode emission across all 5 WASM triples.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_wasm_targets_object_assembly_oz_and_lto_emission() -> Result<()> {
    let cob_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. WASM-PURE.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 ACC PIC S9(9) COMP-5 VALUE 40.\n",
        "PROCEDURE DIVISION.\n",
        "    ADD 2 TO ACC.\n",
        "    MOVE ACC TO RETURN-CODE.\n",
        "    GOBACK.\n",
    );

    for &kind in WasmTargetTripleKind::ALL {
        let triple = kind.canonical_triple_str();
        let m_oz = compile_cobol_for_wasm_mod(
            cob_src,
            triple,
            OptimizationLevel::Oz,
            MainEntryMode::OmitMain,
        )?;
        let asm = emit_target_assembly(&m_oz, triple, OptimizationLevel::Oz)?;
        assert!(asm.contains("WASM_PURE") || asm.contains("cobol_entry"));
        let ir_after_oz = emit_llvm_ir_text(&m_oz);
        assert!(ir_after_oz.contains("minsize"));
        assert!(ir_after_oz.contains("optsize"));

        let m_obj = compile_cobol_for_wasm_mod(
            cob_src,
            triple,
            OptimizationLevel::O3,
            MainEntryMode::OmitMain,
        )?;
        let obj = emit_target_object_with_options(
            &m_obj,
            triple,
            OptimizationLevel::O3,
            &CodegenEmissionOptions::default(),
        )?;
        assert_eq!(obj.target_triple(), triple);
        assert_eq!(
            obj.as_bytes().get(..8),
            Some(b"\0asm\x01\x00\x00\x00".as_slice())
        );
    }

    let custom_ws = WasmFeatureSet::from_profile(WasmFeatureProfile::ModernBaseline);
    for (lto_mode, opt) in [
        (LtoMode::Thin, OptimizationLevel::Oz),
        (LtoMode::Fat, OptimizationLevel::Oz),
        (LtoMode::Thin, OptimizationLevel::O0),
    ] {
        let m_lto =
            compile_cobol_for_wasm_mod(cob_src, "wasm32-wasip1", opt, MainEntryMode::OmitMain)?;
        let bc = emit_target_object_with_options(
            &m_lto,
            "wasm32-wasip1",
            opt,
            &CodegenEmissionOptions {
                cpu_spec: TargetCpuSpec::BaselineForTriple,
                runtime_link: RuntimeLinkStrategy::CrossLangThinLto,
                lto_mode,
                wasm_features: Some(custom_ws),
                sanitizers: coblang_common::SanitizerSet::NONE,
            },
        )?;
        assert_ne!(bc.as_bytes(), []);
    }
    Ok(())
}

/// Regression test verifying `-O0` WebAssembly emission across all 5 WASM triples on promoted
/// paragraph helpers (`__cobol_proc___coblang_prog_PROG_3`) requiring multiple `InstCombine` iterations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_wasm_o0_multi_iteration_instcombine_regression() -> Result<()> {
    let cob_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. prog.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 ZERO-FLD PIC 9 VALUE 0.\n",
        "01 A PIC 9(3) VALUE 11.\n",
        "01 B PIC 9(3) VALUE 22.\n",
        "01 C PIC 9(3) VALUE 33.\n",
        "01 B2 PIC 9 VALUE 9.\n",
        "01 FLD PIC S9 VALUE 0.\n",
        "PROCEDURE DIVISION.\n",
        "MAIN SECTION.\n",
        "DIV-SIZE.\n",
        "    DIVIDE ZERO-FLD INTO A B C\n",
        "      ON SIZE ERROR\n",
        "        DISPLAY 'SIZE ERROR ' A ' ' B ' ' C\n",
        "        DISPLAY 'IN:  ' FUNCTION EXCEPTION-LOCATION\n",
        "    END-DIVIDE\n",
        "    DISPLAY 'OUT: ' FUNCTION EXCEPTION-LOCATION.\n",
        "DIV-NOT-SIZE.\n",
        "    DIVIDE ZERO-FLD INTO A B C\n",
        "      NOT ON SIZE ERROR\n",
        "        DISPLAY 'BAD NOT SIZE ERROR'\n",
        "    END-DIVIDE\n",
        "    DISPLAY 'UNCHANGED ' A ' ' B ' ' C\n",
        "    DISPLAY 'OUT: ' FUNCTION EXCEPTION-LOCATION.\n",
        "ADD-OVERFLOW.\n",
        "    ADD 1 TO A B2 C\n",
        "      ON SIZE ERROR\n",
        "        DISPLAY 'SIZE ERROR ' A ' ' B2 ' ' C\n",
        "        DISPLAY 'IN:  ' FUNCTION EXCEPTION-LOCATION\n",
        "    END-ADD\n",
        "    DISPLAY 'OUT: ' FUNCTION EXCEPTION-LOCATION.\n",
        "POW-NOT-SIZE.\n",
        "    MOVE 0 TO FLD\n",
        "    COMPUTE FLD = FLD ** FLD\n",
        "      NOT ON SIZE ERROR DISPLAY 'BAD NOT SIZE ERROR'\n",
        "    END-COMPUTE\n",
        "    DISPLAY 'FLD ' FLD\n",
        "    DISPLAY 'OUT: ' FUNCTION EXCEPTION-LOCATION.\n",
        "    STOP RUN.\n",
    );

    for &kind in WasmTargetTripleKind::ALL {
        let triple = kind.canonical_triple_str();
        let m_o0 = compile_cobol_for_wasm_mod(
            cob_src,
            triple,
            OptimizationLevel::O0,
            MainEntryMode::OmitMain,
        )?;
        let obj = emit_target_object_with_options(
            &m_o0,
            triple,
            OptimizationLevel::O0,
            &CodegenEmissionOptions::default(),
        )?;
        assert_eq!(
            obj.as_bytes().get(..8),
            Some(b"\0asm\x01\x00\x00\x00".as_slice())
        );
    }
    Ok(())
}

/// Covers [`HostWasmFsProbe`] and [`discover_wasm_ld`] across explicit, environment, SDK, `rustup`, and `PATH` tiers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_ld_discovery_all_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let real_file = tmp.join("sample.txt");
    fs::write(&real_file, b"ok")?;
    let host_probe = HostWasmFsProbe;
    assert!(host_probe.is_file(&real_file));
    assert!(!host_probe.is_file(&tmp.join("missing.txt")));
    assert!(host_probe.is_dir(&tmp));
    assert!(!host_probe.is_dir(&real_file));
    assert_eq!(
        host_probe.list_dir_names(&tmp),
        vec![String::from("sample.txt")]
    );
    assert_eq!(
        host_probe.list_dir_names(&tmp.join("no_such_dir")),
        Vec::<String>::new()
    );
    assert!(host_probe.query_rustc_sysroot().is_some());
    assert!(
        query_rustc_sysroot_from_bin(&tmp.join("__no_rustc__"), &["--print", "sysroot"]).is_none()
    );
    assert!(
        query_rustc_sysroot_from_bin(Path::new("rustc"), &["--definitely-invalid-flag"]).is_none()
    );
    let silent_ok = compile_exit_stub_binary(&tmp, "silent_ok", 0)?;
    assert!(query_rustc_sysroot_from_bin(&silent_ok, &[]).is_none());
    fs::remove_dir_all(&tmp)?;

    assert_eq!(
        classify_wasm_ld_driver_kind(Path::new("/usr/bin/rust-lld")),
        WasmLdDriverKind::RustLldFlavorWasm
    );
    assert_eq!(
        classify_wasm_ld_driver_kind(Path::new("C:/llvm/bin/lld.exe")),
        WasmLdDriverKind::RustLldFlavorWasm
    );
    assert_eq!(
        classify_wasm_ld_driver_kind(Path::new("/usr/bin/wasm-ld")),
        WasmLdDriverKind::DirectWasmLd
    );
    assert_eq!(
        classify_wasm_ld_driver_kind(Path::new("")),
        WasmLdDriverKind::DirectWasmLd
    );

    let mut fake = FakeWasmFsProbe::default();
    assert!(
        discover_wasm_ld(
            Some(Path::new("/missing/wasm-ld")),
            None,
            TargetOsFamily::Linux,
            &|_| None,
            &fake,
        )
        .is_err()
    );
    fake.files.insert(PathBuf::from("/custom/rust-lld"));
    let exp_ld = discover_wasm_ld(
        Some(Path::new("/custom/rust-lld")),
        None,
        TargetOsFamily::Linux,
        &|_| None,
        &fake,
    )?;
    assert_eq!(exp_ld.driver_kind, WasmLdDriverKind::RustLldFlavorWasm);

    fake.files.clear();
    fake.files.insert(PathBuf::from("/env/wasm-ld"));
    let env_ld = discover_wasm_ld(
        None,
        Some(Path::new("")),
        TargetOsFamily::Linux,
        &|k| (k == "COBLANG_WASM_LD").then(|| String::from("/env/wasm-ld")),
        &fake,
    )?;
    assert_eq!(env_ld.path, PathBuf::from("/env/wasm-ld"));
    exercise_wasm_ld_rustup_and_path_fallbacks()
}

/// Exercises `rustc --print sysroot` (`rust-lld.exe`), Unix `PATH`, and missing-linker error branches.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_wasm_ld_rustup_and_path_fallbacks() -> Result<()> {
    let mut fake = FakeWasmFsProbe::default();
    let sysroot_p = PathBuf::from("C:/rustup/stable");
    fake.rustc_sysroot = Some(sysroot_p.clone());
    fake.dir_entries.insert(
        sysroot_p.join("lib").join("rustlib"),
        vec![String::from("x86_64-pc-windows-msvc")],
    );
    let win_rust_lld = sysroot_p
        .join("lib")
        .join("rustlib")
        .join("x86_64-pc-windows-msvc")
        .join("bin")
        .join("rust-lld.exe");
    let win_llvm20_wasm_ld = PathBuf::from("C:/llvm-20").join("bin").join("wasm-ld.exe");
    fake.files.insert(win_rust_lld.clone());
    fake.files.insert(win_llvm20_wasm_ld.clone());
    let found_win = discover_wasm_ld(
        None,
        Some(Path::new("C:/sdk/bin/coblang.exe")),
        TargetOsFamily::Windows,
        &|k| match k {
            "COBLANG_WASM_LD" => Some(String::from("C:/missing/wasm-ld.exe")),
            "MLIR_SYS_200_PREFIX" => Some(String::from("C:/llvm-20")),
            "PATH" => Some(String::from("C:/bin1;C:/bin2")),
            _ => None,
        },
        &fake,
    )?;
    assert_eq!(found_win.path, win_rust_lld);
    assert_eq!(found_win.driver_kind, WasmLdDriverKind::RustLldFlavorWasm);

    fake.rustc_sysroot = None;
    let found_mlir_prefix = discover_wasm_ld(
        None,
        None,
        TargetOsFamily::Windows,
        &|k| (k == "MLIR_SYS_200_PREFIX").then(|| String::from("C:/llvm-20")),
        &fake,
    )?;
    assert_eq!(found_mlir_prefix.path, win_llvm20_wasm_ld);

    fake.files.clear();
    fake.rustc_sysroot = None;
    fake.files
        .insert(PathBuf::from("/usr/local/bin/wasm-ld-20"));
    let found_path = discover_wasm_ld(
        None,
        None,
        TargetOsFamily::Linux,
        &|k| (k == "PATH").then(|| String::from("/usr/bin:/usr/local/bin")),
        &fake,
    )?;
    assert_eq!(found_path.path, PathBuf::from("/usr/local/bin/wasm-ld-20"));

    fake.files.clear();
    assert!(
        discover_wasm_ld(
            None,
            Some(Path::new("")),
            TargetOsFamily::Windows,
            &|_| None,
            &fake,
        )
        .is_err()
    );
    Ok(())
}

/// Covers [`discover_wasm_sysroot`] on freestanding `wasm32-unknown-unknown` layouts.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_sysroot_discovery_freestanding_layouts() -> Result<()> {
    let mut fake = FakeWasmFsProbe::default();
    assert!(
        discover_wasm_sysroot(
            WasmTargetTripleKind::Wasm32Wasip1,
            LtoMode::Disabled,
            None,
            None,
            &|_| None,
            &fake,
        )
        .is_err()
    );

    let rt_dir = PathBuf::from("/sdk/lib/coblang/wasm32-unknown-unknown");
    fake.files.insert(rt_dir.join("libcoblang_rt_lto.a"));
    let wasi_sdk = PathBuf::from("/opt/wasi-sdk");
    fake.dir_entries
        .insert(wasi_sdk.join("lib").join("clang"), vec![String::from("20")]);
    let builtins_p = wasi_sdk
        .join("lib")
        .join("clang")
        .join("20")
        .join("lib")
        .join("wasip1")
        .join("libclang_rt.builtins-wasm32.a");
    fake.files.insert(builtins_p.clone());

    let free_sys = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32UnknownUnknown,
        LtoMode::Thin,
        Some(Path::new("/sdk")),
        Some(Path::new("/sdk/bin/coblang")),
        &|k| match k {
            "COBLANG_WASM_SYSROOT" => Some(String::from("/sdk")),
            "WASI_SDK_PATH" => Some(wasi_sdk.display().to_string()),
            _ => None,
        },
        &fake,
    )?;
    assert_eq!(free_sys.runtime_archive, rt_dir.join("libcoblang_rt_lto.a"));
    assert_eq!(free_sys.clang_builtins_archive, Some(builtins_p.clone()));

    fake.files.remove(&builtins_p);
    let free_no_builtins = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32UnknownUnknown,
        LtoMode::Disabled,
        Some(&rt_dir),
        None,
        &|k| (k == "WASI_SDK_PATH").then(|| wasi_sdk.display().to_string()),
        &fake,
    );
    assert!(free_no_builtins.is_err());
    fake.files.insert(rt_dir.join("libcoblang_rt.a"));
    let free_ok_no_builtins = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32UnknownUnknown,
        LtoMode::Disabled,
        Some(&rt_dir),
        None,
        &|k| (k == "WASI_SDK_PATH").then(|| wasi_sdk.display().to_string()),
        &fake,
    )?;
    assert_eq!(free_ok_no_builtins.clang_builtins_archive, None);
    Ok(())
}

/// Covers [`discover_wasm_sysroot`] on WASI layouts (including `rustup` self-contained) and [`WasmLinkerSpec::build_args`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_sysroot_discovery_wasi_and_linker_spec_args() -> Result<()> {
    let mut fake = FakeWasmFsProbe::default();
    let wasi_sdk = PathBuf::from("/opt/wasi-sdk");
    let wasi_rt_dir = PathBuf::from("/sdk/lib/coblang/wasm32-wasip1");
    fake.files.insert(wasi_rt_dir.join("libcoblang_rt.a"));
    assert!(
        discover_wasm_sysroot(
            WasmTargetTripleKind::Wasm32Wasip1,
            LtoMode::Disabled,
            Some(Path::new("/sdk")),
            None,
            &|_| None,
            &fake,
        )
        .is_err()
    );

    let wasi_lib = wasi_sdk
        .join("share")
        .join("wasi-sysroot")
        .join("lib")
        .join("wasm32-wasi");
    for f in [
        "libc.a",
        "libwasi-emulated-signal.a",
        "crt1-command.o",
        "crt1-reactor.o",
        "libclang_rt.builtins-wasm32.a",
    ] {
        fake.files.insert(wasi_lib.join(f));
    }
    let wasi_sys = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        LtoMode::Disabled,
        None,
        Some(Path::new("/sdk/bin/coblang")),
        &|k| (k == "WASI_SDK_PATH").then(|| wasi_sdk.display().to_string()),
        &fake,
    )?;
    assert_eq!(
        wasi_sys.wasi_emulated_libs,
        vec![String::from("wasi-emulated-signal")]
    );
    let rustup_sc = PathBuf::from("/rustup/lib/rustlib/wasm32-wasi/lib/self-contained");
    fake.rustc_sysroot = Some(PathBuf::from("/rustup"));
    assert!(
        discover_wasm_sysroot(
            WasmTargetTripleKind::Wasm32Wasip1,
            LtoMode::Disabled,
            None,
            Some(Path::new("/sdk/bin/coblang")),
            &|_| None,
            &fake,
        )
        .is_err()
    );
    fake.files.insert(rustup_sc.join("libc.a"));
    let sc_wasi = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        LtoMode::Disabled,
        None,
        Some(Path::new("/sdk/bin/coblang")),
        &|_| None,
        &fake,
    )?;
    assert_eq!(sc_wasi.wasi_lib_dir, Some(rustup_sc));
    fake.rustc_sysroot = None;
    fake.files.insert(wasi_rt_dir.join("libc.a"));
    let direct_wasi = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip2,
        LtoMode::Fat,
        Some(&wasi_rt_dir),
        None,
        &|_| None,
        &fake,
    )?;
    assert_eq!(direct_wasi.wasi_lib_dir, Some(wasi_rt_dir));
    assert_all_linker_spec_modes(&wasi_sys);
    assert_custom_initial_memory_pages(&wasi_sys)?;
    Ok(())
}

/// Exercises every [`WasmLinkerSpec::build_args`] combination (threads, reactor CRT vs `--no-entry`, LTO, `wasm64`).
///
/// # Arguments
///
/// * `wasi_sys` - Sample discovered WASI sysroot.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_all_linker_spec_modes(wasi_sys: &DiscoveredWasmSysroot) {
    for (target_kind, exec_model, opt, lto, dbg, has_reactor_crt, cache_dir) in [
        (
            WasmTargetTripleKind::Wasm32Wasip1Threads,
            WasmExecutionModel::WasiCommand,
            OptimizationLevel::O3,
            LtoMode::Thin,
            false,
            true,
            Some(PathBuf::from("/tmp/coblang-thinlto-cache")),
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1,
            WasmExecutionModel::WasiCommand,
            OptimizationLevel::O2,
            LtoMode::Thin,
            false,
            true,
            None,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip2,
            WasmExecutionModel::WasiP2Component,
            OptimizationLevel::O2,
            LtoMode::Disabled,
            false,
            false,
            None,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1,
            WasmExecutionModel::WasiReactor,
            OptimizationLevel::Oz,
            LtoMode::Fat,
            false,
            true,
            Some(PathBuf::from("/tmp/ignored-for-fat")),
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1,
            WasmExecutionModel::WasiReactor,
            OptimizationLevel::O0,
            LtoMode::Disabled,
            true,
            false,
            None,
        ),
        (
            WasmTargetTripleKind::Wasm64UnknownUnknown,
            WasmExecutionModel::FreestandingReactor,
            OptimizationLevel::Os,
            LtoMode::Disabled,
            false,
            false,
            None,
        ),
    ] {
        let mut sys = wasi_sys.clone();
        if !has_reactor_crt {
            sys.crt1_reactor_obj = None;
            sys.crt1_command_obj = None;
        }
        let expect_cache = lto == LtoMode::Thin && cache_dir.is_some();
        let spec = WasmLinkerSpec {
            linker: DiscoveredWasmLd {
                path: PathBuf::from("rust-lld"),
                driver_kind: WasmLdDriverKind::RustLldFlavorWasm,
            },
            target_kind,
            exec_model,
            object_inputs: vec![PathBuf::from("prog.o")],
            output_path: PathBuf::from("out.wasm"),
            sysroot: sys,
            extra_lib_dirs: vec![PathBuf::from("/extra/lib")],
            extra_libs: vec![String::from("m")],
            opt_level: opt,
            lto_mode: lto,
            preserve_debug_info: dbg,
            stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
            memory_pages: if target_kind.is_memory64() {
                WasmMemoryPages::DEFAULT_WASM64
            } else {
                WasmMemoryPages::DEFAULT_WASM32
            },
            exported_symbols: vec![String::from("MY_PROG")],
            thinlto_cache_dir: cache_dir,
        };
        let args = spec.build_args();
        assert!(args.contains(&String::from("--stack-first")));
        assert!(args.contains(&String::from("--export=MY_PROG")));
        assert_eq!(
            args.iter().any(|a| a.starts_with("--thinlto-cache-dir=")),
            expect_cache
        );
    }
}

/// Verifies [`WasmLinkerSpec::build_args`] emits `--initial-memory` when non-default `memory_pages` are configured.
///
/// # Arguments
///
/// * `wasi_sys` - Sample discovered WASI sysroot.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_custom_initial_memory_pages(wasi_sys: &DiscoveredWasmSysroot) -> Result<()> {
    let pages = WasmMemoryPages::try_new(512, 2048, false)?;
    let custom_mem_spec = WasmLinkerSpec {
        linker: DiscoveredWasmLd {
            path: PathBuf::from("wasm-ld"),
            driver_kind: WasmLdDriverKind::DirectWasmLd,
        },
        target_kind: WasmTargetTripleKind::Wasm32Wasip1,
        exec_model: WasmExecutionModel::WasiCommand,
        object_inputs: vec![PathBuf::from("prog.o")],
        output_path: PathBuf::from("out.wasm"),
        sysroot: wasi_sys.clone(),
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
        opt_level: OptimizationLevel::O2,
        lto_mode: LtoMode::Disabled,
        preserve_debug_info: false,
        stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
        memory_pages: pages,
        exported_symbols: Vec::new(),
        thinlto_cache_dir: None,
    };
    assert!(
        custom_mem_spec
            .build_args()
            .contains(&format!("--initial-memory={}", pages.initial_bytes()))
    );
    Ok(())
}

/// Exercises [`invoke_wasm_linker`] spawn failure, non-zero exit failure, and real `.wasm` output link.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_linker_invocation_errors_and_real_link() -> Result<()> {
    let tmp = make_temp_dir()?;
    let empty_sys = DiscoveredWasmSysroot {
        runtime_archive: tmp.join("libcoblang_rt.a"),
        wasi_lib_dir: None,
        wasi_emulated_libs: Vec::new(),
        crt1_command_obj: None,
        crt1_reactor_obj: None,
        clang_builtins_archive: None,
    };
    let mut spec = WasmLinkerSpec {
        linker: DiscoveredWasmLd {
            path: tmp.join("__nonexistent_wasm_ld_bin__"),
            driver_kind: WasmLdDriverKind::DirectWasmLd,
        },
        target_kind: WasmTargetTripleKind::Wasm32UnknownUnknown,
        exec_model: WasmExecutionModel::FreestandingReactor,
        object_inputs: Vec::new(),
        output_path: tmp.join("link_smoke.wasm"),
        sysroot: empty_sys,
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
        opt_level: OptimizationLevel::O2,
        lto_mode: LtoMode::Disabled,
        preserve_debug_info: false,
        stack_reserve: StackReserveBytes::DEFAULT_8_MIB,
        memory_pages: WasmMemoryPages::DEFAULT_WASM32,
        exported_symbols: Vec::new(),
        thinlto_cache_dir: None,
    };
    assert!(invoke_wasm_linker(&spec).is_err());

    let host_os = if cfg!(windows) {
        TargetOsFamily::Windows
    } else {
        TargetOsFamily::Linux
    };
    let real_ld = discover_wasm_ld(
        None,
        None,
        host_os,
        &|k| std::env::var(k).ok(),
        &HostWasmFsProbe,
    )?;
    spec.linker = real_ld;
    spec.object_inputs = vec![tmp.join("__missing_input__.o")];
    assert!(invoke_wasm_linker(&spec).is_err());

    let m_free = compile_cobol_for_wasm_mod(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. LINK-SMOKE.\nPROCEDURE DIVISION.\n    MOVE 7 TO RETURN-CODE.\n    GOBACK.\n",
        "wasm32-unknown-unknown",
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;
    let obj_art = emit_target_object_with_options(
        &m_free,
        "wasm32-unknown-unknown",
        OptimizationLevel::O2,
        &CodegenEmissionOptions::default(),
    )?;
    let obj_path = tmp.join("link_smoke.o");
    fs::write(&obj_path, obj_art.as_bytes())?;
    let stub_obj = coblang_codegen::assemble_inline_asm_to_object(
        FREESTANDING_RT_STUB_ASM,
        "wasm32-unknown-unknown",
        OptimizationLevel::O2,
    )?;
    fs::write(
        &spec.sysroot.runtime_archive,
        build_minimal_ar_archive("rt.o", stub_obj.as_bytes()),
    )?;
    spec.object_inputs = vec![obj_path];
    invoke_wasm_linker(&spec)?;
    assert_eq!(
        fs::read(&spec.output_path)?.get(..8),
        Some(b"\0asm\x01\x00\x00\x00".as_slice())
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Compiles a tiny cross-platform stub executable exiting with `exit_code` via `rustc`.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `stem` - Binary stem.
/// * `exit_code` - Exit code for the compiled stub (`0` or `1`).
///
/// # Errors
///
/// Returns `CoblangError` if `status` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_exit_stub_binary(dir: &Path, stem: &str, exit_code: i32) -> Result<PathBuf> {
    let rs_path = dir.join(format!("{stem}.rs"));
    let exe_name = if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        String::from(stem)
    };
    let bin_path = dir.join(exe_name);
    fs::write(
        &rs_path,
        format!("fn main() {{ std::process::exit({exit_code}); }}\n"),
    )?;
    let status = Command::new("rustc")
        .arg(&rs_path)
        .arg("-o")
        .arg(&bin_path)
        .status()?;
    assert!(status.success());
    Ok(bin_path)
}

/// Covers [`WasmOptSpec`], [`discover_wasm_opt`], [`invoke_wasm_opt`], and [`maybe_run_wasm_opt`] deterministically on all OSes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_opt_spec_and_discovery_all_branches() -> Result<()> {
    let features = WasmFeatureSet::from_profile(WasmFeatureProfile::HighPerfSimdTailCall);
    for (lvl, expected_flag) in [
        (OptimizationLevel::O0, None),
        (OptimizationLevel::O1, Some("-O1")),
        (OptimizationLevel::O2, Some("-O2")),
        (OptimizationLevel::O3, Some("-O3")),
        (OptimizationLevel::Os, Some("-Os")),
        (OptimizationLevel::Oz, Some("-Oz")),
    ] {
        let spec = WasmOptSpec {
            wasm_opt_bin: PathBuf::from("wasm-opt"),
            input_wasm: PathBuf::from("in.wasm"),
            output_wasm: PathBuf::from("out.wasm"),
            opt_level: lvl,
            features,
            preserve_debug_info: lvl == OptimizationLevel::O1,
            converge: lvl == OptimizationLevel::O2,
        };
        assert_eq!(spec.opt_flag(), expected_flag);
        if expected_flag.is_none() {
            assert!(spec.build_args().is_none());
            assert!(!invoke_wasm_opt(&spec)?);
        } else {
            let built = spec.build_args().ok_or_else(|| CoblangError::InvalidCli {
                message: String::from("expected wasm-opt args"),
            })?;
            assert!(built.contains(&String::from("--enable-simd")));
        }
    }

    let mut fake = FakeWasmFsProbe::default();
    assert_eq!(
        discover_wasm_opt(
            Some(Path::new("/sdk/bin/coblang")),
            TargetOsFamily::Windows,
            &|_| None,
            &fake,
        ),
        None
    );
    fake.files.insert(PathBuf::from("C:/bin/wasm-opt.exe"));
    assert_eq!(
        discover_wasm_opt(
            Some(Path::new("")),
            TargetOsFamily::Windows,
            &|k| match k {
                "COBLANG_WASM_OPT" => Some(String::from("C:/missing/wasm-opt.exe")),
                "PATH" => Some(String::from("C:/bin")),
                _ => None,
            },
            &fake,
        ),
        Some(PathBuf::from("C:/bin/wasm-opt.exe"))
    );
    fake.files.insert(PathBuf::from("/env/wasm-opt"));
    assert_eq!(
        discover_wasm_opt(
            Some(Path::new("/sdk/bin/coblang")),
            TargetOsFamily::Linux,
            &|k| (k == "COBLANG_WASM_OPT").then(|| String::from("/env/wasm-opt")),
            &fake,
        ),
        Some(PathBuf::from("/env/wasm-opt"))
    );
    Ok(())
}

/// Covers [`invoke_wasm_opt`] and [`maybe_run_wasm_opt`] spawn-error, non-zero exit, and zero-exit branches deterministically.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_opt_invocation_and_maybe_run_all_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let features = WasmFeatureSet::from_profile(WasmFeatureProfile::HighPerfSimdTailCall);
    let dummy_wasm = tmp.join("mod.wasm");
    fs::write(&dummy_wasm, b"\0asm\x01\x00\x00\x00")?;

    let empty_fake = FakeWasmFsProbe::default();
    for (mode, opt) in [
        (WasmOptMode::Disabled, OptimizationLevel::O3),
        (WasmOptMode::Auto, OptimizationLevel::O0),
        (WasmOptMode::Auto, OptimizationLevel::O3),
    ] {
        assert!(!maybe_run_wasm_opt(
            &coblang_codegen::WasmOptRunRequest {
                mode,
                wasm_path: &dummy_wasm,
                opt_level: opt,
                features,
                preserve_debug_info: false,
            },
            None,
            TargetOsFamily::Linux,
            &|_| None,
            &empty_fake,
        )?);
    }
    assert!(
        maybe_run_wasm_opt(
            &coblang_codegen::WasmOptRunRequest {
                mode: WasmOptMode::Required,
                wasm_path: &dummy_wasm,
                opt_level: OptimizationLevel::O3,
                features,
                preserve_debug_info: false,
            },
            None,
            TargetOsFamily::Linux,
            &|_| None,
            &empty_fake,
        )
        .is_err()
    );

    let bad_spawn = WasmOptSpec {
        wasm_opt_bin: tmp.join("__missing_wasm_opt__"),
        input_wasm: dummy_wasm.clone(),
        output_wasm: dummy_wasm.clone(),
        opt_level: OptimizationLevel::Oz,
        features,
        preserve_debug_info: false,
        converge: true,
    };
    assert!(invoke_wasm_opt(&bad_spawn).is_err());

    let fail_bin = compile_exit_stub_binary(&tmp, "wasm_opt_fail", 1)?;
    let ok_bin = compile_exit_stub_binary(&tmp, "wasm_opt_ok", 0)?;
    let mut fail_spec = bad_spawn;
    fail_spec.wasm_opt_bin = fail_bin;
    assert!(invoke_wasm_opt(&fail_spec).is_err());

    let host_os = if cfg!(windows) {
        TargetOsFamily::Windows
    } else {
        TargetOsFamily::Linux
    };
    let mut ok_probe = FakeWasmFsProbe::default();
    ok_probe.files.insert(ok_bin.clone());
    for opt_ok in [OptimizationLevel::Oz, OptimizationLevel::O3] {
        assert!(maybe_run_wasm_opt(
            &coblang_codegen::WasmOptRunRequest {
                mode: WasmOptMode::Required,
                wasm_path: &dummy_wasm,
                opt_level: opt_ok,
                features,
                preserve_debug_info: true,
            },
            None,
            host_os,
            &|k| (k == "COBLANG_WASM_OPT").then(|| ok_bin.display().to_string()),
            &ok_probe,
        )?);
    }

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies [`is_auto_exportable_wasm_c_function`] and [`collect_llvm_module_wasm_exports`] across
/// empty, intrinsic, internal, runtime ABI, CRT entry, and COBOL C-ABI wrapper symbols.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_llvm_module_c_export_collection_coverage() -> Result<()> {
    use coblang_codegen::{collect_llvm_module_wasm_exports, is_auto_exportable_wasm_c_function};

    assert!(!is_auto_exportable_wasm_c_function(b""));
    assert!(!is_auto_exportable_wasm_c_function(b"llvm.memset.p0.i32"));
    assert!(!is_auto_exportable_wasm_c_function(b"__coblang_prog_APP"));
    assert!(!is_auto_exportable_wasm_c_function(b"cob_init"));
    assert!(!is_auto_exportable_wasm_c_function(b"main"));
    assert!(!is_auto_exportable_wasm_c_function(b"_start"));
    assert!(!is_auto_exportable_wasm_c_function(b"_initialize"));
    assert!(!is_auto_exportable_wasm_c_function(b"wizer.initialize"));
    assert!(is_auto_exportable_wasm_c_function(b"REACTMOD"));

    let src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. REACTMOD.\n",
        "PROCEDURE DIVISION.\n",
        "DISPLAY 'OK'.\n",
        "GOBACK.\n",
    );
    let llvm_mod = compile_cobol_for_wasm_mod(
        src,
        "wasm32-wasip1",
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    let exports = collect_llvm_module_wasm_exports(&llvm_mod);
    assert_eq!(exports, vec![String::from("REACTMOD")]);
    Ok(())
}

/// Covers [`discover_wasm_sysroot`] on WASI when `COBLANG_WASM_SYSROOT` is present but whitespace-only.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_sysroot_whitespace_coblang_env_coverage() -> Result<()> {
    let mut fake = FakeWasmFsProbe::default();
    let wasi_sdk = PathBuf::from("/opt/wasi-sdk");
    let wasi_rt_dir = PathBuf::from("/sdk/lib/coblang/wasm32-wasip1");
    fake.files.insert(wasi_rt_dir.join("libcoblang_rt.a"));
    let wasi_lib = wasi_sdk
        .join("share")
        .join("wasi-sysroot")
        .join("lib")
        .join("wasm32-wasi");
    for f in ["libc.a", "crt1-command.o", "crt1-reactor.o"] {
        fake.files.insert(wasi_lib.join(f));
    }
    let resolved = discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        LtoMode::Disabled,
        None,
        Some(Path::new("/sdk/bin/coblang")),
        &|k| match k {
            "COBLANG_WASM_SYSROOT" => Some(String::from("   ")),
            "WASI_SDK_PATH" => Some(wasi_sdk.display().to_string()),
            _ => None,
        },
        &fake,
    )?;
    assert_eq!(resolved.wasi_lib_dir, Some(wasi_lib));
    Ok(())
}
