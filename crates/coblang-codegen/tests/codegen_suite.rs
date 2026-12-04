//! Exhaustive unit, FFI error-guard, and native execution tests for `coblang-codegen`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_codegen::linker::has_runtime_lib;
use coblang_codegen::llvm_bridge::{
    check_emit_buffer_result, consume_llvm_error_message, is_module_private_helper_symbol,
    map_codegen_opt_level, maybe_internalize_value, select_baseline_cpu_for_triple,
    translate_raw_mlir_op,
};
use coblang_codegen::{
    LinkArtifactKind, LinkerInvocationSpec, active_llvm_toolchain_version, emit_llvm_ir_text,
    emit_target_assembly, emit_target_object, host_default_target_triple, invoke_system_linker,
    locate_runtime_lib_dir, normalize_target_assembly_for_gnu_as, resolve_output_path,
    translate_to_llvm_module,
};
use coblang_common::{CoblangError, Dialect, OptimizationLevel, Result, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_mlir_ffi::llvm_c::core::{
    LLVMCreateMemoryBufferWithMemoryRangeCopy, LLVMCreateMessage,
};
use coblang_mlir_ffi::llvm_c::target_machine::LLVMCodeGenOptLevel;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

use coblang_rt_core as _;

/// Force Cargo to link `coblang-rt-abi` (`libcoblang_rt`) when building this test suite.
use coblang_rt as _;

/// Monotonic counter for isolated test directories.
static CG_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated temporary directory for codegen/linker tests.
fn make_temp_dir() -> Result<PathBuf> {
    let n = CG_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-codegen-test-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Compiles `src` through `coblang-mlir` and translates to `OwnedLlvmModule`.
///
/// # Arguments
///
/// * `src` - COBOL source text.
/// * `main_mode` - Whether to synthesize `@main`.
fn compile_cobol_to_llvm_mod(
    src: &str,
    main_mode: MainEntryMode,
) -> Result<coblang_codegen::OwnedLlvmModule> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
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
        "prog.cob",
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
    let lowered = lower_cobol_to_llvm_mlir(&ctx, &verified, OptimizationLevel::O2, main_mode)?;
    translate_to_llvm_module(&lowered)
}

/// Verifies `.ll`, `.s`, `.o` emission, `OptimizationLevel` mapping, and `llvm_bridge` error guards.
#[test]
fn llvm_bridge_ir_asm_object_and_error_guards() -> Result<()> {
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O0),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelNone
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O1),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelLess
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O2),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::Os),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault
    );
    assert_eq!(
        map_codegen_opt_level(OptimizationLevel::O3),
        LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive
    );
    assert_eq!(
        select_baseline_cpu_for_triple("arm64-apple-darwin24.0.0"),
        c"apple-m1"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("aarch64-apple-darwin"),
        c"apple-m1"
    );
    assert_eq!(
        select_baseline_cpu_for_triple("x86_64-unknown-linux-gnu"),
        c"generic"
    );

    assert!(is_module_private_helper_symbol(b"__cobol_proc_m11_mk_0_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_idx_scratch"));
    assert!(is_module_private_helper_symbol(b"__coblang_m20_oo_guard"));
    assert!(is_module_private_helper_symbol(b"__coblang_rc_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_const_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_call_name_0"));
    assert!(is_module_private_helper_symbol(b"__coblang_m20_scratch_0"));
    assert!(!is_module_private_helper_symbol(b"main"));
    assert!(!is_module_private_helper_symbol(b"__coblang_prog_MAIN"));
    assert!(!is_module_private_helper_symbol(b"__coblang_cancel_MAIN"));
    assert!(!is_module_private_helper_symbol(b"__coblang_primary_MAIN"));

    let src = "IDENTIFICATION DIVISION.
