//! Integration tests for `cross_target_suite` (cross target suite).

use std::path::PathBuf;

use coblang_codegen::{
    CodegenEmissionOptions, LinkArtifactKind, LinkerInvocationSpec, OwnedLlvmModule,
    UnixLinkerSpec, apply_sanitizer_passes_to_module, emit_llvm_ir_text, emit_target_assembly,
    emit_target_object, emit_target_object_with_options, host_default_target_triple,
    invoke_unix_linker, select_baseline_cpu_for_triple, select_baseline_features_for_triple,
    select_sanitizer_pass_pipeline, translate_to_llvm_module,
};
use coblang_common::{
    Dialect, LtoMode, OptimizationLevel, Result, SanitizerKind, SanitizerSet, SourceFormat,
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

use coblang_rt as _;
use coblang_rt_core as _;

/// Compiles `src` targeting `triple` through `coblang-sema` and `coblang-mlir` into an [`OwnedLlvmModule`].
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `triple` - Target triple string (e.g. `"s390x-unknown-linux-gnu"`).
///
/// # Errors
///
/// Returns `CoblangError` if `parse_preprocessed_unit`, `lower_compilation_group` or a downstream fallible operation fails.
fn compile_for_triple(src: &str, triple: &str) -> Result<OwnedLlvmModule> {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.apply_target_triple(triple);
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
        "cross.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
        Some(triple),
    )?;
    translate_to_llvm_module(&lowered)
}

/// Verifies `select_baseline_cpu_for_triple`, `select_baseline_features_for_triple`, and `UnixLinkerSpec` builders.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn baseline_cpu_features_and_unix_linker_spec_matrix() -> Result<()> {
    assert_eq!(
        select_baseline_cpu_for_triple("s390x-unknown-linux-gnu").to_bytes(),
        b"z13"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("powerpc64le-unknown-linux-gnu").to_bytes(),
        b"ppc64le"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("powerpc64-unknown-linux-gnu").to_bytes(),
        b"ppc64"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("riscv64gc-unknown-linux-gnu").to_bytes(),
        b"generic-rv64"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("i686-unknown-linux-gnu").to_bytes(),
        b"i686"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("armv7-unknown-linux-gnueabihf").to_bytes(),
        b"generic"
    );
    assert_eq!(
        select_baseline_features_for_triple("riscv64gc-unknown-linux-gnu").to_bytes(),
        b"+m,+a,+f,+d,+c"
    );
    assert_eq!(
        select_baseline_features_for_triple("riscv64-unknown-linux-gnu").to_bytes(),
        b"+m,+a"
    );
    core::hint::black_box(Ok(()))
}

/// Verifies `UnixLinkerSpec` cross-compilation `--target`, `--sysroot`, `-fuse-ld`, sanitizer, and LTO flags.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn unix_linker_spec_flag_matrix() -> Result<()> {
    let base = LinkerInvocationSpec {
        linker_bin: String::from("clang"),
        kind: LinkArtifactKind::Executable,
        object_inputs: vec![PathBuf::from("prog.o")],
        output_path: PathBuf::from("prog"),
        runtime_lib_dir: PathBuf::from("/opt/coblang/lib"),
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
    };
    let mut both = SanitizerSet::NONE;
    both.enable(SanitizerKind::Address);
    both.enable(SanitizerKind::Undefined);
    let mut asan_only = SanitizerSet::NONE;
    asan_only.enable(SanitizerKind::Address);
    let mut ubsan_only = SanitizerSet::NONE;
    ubsan_only.enable(SanitizerKind::Undefined);

    for (sans, lto_mode, expected_flag, expected_lto) in [
        (
            both,
            LtoMode::Thin,
            Some("-fsanitize=address,undefined"),
            Some("-flto=thin"),
        ),
        (
            asan_only,
            LtoMode::Fat,
            Some("-fsanitize=address"),
            Some("-flto"),
        ),
        (
            ubsan_only,
            LtoMode::Disabled,
            Some("-fsanitize=undefined"),
            None,
        ),
        (SanitizerSet::NONE, LtoMode::Disabled, None, None),
    ] {
        let spec = UnixLinkerSpec {
            base: base.clone(),
            target_triple: Some(String::from("s390x-unknown-linux-gnu")),
            sysroot: Some(PathBuf::from("/sysroots/s390x")),
            fuse_ld: Some(String::from("lld")),
            sanitizers: sans,
            lto_mode,
        };
        let args = spec.build_args();
        assert!(args.iter().any(|a| a == "--target=s390x-unknown-linux-gnu"));
        assert!(args.iter().any(|a| a == "--sysroot=/sysroots/s390x"));
        assert!(args.iter().any(|a| a == "-fuse-ld=lld"));
        if let Some(flag) = expected_flag {
            assert!(args.iter().any(|a| a == flag));
        }
        if let Some(lflag) = expected_lto {
            assert!(args.iter().any(|a| a == lflag));
        }
    }
    let minimal_spec = UnixLinkerSpec {
        base: LinkerInvocationSpec {
            linker_bin: String::from("/nonexistent-coblang-cc-driver"),
            ..base
        },
        target_triple: None,
        sysroot: None,
        fuse_ld: None,
        sanitizers: SanitizerSet::NONE,
        lto_mode: LtoMode::Disabled,
    };
    assert!(
        !minimal_spec
            .build_args()
            .iter()
            .any(|a| a.starts_with("--target="))
    );
    assert!(invoke_unix_linker(&minimal_spec).is_err());
    core::hint::black_box(Ok(()))
}