PROGRAM-ID. CG1.
PROCEDURE DIVISION.
DISPLAY 'HELLO-CG'.
STOP RUN 0.
";
    let llvm_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;

    let ll = emit_llvm_ir_text(&llvm_mod);
    assert!(ll.contains("@main"));

    let triple = host_default_target_triple();
    assert_ne!(triple, "");

    let asm = emit_target_assembly(&llvm_mod, &triple, OptimizationLevel::O1)?;
    assert_ne!(asm, "");
    assert!(!asm.contains(".prefalign"));

    // Cross-target x86_64 ELF assembly emission must never leak LLVM 23 `.prefalign` directives.
    let x86_asm =
        emit_target_assembly(&llvm_mod, "x86_64-unknown-linux-gnu", OptimizationLevel::O0)?;
    assert!(!x86_asm.contains(".prefalign"));

    // Unit-test every branch of `normalize_target_assembly_for_gnu_as`.
    assert_eq!(
        normalize_target_assembly_for_gnu_as("\t.text\n\t.p2align\t4\n"),
        "\t.text\n\t.p2align\t4\n"
    );
    assert_eq!(
        normalize_target_assembly_for_gnu_as(
            "\t.text\n\t.prefalign\t4, .Lfunc_end0, nop\n.prefalign_sym:\n\t.prefalign , nop\n\t.prefalign 5, .Lend, 0x90"
        ),
        "\t.text\n\t.p2align\t4\n.prefalign_sym:\n\t.prefalign , nop\n\t.p2align\t5"
    );

    let obj = emit_target_object(&llvm_mod, &triple, OptimizationLevel::O2)?;
    assert_eq!(obj.target_triple(), triple);
    assert_ne!(obj.as_bytes(), []);
    assert_ne!(obj.into_bytes(), [] as [u8; 0]);

    // Invalid target triple and interior NUL target triple errors.
    assert!(matches!(
        emit_target_assembly(&llvm_mod, "bogus-unknown-triple-xyz", OptimizationLevel::O0),
        Err(CoblangError::CodegenTarget { .. })
    ));
    assert!(matches!(
        emit_target_object(&llvm_mod, "bad\0triple", OptimizationLevel::O0),
        Err(CoblangError::CodegenTarget { .. })
    ));

    // Negative `translate_raw_mlir_op`: unlowered `cobol.program` cannot be translated to LLVM IR.
    test_unlowered_mlir_translation_rejection(src)?;
    test_low_level_buffer_and_message_helpers()
}

/// Verifies `translate_raw_mlir_op` cleanly returns `CoblangError::CodegenTarget` on unlowered `cobol.*` ops.
///
/// # Arguments
///
/// * `src` - Valid COBOL source text.
fn test_unlowered_mlir_translation_rejection(src: &str) -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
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
        "u.cob",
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
    let raw_op = verified.as_module().as_operation().to_raw();
    assert!(matches!(
        translate_raw_mlir_op(raw_op),
        Err(CoblangError::CodegenTarget { .. })
    ));
    Ok(())
}

/// Exercises `consume_llvm_error_message` and `check_emit_buffer_result` boundary branches.
fn test_low_level_buffer_and_message_helpers() -> Result<()> {
    #[expect(
        unsafe_code,
        reason = "Testing null/non-null LLVM error message and zero-length memory buffer branches."
    )]
    // SAFETY: `LLVMCreateMessage` and `LLVMCreateMemoryBufferWithMemoryRangeCopy` allocate valid LLVM handles disposed by the functions under test.
    unsafe {
        assert_eq!(
            consume_llvm_error_message(core::ptr::null_mut()),
            "unknown LLVM target error"
        );
        let msg = LLVMCreateMessage(c"custom llvm msg".as_ptr());
        assert_eq!(consume_llvm_error_message(msg), "custom llvm msg");

        let err_res =
            check_emit_buffer_result(1, core::ptr::null_mut(), core::ptr::null_mut(), "t");
        assert!(matches!(err_res, Err(CoblangError::CodegenTarget { .. })));

        let empty_buf =
            LLVMCreateMemoryBufferWithMemoryRangeCopy(c"".as_ptr(), 0, c"empty".as_ptr());
        let empty_vec = check_emit_buffer_result(0, core::ptr::null_mut(), empty_buf, "t")?;
        assert_eq!(empty_vec.len(), 0);

        let ctx = coblang_mlir_ffi::llvm_c::core::LLVMContextCreate();
        let m = coblang_mlir_ffi::llvm_c::core::LLVMModuleCreateWithNameInContext(
            c"anon_test".as_ptr(),
            ctx,
        );
        let i8_ty = coblang_mlir_ffi::llvm_c::core::LLVMInt8TypeInContext(ctx);
        let anon_g = coblang_mlir_ffi::llvm_c::core::LLVMAddGlobal(m, i8_ty, c"".as_ptr());
        coblang_mlir_ffi::llvm_c::core::LLVMSetInitializer(
            anon_g,
            coblang_mlir_ffi::llvm_c::core::LLVMConstInt(i8_ty, 0, 0),
        );
        maybe_internalize_value(anon_g);
        coblang_mlir_ffi::llvm_c::core::LLVMDisposeModule(m);
        coblang_mlir_ffi::llvm_c::core::LLVMContextDispose(ctx);
    }
    Ok(())
}

/// Verifies `linker.rs` path resolution, runtime locator, executable/module linking, and error branches.
#[test]
fn linker_executable_shared_module_and_error_paths() -> Result<()> {
    let dir = make_temp_dir()?;

    // Path resolution: default ext, explicit relative file, explicit directory, explicit absolute file.
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("sub/prog.cob"), None, ""),
        dir.join("prog")
    );
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("prog.cob"), None, "so"),
        dir.join("prog.so")
    );
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("prog.cob"), Some("."), "so"),
        dir.join(".").join("prog.so")
    );
    let abs_out = dir.join("custom.bin");
    assert_eq!(
        resolve_output_path(&dir, std::path::Path::new("prog.cob"), abs_out.to_str(), ""),
        abs_out
    );
    assert_eq!(
        resolve_output_path(
            &dir,
            std::path::Path::new("rel_out.bin"),
            Some("rel_out.bin"),
            ""
        ),
        dir.join("rel_out.bin")
    );

    // Runtime locator failure vs directory-named-like-lib vs override hit vs current_exe hit.
    assert!(!has_runtime_lib(&dir));
    let dir_named_lib = dir.join("not_a_file");
    fs::create_dir_all(dir_named_lib.join("libcoblang_rt.a"))?;
    assert!(matches!(
        locate_runtime_lib_dir(Some(&dir_named_lib), None, &[]),
        Err(CoblangError::LinkerInvocation { .. })
    ));

    let fake_rt_dir = dir.join("fakert");
    fs::create_dir_all(&fake_rt_dir)?;
    fs::write(fake_rt_dir.join("libcoblang_rt.a"), b"stub")?;
    assert_eq!(
        locate_runtime_lib_dir(Some(&fake_rt_dir), None, &[])?,
        fake_rt_dir
    );

    let dist_prefix = dir.join("distpkg");
    fs::create_dir_all(dist_prefix.join("bin"))?;
    fs::create_dir_all(dist_prefix.join("lib"))?;
    fs::write(dist_prefix.join("lib/libcoblang_rt.a"), b"stub")?;
    assert_eq!(
        locate_runtime_lib_dir(None, Some(&dist_prefix.join("bin/coblang")), &[])?,
        dist_prefix.join("lib")
    );

    let exe_path = std::env::current_exe()?;
    let real_rt_dir = locate_runtime_lib_dir(None, Some(&exe_path), &[])?;

    link_and_run_native_artifacts(&dir, &real_rt_dir)?;

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