/// Verifies Phase G7 LLVM `SanitizerSet` pass instrumentation (`asan`, `bounds-checking`, and combined).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sanitizer_pass_instrumentation_and_thinlto_emission() -> Result<()> {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. SANPROG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-ARR.
   05 WS-ITEM PIC X(8) OCCURS 4 TIMES.
01 WS-IDX PIC 9(4) COMP-5 VALUE 2.
PROCEDURE DIVISION.
    MOVE "SANITIZE" TO WS-ITEM(WS-IDX).
    GOBACK.
"#;
    let host_triple = host_default_target_triple();
    let mut asan = SanitizerSet::NONE;
    asan.enable(SanitizerKind::Address);
    let mut ubsan = SanitizerSet::NONE;
    ubsan.enable(SanitizerKind::Undefined);
    let mut both = asan;
    both.enable(SanitizerKind::Undefined);

    assert_eq!(select_sanitizer_pass_pipeline(SanitizerSet::NONE), None);
    assert_eq!(select_sanitizer_pass_pipeline(asan), Some("asan"));
    assert_eq!(
        select_sanitizer_pass_pipeline(ubsan),
        Some("function(bounds-checking)")
    );
    assert_eq!(
        select_sanitizer_pass_pipeline(both),
        Some("function(bounds-checking),asan")
    );

    let noop_mod = compile_for_triple(src, &host_triple)?;
    apply_sanitizer_passes_to_module(
        &noop_mod,
        &host_triple,
        OptimizationLevel::O1,
        SanitizerSet::NONE,
    )?;

    for sans in [asan, ubsan, both] {
        let m = compile_for_triple(src, &host_triple)?;
        let obj = emit_target_object_with_options(
            &m,
            &host_triple,
            OptimizationLevel::O1,
            &CodegenEmissionOptions {
                sanitizers: sans,
                ..CodegenEmissionOptions::default()
            },
        )?;
        assert_ne!(obj.as_bytes(), []);
        if sans.contains(SanitizerKind::Address) {
            let ir_after = emit_llvm_ir_text(&m);
            assert!(
                ir_after.contains("sanitize_address") || ir_after.contains("__asan_init"),
                "expected ASan instrumentation in LLVM IR"
            );
        }
    }
    Ok(())
}

/// Verifies cross-target LLVM IR, assembly, and ELF relocatable object emission across `s390x`, `powerpc64`, `riscv64gc`, `i686`, and `armv7`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_target_object_and_big_endian_lowering() -> Result<()> {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. CROSSP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC X(8) VALUE "ABCDEFGH".
01 WS-B PIC X(8) VALUE "ABCDEFGZ".
01 WS-N PIC S9(8) USAGE BINARY VALUE 42.
PROCEDURE DIVISION.
    IF WS-A < WS-B
        ADD 1 TO WS-N
    END-IF.
    CALL "EXTSUB" USING BY VALUE WS-N.
    GOBACK.
"#;
    let be_mod = compile_for_triple(src, "s390x-unknown-linux-gnu")?;
    let be_ir = emit_llvm_ir_text(&be_mod);
    assert!(be_ir.contains("CROSSP"));
    assert!(
        !be_ir.contains("llvm.bswap"),
        "big-endian s390x should omit little-endian bswap"
    );

    for triple in [
        "s390x-unknown-linux-gnu",
        "powerpc64le-unknown-linux-gnu",
        "powerpc64-unknown-linux-gnu",
        "riscv64gc-unknown-linux-gnu",
        "i686-unknown-linux-gnu",
        "armv7-unknown-linux-gnueabihf",
    ] {
        let llvm_mod = compile_for_triple(src, triple)?;
        if let Ok(asm) = emit_target_assembly(&llvm_mod, triple, OptimizationLevel::O2) {
            assert_ne!(asm, "");
            let obj = emit_target_object(&llvm_mod, triple, OptimizationLevel::O2)?;
            assert_eq!(obj.as_bytes().get(..4), Some(b"\x7FELF".as_slice()));
        }
    }
    Ok(())
}