/// Compiles, links, and executes a shared module (`-m`) + standalone executable (`-x`), plus linker error cases.
///
/// # Arguments
///
/// * `dir` - Temporary working directory.
/// * `rt_dir` - Directory containing compiled `libcoblang_rt`.
fn link_and_run_native_artifacts(dir: &std::path::Path, rt_dir: &std::path::Path) -> Result<()> {
    let triple = host_default_target_triple();

    // 1. Build shared module `submod.so`.
    let mod_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. SUBMOD.
PROCEDURE DIVISION.
MOVE 7 TO RETURN-CODE.
EXIT PROGRAM.
";
    let mod_llvm = compile_cobol_to_llvm_mod(mod_src, MainEntryMode::OmitMain)?;
    let mod_obj = emit_target_object(&mod_llvm, &triple, OptimizationLevel::O1)?;
    let mod_o_path = dir.join("submod.o");
    let mod_so_path = dir.join("submod.so");
    fs::write(&mod_o_path, mod_obj.as_bytes())?;

    let mod_spec = LinkerInvocationSpec {
        linker_bin: String::from("cc"),
        kind: LinkArtifactKind::SharedModule,
        object_inputs: vec![mod_o_path],
        output_path: mod_so_path.clone(),
        runtime_lib_dir: rt_dir.to_path_buf(),
        extra_lib_dirs: vec![dir.to_path_buf()],
        extra_libs: vec![String::from("m")],
    };
    invoke_system_linker(&mod_spec)?;
    assert!(mod_so_path.is_file());

    // 2. Build executable `mainprog` calling `"SUBMOD"` dynamically and printing `"OK"`.
    let exe_src = "IDENTIFICATION DIVISION.
PROGRAM-ID. MAINPROG.
PROCEDURE DIVISION.
CALL 'SUBMOD'.
DISPLAY 'OK'.
STOP RUN.
";
    let exe_llvm = compile_cobol_to_llvm_mod(exe_src, MainEntryMode::EmitMain)?;
    let exe_obj = emit_target_object(&exe_llvm, &triple, OptimizationLevel::O2)?;
    let exe_o_path = dir.join("mainprog.o");
    let exe_bin_path = dir.join("mainprog");
    fs::write(&exe_o_path, exe_obj.as_bytes())?;

    let exe_spec = LinkerInvocationSpec {
        linker_bin: String::from("cc"),
        kind: LinkArtifactKind::Executable,
        object_inputs: vec![exe_o_path.clone()],
        output_path: exe_bin_path.clone(),
        runtime_lib_dir: rt_dir.to_path_buf(),
        extra_lib_dirs: Vec::new(),
        extra_libs: Vec::new(),
    };
    invoke_system_linker(&exe_spec)?;

    let run_out = Command::new(&exe_bin_path).current_dir(dir).output()?;
    assert_eq!(run_out.status.code(), Some(7));
    assert_eq!(run_out.stdout, [b'O', b'K', 0x0A]);

    // 3. Missing linker binary + failing linker exit code branches.
    let bad_bin = LinkerInvocationSpec {
        linker_bin: String::from("/definitely/missing/linker-xyz"),
        ..exe_spec.clone()
    };
    assert!(matches!(
        invoke_system_linker(&bad_bin),
        Err(CoblangError::LinkerInvocation {
            exit_code: None,
            ..
        })
    ));

    let bad_obj = dir.join("invalid.o");
    fs::write(&bad_obj, b"not an object file")?;
    let bad_link = LinkerInvocationSpec {
        object_inputs: vec![bad_obj],
        output_path: dir.join("fail.bin"),
        ..exe_spec
    };
    assert!(matches!(
        invoke_system_linker(&bad_link),
        Err(CoblangError::LinkerInvocation {
            exit_code: Some(_),
            ..
        })
    ));
    Ok(())
}

/// Lowers free-form COBOL `src` into `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `src` - Free-form COBOL source text.
fn lower_cobol_hir(
    src: &str,
) -> Result<(SourceMap, SymbolInterner, coblang_hir::ResolvedHirModule)> {
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let pp = preprocess_source_file(
        "dwarf_test.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &dcfg, &mut interner, &mut sink)?;
    Ok((sm, interner, hir))
}

/// Multi-unit COBOL source exercising UDFs, OO classes, nested programs, and all storage sections for DWARF tests.
const RICH_DWARF_COBOL: &str = "
IDENTIFICATION DIVISION.
FUNCTION-ID. DBL-FN.
DATA DIVISION.
LINKAGE SECTION.
01 LK-IN PIC 9(4) COMP-5.
01 LK-OUT PIC 9(4) COMP-5.
PROCEDURE DIVISION USING LK-IN RETURNING LK-OUT.
    MOVE LK-IN TO LK-OUT.
    GOBACK.
END FUNCTION DBL-FN.

IDENTIFICATION DIVISION.
CLASS-ID. DEMO-CLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. PING-M.
PROCEDURE DIVISION.
    EXIT METHOD.
END METHOD PING-M.
END OBJECT.
END CLASS DEMO-CLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. MAIN-DBG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-GRP.
   05 WS-ALPHA PIC X(6) VALUE 'HELLO '.
   05 FILLER PIC X(2) VALUE '!!'.
   05 WS-DEC PIC S9(5)V99 COMP-3 VALUE -12.34.
01 WS-UBIN PIC 9(4) COMP-5 VALUE 9.
01 WS-FLT COMP-2 VALUE 1.5.
01 WS-PTR USAGE POINTER.
01 WS-IDX USAGE INDEX.
LOCAL-STORAGE SECTION.
01 LS-GRP.
   05 LS-A PIC S9(4) COMP-5 VALUE -3.
   05 LS-B PIC X(4) VALUE 'ABCD'.
LINKAGE SECTION.
01 LK-BUF PIC X(4).
PROCEDURE DIVISION.
P-START.
    PERFORM P-WORK.
    STOP RUN.
P-WORK.
    DISPLAY WS-ALPHA.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-DBG.
PROCEDURE DIVISION.
    EXIT PROGRAM.
END PROGRAM SUB-DBG.
END PROGRAM MAIN-DBG.

IDENTIFICATION DIVISION.
PROGRAM-ID. AUX-DBG.
PROCEDURE DIVISION.
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-DBG.
PROCEDURE DIVISION.
    EXIT PROGRAM.
END PROGRAM SUB-DBG.
END PROGRAM AUX-DBG.
";

/// Appends duplicate/missing/declaration symbol entries to `cu_spec` to exercise all FFI guard branches.
///
/// # Arguments
///
/// * `cu_spec` - Mutable [`coblang_codegen::DwarfCompileUnitSpec`].
fn augment_spec_with_guard_entries(cu_spec: &mut coblang_codegen::DwarfCompileUnitSpec) {
    use coblang_codegen::debug_info::{
        DwarfDataTypeKind, DwarfGlobalVarSpec, DwarfLocalVarSpec, DwarfSubprogramSpec,
    };
    if let Some(first_g) = cu_spec.global_variables.first().cloned() {
        cu_spec.global_variables.push(DwarfGlobalVarSpec {
            name: String::from("DUP-ROOT"),
            byte_offset: 0,
            ..first_g
        });
    }
    cu_spec.global_variables.push(DwarfGlobalVarSpec {
        name: String::from("MISSING-GLOB"),
        global_symbol: String::from("__definitely_missing_global"),
        line: 1,
        byte_offset: 0,
        byte_size: 4,
        type_kind: DwarfDataTypeKind::UnsignedInteger,
    });
    for (nm, lnk) in [
        ("MISSING-FN", "__definitely_missing_fn"),
        ("EXT-DECL-FN", "coblang_rt_init"),
    ] {
        cu_spec.subprograms.push(DwarfSubprogramSpec {
            name: String::from(nm),
            linkage_name: String::from(lnk),
            line: 1,
            is_local_to_unit: false,
            local_variables: Vec::new(),
        });
    }
    if let Some(first_sp) = cu_spec.subprograms.first_mut() {
        first_sp.local_variables.push(DwarfLocalVarSpec {
            name: String::from("MISSING-BACKING-LOCAL"),
            storage_symbol: String::from("__definitely_missing_local_backing"),
            line: 1,
            byte_offset: 0,
            byte_size: 4,
            type_kind: DwarfDataTypeKind::SignedInteger,
        });
    }
}

/// Exhaustively verifies DWARF debug info spec synthesis and LLVM IR/object emission across
/// programs, UDFs, OO classes, nested units, and all COBOL data categories.
#[test]
fn dwarf_debug_info_emission_and_hir_type_coverage() -> Result<()> {
    use coblang_codegen::debug_info::{
        DwarfDataTypeKind, build_dwarf_compile_unit_spec, classify_hir_dwarf_type,
        emit_dwarf_debug_info,
    };
    use coblang_common::{ByteLength, ByteOffset, DataItemId, SymbolId};
    use coblang_hir::HirType;

    let (sm, mut interner, mut resolved) = lower_cobol_hir(RICH_DWARF_COBOL)?;
    let filler_sym = interner.intern("FILLER")?;
    if let Some(first_prog) = resolved.0.programs.first_mut() {
        let synthetic_span = coblang_common::SourceSpan::new(
            coblang_common::FileId::new(999),
            ByteOffset::ZERO,
            ByteLength::new(1),
            coblang_common::ExpansionId::ROOT,
        );
        first_prog.span = synthetic_span;
        if let Some(base_item) = first_prog.data_items.first().cloned() {
            for (id_raw, sym_opt, ty) in [
                (9999, Some(SymbolId::new(99999)), HirType::Index),
                (9998, Some(filler_sym), HirType::Pointer),
                (9997, Some(first_prog.name), HirType::ProgramPointer),
            ] {
                let mut clone_it = base_item.clone();
                clone_it.id = DataItemId::new(id_raw);
                clone_it.name = sym_opt;
                clone_it.ty = ty;
                clone_it.span = synthetic_span;
                first_prog.data_items.push(clone_it);
            }
        }
    }
    assert_eq!(
        classify_hir_dwarf_type(&HirType::ObjectRef { class_sym: None }),
        DwarfDataTypeKind::Pointer
    );

    let mut cu_spec = build_dwarf_compile_unit_spec(
        &resolved.0,
        &sm,
        &interner,
        std::path::Path::new(""),
        OptimizationLevel::O0,
    );
    assert_eq!(cu_spec.source_filename, "stdin.cob");
    assert_eq!(
        cu_spec.producer,
        active_llvm_toolchain_version().dwarf_producer()
    );
    augment_spec_with_guard_entries(&mut cu_spec);

    let (sm_clean, int_clean, clean_hir) = lower_cobol_hir(RICH_DWARF_COBOL)?;
    let mlir_ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&mlir_ctx, &clean_hir, &sm_clean, &int_clean)?;
    let lowered = lower_cobol_to_llvm_mlir(
        &mlir_ctx,
        &verified,
        OptimizationLevel::O1,
        MainEntryMode::EmitMain,
    )?;
    let llvm_mod = translate_to_llvm_module(&lowered)?;
    emit_dwarf_debug_info(&llvm_mod, &cu_spec)?;
    emit_dwarf_debug_info(&llvm_mod, &cu_spec)?;

    let ir_txt = emit_llvm_ir_text(&llvm_mod);
    assert!(ir_txt.contains("!DICompileUnit("));
    assert!(ir_txt.contains("!DISubprogram("));
    assert!(ir_txt.contains("!DILocalVariable("));
    assert!(ir_txt.contains("!DIGlobalVariableExpression("));
    let obj = emit_target_object(
        &llvm_mod,
        &host_default_target_triple(),
        OptimizationLevel::O1,
    )?;
    assert_ne!(obj.as_bytes().len(), 0);
    Ok(())
}

/// Verifies DWARF module-flag bootstrap, external global declaration handling, `USAGE BIT` fallback,
/// and `LLVMVerifyModule` error propagation.
#[test]
fn dwarf_debug_info_synthetic_module_and_verifier_guards() -> Result<()> {
    use coblang_codegen::debug_info::{
        DwarfDataTypeKind, DwarfGlobalVarSpec, build_dwarf_compile_unit_spec,
        emit_dwarf_debug_info, new_synthetic_dwarf_test_module,
    };

    let (df_sm, df_int, df_hir) = lower_cobol_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. DFP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-DF USAGE FLOAT-DECIMAL-16.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    assert_eq!(df_hir.0.programs.len(), 1);
    let df_spec = build_dwarf_compile_unit_spec(
        &df_hir.0,
        &df_sm,
        &df_int,
        std::path::Path::new("df.cob"),
        OptimizationLevel::O0,
    );
    assert_eq!(df_spec.subprograms.len(), 1);

    let (sm_bit, mut int_bit, bit_hir) = lower_cobol_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. BITP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 B PIC 1 USAGE BIT.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let bad_float_sym = int_bit.intern("NOT_A_VALID_FLOAT")?;
    let mut bad_val_hir = bit_hir.0.clone();
    if let Some(p0) = bad_val_hir.programs.first_mut()
        && let Some(it0) = p0
            .data_items
            .iter_mut()
            .find(|it| matches!(it.ty, coblang_hir::HirType::Bit { .. }))
    {
        it0.initial_value = Some(coblang_hir::HirConstValue::Float(bad_float_sym));
    }
    let bad_val_spec = build_dwarf_compile_unit_spec(
        &bad_val_hir,
        &sm_bit,
        &int_bit,
        std::path::Path::new("/tmp/bad_val.cob"),
        OptimizationLevel::O0,
    );
    assert_eq!(bad_val_spec.global_variables.len(), 0);

    let mut synth_spec = build_dwarf_compile_unit_spec(
        &bit_hir.0,
        &sm_bit,
        &int_bit,
        std::path::Path::new("/tmp/bit.cob"),
        OptimizationLevel::O2,
    );
    assert!(synth_spec.is_optimized);
    synth_spec.global_variables.push(DwarfGlobalVarSpec {
        name: String::from("EXT-GLOB"),
        global_symbol: String::from("__ext_decl_global"),
        line: 1,
        byte_offset: 0,
        byte_size: 4,
        type_kind: DwarfDataTypeKind::SignedInteger,
    });
    synth_spec
        .subprograms
        .push(coblang_codegen::DwarfSubprogramSpec {
            name: String::from("EXT-FN"),
            linkage_name: String::from("__ext_decl_fn"),
            line: 1,
            is_local_to_unit: false,
            local_variables: Vec::new(),
        });

    let synth_ok = new_synthetic_dwarf_test_module(false);
    emit_dwarf_debug_info(&synth_ok, &synth_spec)?;

    let synth_bad = new_synthetic_dwarf_test_module(true);
    assert!(matches!(
        emit_dwarf_debug_info(&synth_bad, &synth_spec),
        Err(CoblangError::CodegenTarget { .. })
    ));
    Ok(())
}

/// Exercises `optimize_llvm_module`, `run_llvm_pass_pipeline`, and `consume_llvm_error_ref` across all presets and failure branches.
#[test]
fn llvm_middle_end_pass_builder_presets_and_errors() -> Result<()> {
    use coblang_codegen::llvm_bridge::consume_llvm_error_ref;
    use coblang_codegen::{optimize_llvm_module, run_llvm_pass_pipeline};
    use coblang_mlir_ffi::llvm_c::error_handling::LLVMCreateStringError;

    let src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. PBOPT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-X PIC S9(9) COMP-5 VALUE 41.\nPROCEDURE DIVISION.\nADD 1 TO WS-X.\nSTOP RUN 0.\n";
    let triple = host_default_target_triple();

    for opt in [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
        OptimizationLevel::O3,
        OptimizationLevel::Os,
    ] {
        let m = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
        optimize_llvm_module(&m, &triple, opt)?;
        if opt == OptimizationLevel::Os {
            assert!(emit_llvm_ir_text(&m).contains("optsize"));
        }
        let obj = emit_target_object(&m, &triple, opt)?;
        assert_ne!(obj.as_bytes(), []);
    }

    let err_mod = compile_cobol_to_llvm_mod(src, MainEntryMode::EmitMain)?;
    assert!(matches!(
        run_llvm_pass_pipeline(
            &err_mod,
            "bad\0triple",
            "default<O2>",
            OptimizationLevel::O2
        ),
        Err(CoblangError::CodegenTarget { .. })
    ));
    assert!(matches!(
        run_llvm_pass_pipeline(
            &err_mod,
            "unknown-bogus-triple",
            "default<O2>",
            OptimizationLevel::O2
        ),
        Err(CoblangError::CodegenTarget { .. })
    ));
    assert!(matches!(
        run_llvm_pass_pipeline(&err_mod, &triple, "bad\0pass", OptimizationLevel::O2),
        Err(CoblangError::LlvmPassBuilderFailure { .. })
    ));
    assert!(matches!(
        run_llvm_pass_pipeline(
            &err_mod,
            &triple,
            "nonexistent-pass-xyz",
            OptimizationLevel::O3
        ),
        Err(CoblangError::LlvmPassBuilderFailure { .. })
    ));

    #[expect(
        unsafe_code,
        reason = "Audited FFI test exercising `LLVMCreateStringError` + `consume_llvm_error_ref`."
    )]
    // SAFETY: `LLVMCreateStringError` creates a fresh `LLVMErrorRef` consumed immediately by `consume_llvm_error_ref`.
    let consumed = unsafe { consume_llvm_error_ref(LLVMCreateStringError(c"pb-err".as_ptr())) };
    assert!(consumed.contains("pb-err"));
    Ok(())
}
