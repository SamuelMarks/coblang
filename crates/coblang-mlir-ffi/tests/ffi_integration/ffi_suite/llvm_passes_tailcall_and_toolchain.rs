//! Split test slice `llvm_passes_tailcall_and_toolchain` for `ffi_suite`.

use super::*;

/// Appends `llvm`, `func`, `scf`, and `cf` dialect operations into `module` and verifies pass execution.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dialects_and_pass_manager_pipeline_coverage() -> Result<()> {
    let ctx = make_loaded_context();
    let loc = Location::unknown(&ctx);
    let i1_ty: Type<'_> = IntegerType::new(&ctx, 1).into();
    let i32_ty: Type<'_> = IntegerType::new(&ctx, 32).into();
    let ptr_ty = llvm::r#type::pointer(&ctx, 0);
    let arr_ty = llvm::r#type::array(i32_ty, 2);
    assert_ne!(arr_ty, ptr_ty);

    let mut module = Module::new(loc);
    let helper_ty = FunctionType::new(&ctx, &[i32_ty], &[i32_ty]);
    let helper_body = Region::new();
    let hblk = helper_body.append_block(Block::new(&[(i32_ty, loc)]));
    assert!(hblk.argument(1).is_err());
    let harg_ref = hblk.argument(0)?;
    assert_eq!(harg_ref.r#type(), i32_ty);
    let harg: Value<'_, '_> = harg_ref.into();
    let hc1: Value<'_, '_> = hblk
        .append_operation(arith::constant(
            &ctx,
            IntegerAttribute::new(i32_ty, 1).into(),
            loc,
        ))
        .result(0)?
        .into();
    let hsum_op = hblk.append_operation(arith::addi(harg, hc1, loc));
    let hsum_res = hsum_op.result(0)?;
    assert_eq!(hsum_res.r#type(), i32_ty);
    let hsum: Value<'_, '_> = hsum_res.into();
    assert_eq!(hsum, hsum);
    assert_eq!(hsum_op.operand(0)?, harg);
    assert!(hsum_op.operand(9).is_err());
    assert!(hsum_op.result(9).is_err());
    assert!(hsum_op.region(0).is_err());
    let ret_op = hblk.append_operation(func::r#return(&[hsum], loc));
    assert!(ret_op.next_in_block().is_none());
    let appended_helper = module.body().append_operation(func::func(
        &ctx,
        StringAttribute::new(&ctx, "helper"),
        TypeAttribute::new(helper_ty.into()),
        helper_body,
        &[(
            Identifier::new(&ctx, "sym_visibility"),
            StringAttribute::new(&ctx, "private").into(),
        )],
        loc,
    ));
    assert!(appended_helper.region(0)?.first_block().is_some());
    let _ignored = &*appended_helper.region(0)?;

    let drv_reg = Region::new();
    let entry = drv_reg.append_block(Block::new(&[]));
    let target_a = drv_reg.append_block(Block::new(&[(i32_ty, loc)]));
    let target_b = drv_reg.append_block(Block::new(&[]));
    let unreach_blk = drv_reg.append_block(Block::new(&[]));
    assert_eq!(entry, entry);
    assert_ne!(entry, target_a);
    assert_eq!(entry.next_in_region(), Some(target_a));
    assert_eq!(unreach_blk.next_in_region(), None);

    let swapped = build_arith_chain(&ctx, &entry, loc)?;
    let (one, if_res) = build_llvm_and_scf_ops(&ctx, &entry, helper_ty, swapped, loc)?;

    let cond_true: Value<'_, '_> = entry
        .append_operation(arith::constant(
            &ctx,
            IntegerAttribute::new(i1_ty, 1).into(),
            loc,
        ))
        .result(0)?
        .into();
    let _ignored = entry.append_operation(cf::cond_br(
        &ctx,
        cond_true,
        &target_a,
        &target_b,
        &[if_res],
        &[],
        loc,
    ));
    let ta_arg: Value<'_, '_> = target_a.argument(0)?.into();
    let _ignored = target_a.append_operation(func::r#return(&[ta_arg], loc));
    let _ignored = target_b.append_operation(cf::br(&target_a, &[one], loc));
    let _ignored = unreach_blk.append_operation(llvm::unreachable(loc));
    let _ignored = module.body().append_operation(func::func(
        &ctx,
        StringAttribute::new(&ctx, "driver"),
        TypeAttribute::new(FunctionType::new(&ctx, &[], &[i32_ty]).into()),
        drv_reg,
        &[],
        loc,
    ));

    append_llvm_return_stubs(&ctx, &module, loc, i32_ty)?;
    assert!(
        module
            .body()
            .first_operation()
            .and_then(|o| o.next_in_block())
            .is_some()
    );
    assert!(module.as_operation().verify());
    run_full_pass_pipeline_and_error_check(&ctx, &mut module, loc, i32_ty)
}

/// Exercises `<llvm-c/Error.h>` and `<llvm-c/Transforms/PassBuilder.h>` C-API bindings on LLVM 20 & 23.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn llvm_pass_builder_and_error_handling_c_api_coverage() -> Result<()> {
    use std::ffi::CStr;

    use coblang_mlir_ffi::llvm_c::core::{
        LLVMContextCreate, LLVMContextDispose, LLVMDisposeModule, LLVMModuleCreateWithNameInContext,
    };
    use coblang_mlir_ffi::llvm_c::error_handling::{
        LLVMCreateStringError, LLVMDisposeErrorMessage, LLVMGetErrorMessage,
    };
    use coblang_mlir_ffi::llvm_c::target::coblang_llvm_initialize_all_targets;
    use coblang_mlir_ffi::llvm_c::transforms::{
        LLVMCreatePassBuilderOptions, LLVMDisposePassBuilderOptions,
        LLVMPassBuilderOptionsSetLoopUnrolling, LLVMPassBuilderOptionsSetLoopVectorization,
        LLVMPassBuilderOptionsSetMergeFunctions, LLVMPassBuilderOptionsSetSLPVectorization,
        LLVMRunPasses,
    };

    #[expect(
        unsafe_code,
        reason = "Audited FFI test exercising `<llvm-c/Error.h>` and `<llvm-c/Transforms/PassBuilder.h>`."
    )]
    // SAFETY: Audited FFI test creating an isolated LLVMContext/LLVMModule, exercising PassBuilder success and error paths, and disposing all handles.
    unsafe {
        coblang_llvm_initialize_all_targets();
        let str_err = LLVMCreateStringError(c"synthetic error".as_ptr());
        assert!(!str_err.is_null());
        let raw_msg = LLVMGetErrorMessage(str_err);
        assert!(
            CStr::from_ptr(raw_msg)
                .to_string_lossy()
                .contains("synthetic")
        );
        LLVMDisposeErrorMessage(raw_msg);

        let ctx = LLVMContextCreate();
        let module = LLVMModuleCreateWithNameInContext(c"pb_test".as_ptr(), ctx);
        let opts = LLVMCreatePassBuilderOptions();
        LLVMPassBuilderOptionsSetLoopVectorization(opts, 1);
        LLVMPassBuilderOptionsSetSLPVectorization(opts, 1);
        LLVMPassBuilderOptionsSetLoopUnrolling(opts, 1);
        LLVMPassBuilderOptionsSetMergeFunctions(opts, 0);

        let ok_err = LLVMRunPasses(module, c"default<O2>".as_ptr(), ptr::null_mut(), opts);
        assert!(ok_err.is_null());

        let bad_err = LLVMRunPasses(
            module,
            c"unknown-invalid-pass-name".as_ptr(),
            ptr::null_mut(),
            opts,
        );
        assert!(!bad_err.is_null());
        let bad_msg = LLVMGetErrorMessage(bad_err);
        assert_ne!(CStr::from_ptr(bad_msg).to_string_lossy(), "");
        LLVMDisposeErrorMessage(bad_msg);

        LLVMDisposePassBuilderOptions(opts);
        LLVMDisposeModule(module);
        LLVMContextDispose(ctx);
    }
    core::hint::black_box(Ok(()))
}

/// Covers MSVC `toolchain_config` helpers (`candidate_llvm_config_paths_for_os` and `classify_llvm_link_mode`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn toolchain_config_msvc_and_quoted_paths_coverage() -> Result<()> {
    let win_inputs = ToolchainEnvInputs {
        mlir_200_prefix: Some(PathBuf::from("C:/custom-llvm-20")),
        mlir_230_prefix: Some(PathBuf::from("C:/custom-llvm-23")),
        ..ToolchainEnvInputs::default()
    };
    let win_all = candidate_llvm_config_paths_for_os(&win_inputs, None, TargetOsFamily::Windows);
    assert!(win_all.iter().any(|p| p.ends_with("llvm-config.exe")));
    let unix_all = candidate_llvm_config_paths_for_os(&win_inputs, None, TargetOsFamily::Linux);
    assert!(unix_all.iter().any(|p| p.ends_with("llvm-config")));

    assert_eq!(
        classify_llvm_link_mode(
            LlvmLinkOverride::ForceShared,
            "debug",
            "macos",
            &["MLIRIR.lib"]
        ),
        LlvmLinkMode::Shared
    );
    assert_eq!(
        classify_llvm_link_mode(
            LlvmLinkOverride::Auto,
            "debug",
            "macos",
            &["libMLIR.dylib", "libLLVM.dylib", "libMLIRCAPIIR.a"],
        ),
        LlvmLinkMode::CapiStaticPlusShared
    );
    assert_eq!(
        classify_llvm_link_mode(LlvmLinkOverride::Auto, "debug", "linux", &["libMLIR.a"]),
        LlvmLinkMode::Static
    );
    assert_eq!(
        classify_llvm_link_mode(LlvmLinkOverride::Auto, "debug", "macos", &["libMLIR.a"]),
        LlvmLinkMode::Static
    );
    assert_eq!(
        classify_llvm_link_mode(LlvmLinkOverride::Auto, "debug", "macos", &["libMLIR.dylib"]),
        LlvmLinkMode::Shared
    );
    assert_eq!(
        classify_llvm_link_mode(
            LlvmLinkOverride::Auto,
            "debug",
            "macos",
            &["libMLIR.dylib", "libLLVM.dylib"],
        ),
        LlvmLinkMode::Shared
    );
    assert_eq!(
        classify_llvm_link_mode(
            LlvmLinkOverride::ForceStatic,
            "debug",
            "macos",
            &["libMLIR.dylib", "libLLVM.dylib", "libMLIRCAPIIR.a"],
        ),
        LlvmLinkMode::Static
    );
    assert_eq!(
        classify_llvm_link_mode(
            LlvmLinkOverride::Auto,
            "release",
            "windows",
            &["MLIRIR.lib"]
        ),
        LlvmLinkMode::Static
    );
    assert_eq!(
        classify_llvm_link_mode(
            LlvmLinkOverride::Auto,
            "release",
            "windows",
            &["LLVM-C.dll"]
        ),
        LlvmLinkMode::Shared
    );
    core::hint::black_box(Ok(()))
}

/// Covers quote-aware Windows `--system-libs` parsing and `/MD` vs `/MT` CRT validation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn toolchain_config_quoted_paths_and_crt_coverage() -> Result<()> {
    assert_eq!(split_cross_platform_path("psapi.lib"), (None, "psapi.lib"));
    assert_eq!(split_cross_platform_path("/libfoo.a"), (None, "libfoo.a"));
    assert_eq!(
        split_cross_platform_path(r"C:\DIA SDK\lib\amd64\diaguids.lib"),
        (Some(r"C:\DIA SDK\lib\amd64"), "diaguids.lib")
    );

    let win_sys = r#"-Wl,-unused -L -L/opt/z /LIBPATH:C:\vcpkg\lib -LIBPATH:C:\vcpkg\lib -LIBPATH:D:\sdk\lib "C:\Program Files (x86)\DIA SDK\lib\amd64\diaguids.lib" "C:\Program Files (x86)\DIA SDK\lib\amd64\ole32.lib" psapi.lib -ladvapi32"#;
    let parsed = parse_system_lib_directives(win_sys);
    assert_eq!(
        parsed.link_libs,
        vec!["diaguids", "ole32", "psapi", "advapi32"]
    );
    assert_eq!(parsed.search_dirs.len(), 4);
    assert_eq!(tokenize_llvm_config_words("   ").len(), 0);

    assert_eq!(
        verify_msvc_crt_compatibility("gnu", false, "-std=c++17", "/usr/lib")?,
        MsvcCrtLinkage::DynamicMd
    );
    assert_eq!(
        verify_msvc_crt_compatibility("gnu", true, "-std=c++17", "/usr/lib")?,
        MsvcCrtLinkage::StaticMt
    );
    assert_eq!(
        verify_msvc_crt_compatibility("msvc", false, "/EHsc /MD /O2", r"C:\llvm\lib")?,
        MsvcCrtLinkage::DynamicMd
    );
    assert_eq!(
        verify_msvc_crt_compatibility("msvc", true, "/EHsc -MTd /Od", r"C:\llvm\lib")?,
        MsvcCrtLinkage::StaticMt
    );
    assert!(matches!(
        verify_msvc_crt_compatibility("msvc", false, "/EHsc /MT", r"C:\llvm\lib"),
        Err(CoblangError::CrtLinkageMismatch { .. })
    ));
    assert!(matches!(
        verify_msvc_crt_compatibility("msvc", true, "/EHsc -MDd", r"C:\llvm\lib"),
        Err(CoblangError::CrtLinkageMismatch { .. })
    ));
    assert!(REQUIRED_LLVM_COMPONENTS.contains(&"all-targets"));
    assert!(REQUIRED_LLVM_COMPONENTS.contains(&"passes"));
    assert!(REQUIRED_LLVM_COMPONENTS.contains(&"lto"));
    assert!(should_link_mlir_static_stem("MLIRIR"));
    assert!(should_link_mlir_static_stem("MLIRArithToLLVM"));
    assert!(!should_link_mlir_static_stem("MLIRCAPIRegisterEverything"));
    assert!(!should_link_mlir_static_stem("MLIRCAPIConversion"));
    assert!(!should_link_mlir_static_stem("MLIRRegisterAllDialects"));
    assert!(!should_link_mlir_static_stem("MLIRRegisterAllExtensions"));
    assert!(!should_link_mlir_static_stem("MLIRRegisterAllPasses"));
    assert!(!should_link_mlir_static_stem("MLIRMlirOptMain"));
    assert!(!should_link_mlir_static_stem("MLIRMain"));
    Ok(())
}

/// Exercises PE/COFF `DLLStorageClass`, `dso_local`, `Comdat`, host CPU queries, and `BitWriter` C-API bindings.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn llvm_coff_comdat_cpu_and_bitwriter_c_api_coverage() -> Result<()> {
    use std::ffi::CStr;

    use coblang_mlir_ffi::llvm_c::bit_writer::LLVMWriteBitcodeToMemoryBuffer;
    use coblang_mlir_ffi::llvm_c::comdat::{
        LLVMComdatSelectionKind, LLVMGetComdat, LLVMGetComdatSelectionKind, LLVMGetOrInsertComdat,
        LLVMSetComdat, LLVMSetComdatSelectionKind,
    };
    use coblang_mlir_ffi::llvm_c::core::{
        LLVMAddGlobal, LLVMContextCreate, LLVMContextDispose, LLVMDisposeMemoryBuffer,
        LLVMDisposeMessage, LLVMDisposeModule, LLVMGetBufferSize, LLVMGetBufferStart,
        LLVMGetDLLStorageClass, LLVMGetUnnamedAddress, LLVMInt32TypeInContext,
        LLVMIsGlobalConstant, LLVMModuleCreateWithNameInContext, LLVMSetDLLStorageClass,
        LLVMSetGlobalConstant, LLVMSetUnnamedAddress, coblang_llvm_is_dso_local,
        coblang_llvm_set_dso_local,
    };
    use coblang_mlir_ffi::llvm_c::target_machine::{LLVMGetHostCPUFeatures, LLVMGetHostCPUName};
    use coblang_mlir_ffi::llvm_c::{LLVMDLLStorageClass, LLVMUnnamedAddr};

    #[expect(
        unsafe_code,
        reason = "Audited FFI test exercising `<llvm-c/Comdat.h>`, `<llvm-c/BitWriter.h>`, and COFF storage classes."
    )]
    // SAFETY: Isolated LLVMContext/LLVMModule handles and LLVM-allocated strings/buffers are disposed before return.
    unsafe {
        let cpu_raw = LLVMGetHostCPUName();
        assert_ne!(CStr::from_ptr(cpu_raw).to_bytes(), b"");
        LLVMDisposeMessage(cpu_raw);

        let feat_raw = LLVMGetHostCPUFeatures();
        let _ignored = CStr::from_ptr(feat_raw).to_bytes();
        LLVMDisposeMessage(feat_raw);

        let ctx = LLVMContextCreate();
        let module = LLVMModuleCreateWithNameInContext(c"coff_test".as_ptr(), ctx);
        let i32_ty = LLVMInt32TypeInContext(ctx);
        let g = LLVMAddGlobal(module, i32_ty, c"__cobol_const_0".as_ptr());

        LLVMSetDLLStorageClass(g, LLVMDLLStorageClass::LLVMDLLExportStorageClass);
        assert_eq!(
            LLVMGetDLLStorageClass(g),
            LLVMDLLStorageClass::LLVMDLLExportStorageClass
        );
        coblang_llvm_set_dso_local(g, 1);
        assert_ne!(coblang_llvm_is_dso_local(g), 0);
        coblang_llvm_set_dso_local(g, 0);
        assert_eq!(coblang_llvm_is_dso_local(g), 0);
        LLVMSetGlobalConstant(g, 1);
        assert_ne!(LLVMIsGlobalConstant(g), 0);
        LLVMSetUnnamedAddress(g, LLVMUnnamedAddr::LLVMGlobalUnnamedAddr);
        assert_eq!(
            LLVMGetUnnamedAddress(g),
            LLVMUnnamedAddr::LLVMGlobalUnnamedAddr
        );

        let comdat = LLVMGetOrInsertComdat(module, c"__cobol_const_0".as_ptr());
        LLVMSetComdatSelectionKind(comdat, LLVMComdatSelectionKind::LLVMComdatSelectionKindAny);
        assert_eq!(
            LLVMGetComdatSelectionKind(comdat),
            LLVMComdatSelectionKind::LLVMComdatSelectionKindAny
        );
        LLVMSetComdat(g, comdat);
        assert_eq!(LLVMGetComdat(g), comdat);

        let bc_buf = LLVMWriteBitcodeToMemoryBuffer(module);
        assert!(!bc_buf.is_null());
        assert!(LLVMGetBufferSize(bc_buf) >= 4);
        assert!(!LLVMGetBufferStart(bc_buf).is_null());
        LLVMDisposeMemoryBuffer(bc_buf);

        LLVMDisposeModule(module);
        LLVMContextDispose(ctx);
    }
    core::hint::black_box(Ok(()))
}

/// Covers `LLVMIsACallInst`, `LLVMIsAReturnInst`, `LLVMGetNumOperands`, `LLVMGetOperand`,
/// `LLVMGetNumArgOperands`, `LLVMSetTailCall`, and `LLVMIsTailCall` on a translated tail-call module.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_tail_call_inspection_and_mutation_c_api_coverage() -> Result<()> {
    use coblang_mlir_ffi::llvm_c::core::{
        LLVMContextCreate, LLVMContextDispose, LLVMDisposeModule, LLVMGetFirstBasicBlock,
        LLVMGetFirstFunction, LLVMGetFirstInstruction, LLVMGetNextFunction, LLVMGetNextInstruction,
        LLVMGetNumArgOperands, LLVMGetNumOperands, LLVMGetOperand, LLVMIsACallInst,
        LLVMIsAReturnInst, LLVMIsTailCall, LLVMSetTailCall,
    };
    use coblang_mlir_ffi::llvm_c::prelude::LLVMModuleRef;
    use coblang_mlir_ffi::mlir_c::{LLVMOpaqueContext, mlirTranslateModuleToLLVMIR};

    let m_ctx = make_loaded_context();
    let Some(mut parsed) = Module::parse(
        &m_ctx,
        "module {
           llvm.func @callee() -> i32 {
             %0 = llvm.mlir.constant(7 : i32) : i32
             llvm.return %0 : i32
           }
           llvm.func @caller() -> i32 {
             %1 = llvm.call @callee() : () -> i32
             llvm.return %1 : i32
           }
         }",
    ) else {
        return Err(CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::ModuleParse,
            message: String::from("tail call test module"),
        });
    };
    let _ignored = core::hint::black_box(&(&mut parsed));

    #[expect(
        unsafe_code,
        reason = "Audited FFI test exercising `LLVMIsACallInst`, `LLVMIsAReturnInst`, and `LLVMSetTailCall`."
    )]
    // SAFETY: Isolated `LLVMContext` and translated `LLVMModule` disposed before returning.
    unsafe {
        let ll_ctx = LLVMContextCreate();
        let ll_mod: LLVMModuleRef = mlirTranslateModuleToLLVMIR(
            parsed.as_operation().to_raw(),
            ll_ctx.cast::<LLVMOpaqueContext>(),
        )
        .cast();
        assert!(!ll_mod.is_null());
        let mut saw_tail_marked = false;
        let mut f = LLVMGetFirstFunction(ll_mod);
        while !f.is_null() {
            let bb = LLVMGetFirstBasicBlock(f);
            if !bb.is_null() {
                let mut inst = LLVMGetFirstInstruction(bb);
                while !inst.is_null() {
                    let next = LLVMGetNextInstruction(inst);
                    if !LLVMIsACallInst(inst).is_null()
                        && LLVMGetNumArgOperands(inst) == 0
                        && !next.is_null()
                        && !LLVMIsAReturnInst(next).is_null()
                        && LLVMGetNumOperands(next) == 1
                        && LLVMGetOperand(next, 0) == inst
                    {
                        assert_eq!(LLVMIsTailCall(inst), 0);
                        LLVMSetTailCall(inst, 1);
                        assert_ne!(LLVMIsTailCall(inst), 0);
                        saw_tail_marked = true;
                    }
                    inst = next;
                }
            }
            f = LLVMGetNextFunction(f);
        }
        assert!(saw_tail_marked);
        LLVMDisposeModule(ll_mod);
        LLVMContextDispose(ll_ctx);
    }
    Ok(())
}

/// Covers vector `arith::cmpi` result-type inference and `cf::switch` multi-case/error builders.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mlir_vector_cmpi_and_cf_switch_builder_coverage() -> Result<()> {
    let m_ctx = make_loaded_context();
    let v_loc = Location::unknown(&m_ctx);
    let v_blk = Block::new(&[]);
    if let (Some(v4i8), Some(c_attr)) = (
        Type::parse(&m_ctx, "vector<4xi8>"),
        Attribute::parse(&m_ctx, "dense<1> : vector<4xi8>"),
    ) {
        let vc: Value<'_, '_> = v_blk
            .append_operation(arith::constant(&m_ctx, c_attr, v_loc))
            .result(0)?
            .into();
        let vcmp = v_blk.append_operation(arith::cmpi(&m_ctx, CmpiPredicate::Eq, vc, vc, v_loc));
        assert_eq!(vcmp.result(0)?.r#type().to_string(), "vector<4xi1>");
        _ = v4i8;
    }

    let i32_t: Type<'_> = IntegerType::new(&m_ctx, 32).into();
    let sw_entry = Block::new(&[(i32_t, v_loc)]);
    let sw_def = Block::new(&[]);
    let sw_c0 = Block::new(&[]);
    let sw_c1 = Block::new(&[(i32_t, v_loc)]);
    let sw_flag: Value<'_, '_> = sw_entry.argument(0)?.into();
    assert!(
        cf::switch(&m_ctx, &[1], sw_flag, i32_t, (&sw_def, &[]), &[], v_loc).is_err(),
        "mismatched case_values vs destinations must fail"
    );
    let empty_sw = cf::switch(&m_ctx, &[], sw_flag, i32_t, (&sw_def, &[]), &[], v_loc)?;
    assert_eq!(empty_sw.name().as_string_ref().as_str(), Ok("cf.switch"));
    let two_case_sw = cf::switch(
        &m_ctx,
        &[0, 1],
        sw_flag,
        i32_t,
        (&sw_def, &[]),
        &[(&sw_c0, &[]), (&sw_c1, &[sw_flag])],
        v_loc,
    )?;
    assert_eq!(two_case_sw.name().as_string_ref().as_str(), Ok("cf.switch"));
    Ok(())
}

/// Covers `CoverageInstrumentation`, `parse_rustc_llvm_major`, and `candidate_coverage_clang_pairs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn ffi_shim_coverage_detection_and_clang_candidates_coverage() -> Result<()> {
    assert_eq!(
        CoverageInstrumentation::from_env_values(None, None),
        CoverageInstrumentation::Disabled
    );
    assert_eq!(
        CoverageInstrumentation::from_env_values(Some("   "), None),
        CoverageInstrumentation::Disabled
    );
    assert_eq!(
        CoverageInstrumentation::from_env_values(Some("1"), None),
        CoverageInstrumentation::Enabled
    );
    assert_eq!(
        CoverageInstrumentation::from_env_values(None, Some("")),
        CoverageInstrumentation::Enabled
    );

    assert_eq!(parse_rustc_llvm_major("rustc 1.102.0\nhost: x86_64"), None);
    assert_eq!(parse_rustc_llvm_major("LLVM version: bad.1.2"), None);
    assert_eq!(
        parse_rustc_llvm_major("rustc 1.102.0\nLLVM version: 23.1.7\n"),
        Some(23)
    );

    assert!(!clang_output_matches_major(
        "Apple clang version 23.0.0",
        23
    ));
    assert!(!clang_output_matches_major(
        "Homebrew clang version 20.1.8",
        23
    ));
    assert!(clang_output_matches_major(
        "Homebrew clang version 23.1.7",
        23
    ));

    let empty_pairs = candidate_coverage_clang_pairs("gnu", 23, Some(Path::new("")), Path::new(""));
    assert_ne!(empty_pairs.len(), 0);
    let bare_pairs = candidate_coverage_clang_pairs("gnu", 23, None, Path::new("llvm-config"));
    assert_ne!(bare_pairs.len(), 0);
    let unix_pairs = candidate_coverage_clang_pairs(
        "gnu",
        23,
        Some(Path::new("/custom/llvm/bin")),
        Path::new("/opt/llvm/bin/llvm-config"),
    );
    assert_eq!(
        unix_pairs.first().map(|p| p.c_compiler.as_path()),
        Some(Path::new("/custom/llvm/bin/clang"))
    );
    let msvc_pairs =
        candidate_coverage_clang_pairs("msvc", 23, None, Path::new("C:/llvm/bin/llvm-config.exe"));
    assert!(msvc_pairs.iter().all(|p| p.c_compiler == p.cpp_compiler));
    core::hint::black_box(Ok(()))
}

/// Covers `ShimCompileSpec` and `plan_ffi_shim_compiles` across Unix and MSVC coverage modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn ffi_shim_compile_spec_flag_planning_coverage() -> Result<()> {
    let pair = CoverageClangPair {
        c_compiler: PathBuf::from("/llvm23/bin/clang"),
        cpp_compiler: PathBuf::from("/llvm23/bin/clang++"),
    };
    let default_cc = Path::new("/usr/bin/cc");
    let [unix_c, unix_cpp] = plan_ffi_shim_compiles(
        "/inc",
        "gnu",
        MsvcCrtLinkage::DynamicMd,
        CoverageInstrumentation::Disabled,
        Some(&pair),
    );
    assert!(!unix_c.is_cpp());
    assert!(unix_cpp.is_cpp());
    assert!(!unix_c.use_static_crt());
    assert_eq!(unix_c.effective_compiler(default_cc), default_cc);
    assert!(unix_c.required_flags.contains(&String::from("-O2")));

    let [unix_cov_c, _unix_cov_cpp] = plan_ffi_shim_compiles(
        "/inc",
        "gnu",
        MsvcCrtLinkage::StaticMt,
        CoverageInstrumentation::Enabled,
        Some(&pair),
    );
    assert_eq!(unix_cov_c.language, FfiShimLanguage::C17);
    assert!(unix_cov_c.use_static_crt());
    assert_eq!(
        unix_cov_c.effective_compiler(default_cc),
        Path::new("/llvm23/bin/clang")
    );
    assert!(
        unix_cov_c
            .required_flags
            .contains(&String::from("-fcoverage-mapping"))
    );

    let [msvc_plain_c, msvc_plain_cpp] = plan_ffi_shim_compiles(
        "C:/inc",
        "msvc",
        MsvcCrtLinkage::DynamicMd,
        CoverageInstrumentation::Enabled,
        None,
    );
    assert!(msvc_plain_c.optional_flags.contains(&String::from("/O2")));
    assert!(
        msvc_plain_cpp
            .required_flags
            .contains(&String::from("/wd4702"))
    );

    let sample_env = vec![
        (
            std::ffi::OsString::from("PATH"),
            std::ffi::OsString::from("/usr/bin"),
        ),
        (
            std::ffi::OsString::from("CFLAGS_aarch64_apple_darwin"),
            std::ffi::OsString::from(
                "-O2 -fprofile-instr-generate -fcoverage-mapping -fprofile-update=atomic",
            ),
        ),
        (
            std::ffi::OsString::from("CXXFLAGS"),
            std::ffi::OsString::from(
                "-clang:-fprofile-instr-generate -clang:-fcoverage-mapping -DTEST=1",
            ),
        ),
    ];
    let kept_env = unix_cov_c.sanitized_env_vars(sample_env.clone());
    assert_eq!(kept_env, sample_env);
    let scrubbed_env = msvc_plain_c.sanitized_env_vars(sample_env);
    assert_eq!(
        scrubbed_env,
        vec![
            (
                std::ffi::OsString::from("PATH"),
                std::ffi::OsString::from("/usr/bin"),
            ),
            (
                std::ffi::OsString::from("CFLAGS_aarch64_apple_darwin"),
                std::ffi::OsString::from("-O2"),
            ),
            (
                std::ffi::OsString::from("CXXFLAGS"),
                std::ffi::OsString::from("-DTEST=1"),
            ),
        ]
    );

    let [msvc_cov_c, _msvc_cov_cpp] = plan_ffi_shim_compiles(
        "C:/inc",
        "msvc",
        MsvcCrtLinkage::StaticMt,
        CoverageInstrumentation::Enabled,
        Some(&pair),
    );
    assert!(
        msvc_cov_c
            .required_flags
            .contains(&String::from("-clang:-fcoverage-mapping"))
    );
    core::hint::black_box(Ok(()))
}

/// Covers `RealBuildScriptHost`, `run_process_trimmed`, and `list_directory_filenames` success and error branches.
///
/// # Errors
///
/// Returns [`CoblangError`] if temporary directory creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn real_build_script_host_process_and_fs_coverage() -> Result<()> {
    let mut host = RealBuildScriptHost;
    let _path_opt: Option<String> = host.env_var("PATH");
    assert_eq!(host.env_var("__COBLANG_DEFINITELY_UNSET_BUILD_VAR__"), None);
    assert!(
        host.run_command(Path::new("/nonexistent_dir_coblang/missing_bin"), &[])
            .is_err()
    );
    assert!(
        host.run_command(Path::new("rustc"), &["--definitely-invalid-flag-coblang"])
            .is_err()
    );
    let rustc_ver = run_process_trimmed(Path::new("rustc"), &["--version"])?;
    assert!(rustc_ver.contains("rustc"));
    assert!(host.run_command(Path::new("rustc"), &["--version"]).is_ok());

    let tmp_dir =
        std::env::temp_dir().join(format!("coblang_mlir_ffi_host_{}", std::process::id()));
    drop(fs::remove_dir_all(&tmp_dir));
    assert!(list_directory_filenames(&tmp_dir).is_err());
    assert!(host.read_dir_names(&tmp_dir).is_err());
    fs::create_dir_all(&tmp_dir)?;
    let sample_file = tmp_dir.join("libMLIRIR.a");
    fs::write(&sample_file, b"stub")?;
    assert!(host.is_dir(&tmp_dir));
    assert!(!host.is_dir(&sample_file));
    assert!(host.is_file(&sample_file));
    assert!(!host.is_file(&tmp_dir.join("missing.a")));
    let names = host.read_dir_names(&tmp_dir)?;
    assert_eq!(names, vec![String::from("libMLIRIR.a")]);
    host.emit_cargo_line("cargo:rerun-if-changed=build.rs");
    host.write_error("synthetic build-script diagnostic probe");
    fs::remove_dir_all(&tmp_dir)?;

    let mut compiled_specs: Vec<ShimCompileSpec> = Vec::new();
    let real_rc = execute_mlir_ffi_build_script(&mut |spec| compiled_specs.push(spec.clone()));
    assert_eq!(real_rc, ExitCode::SUCCESS);
    assert_eq!(compiled_specs.len(), 2);
    Ok(())
}

/// Covers `capture_toolchain_env_inputs` and `locate_toolchain_with_host` success and error branches.
///
/// # Errors
///
/// Returns [`CoblangError`] if an expected success case fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mock_host_toolchain_discovery_coverage() -> Result<()> {
    let mut host = MockBuildHost::default();
    assert!(!capture_toolchain_env_inputs(&host).feature_20);
    host.envs
        .insert(String::from("CARGO_FEATURE_LLVM_20"), String::from("1"));
    host.envs
        .insert(String::from("CARGO_FEATURE_LLVM_23"), String::from("1"));
    let cap_a = capture_toolchain_env_inputs(&host);
    assert!(cap_a.feature_20 && cap_a.feature_23);
    host.envs.clear();
    host.envs
        .insert(String::from("CARGO_FEATURE_MLIR_20"), String::from("1"));
    host.envs
        .insert(String::from("CARGO_FEATURE_MLIR_23"), String::from("1"));
    let cap_b = capture_toolchain_env_inputs(&host);
    assert!(cap_b.feature_20 && cap_b.feature_23);

    let c_missing = PathBuf::from("/no/llvm-config");
    let c_badver = PathBuf::from("/badver/llvm-config");
    let c_incerr = PathBuf::from("/incerr/llvm-config");
    let c_nohdr = PathBuf::from("/nohdr/llvm-config");
    let c_good = PathBuf::from("/good/bin/llvm-config");
    assert!(locate_toolchain_with_host(&host, std::slice::from_ref(&c_missing), None).is_err());

    host.cmds.insert(
        (c_badver.display().to_string(), String::from("--version")),
        Some(String::from("19.1.0")),
    );
    host.cmds.insert(
        (c_nohdr.display().to_string(), String::from("--version")),
        Some(String::from("20.1.8")),
    );
    host.cmds.insert(
        (c_nohdr.display().to_string(), String::from("--includedir")),
        Some(String::from("/nohdr/include")),
    );
    assert!(
        locate_toolchain_with_host(
            &host,
            &[c_missing, c_badver, c_nohdr],
            Some(LlvmToolchainVersion::V20)
        )
        .is_err()
    );

    host.cmds.insert(
        (c_incerr.display().to_string(), String::from("--version")),
        Some(String::from("20.1.8")),
    );
    host.cmds.insert(
        (c_incerr.display().to_string(), String::from("--includedir")),
        None,
    );
    assert!(locate_toolchain_with_host(&host, &[c_incerr], None).is_err());

    host.cmds.insert(
        (c_good.display().to_string(), String::from("--version")),
        Some(String::from("20.1.8")),
    );
    host.cmds.insert(
        (c_good.display().to_string(), String::from("--includedir")),
        Some(String::from("/good/include")),
    );
    host.files
        .insert(PathBuf::from("/good/include/mlir-c/IR.h"));
    let (found_cfg, found_ver, found_inc) =
        locate_toolchain_with_host(&host, std::slice::from_ref(&c_good), None)?;
    assert_eq!(
        (found_cfg, found_ver, found_inc.as_str()),
        (c_good, LlvmToolchainVersion::V20, "/good/include")
    );
    Ok(())
}

/// Covers `resolve_coverage_clang_pair` across disabled, mismatched, missing, and matching Clang cases.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn mock_host_coverage_clang_resolution_coverage() -> Result<()> {
    let mut host = MockBuildHost::default();
    let c_good = PathBuf::from("/good/bin/llvm-config");
    assert_eq!(
        resolve_coverage_clang_pair(&host, "gnu", &c_good, CoverageInstrumentation::Disabled),
        None
    );
    assert_eq!(
        resolve_coverage_clang_pair(&host, "gnu", &c_good, CoverageInstrumentation::Enabled),
        None
    );
    host.envs
        .insert(String::from("RUSTC"), String::from("/bin/rustc"));
    host.cmds.insert(
        (String::from("/bin/rustc"), String::from("-vV")),
        Some(String::from("rustc without llvm line")),
    );
    assert_eq!(
        resolve_coverage_clang_pair(&host, "gnu", &c_good, CoverageInstrumentation::Enabled),
        None
    );
    host.cmds.insert(
        (String::from("/bin/rustc"), String::from("-vV")),
        Some(String::from("rustc 1.102\nLLVM version: 23.1.7")),
    );
    host.envs.insert(
        String::from("COBLANG_COVERAGE_CLANG_DIR"),
        String::from("/cov_bad"),
    );
    host.cmds.insert(
        (
            Path::new("/cov_bad").join("clang").display().to_string(),
            String::from("--version"),
        ),
        Some(String::from("clang version 20.1.8")),
    );
    host.cmds.insert(
        (
            Path::new("/good/bin").join("clang").display().to_string(),
            String::from("--version"),
        ),
        Some(String::from("clang version 23.1.7")),
    );
    host.cmds.insert(
        (
            Path::new("/good/bin").join("clang++").display().to_string(),
            String::from("--version"),
        ),
        Some(String::from("clang version 20.1.8")),
    );
    host.cmds.insert(
        (
            Path::new("/opt/homebrew/opt/llvm/bin")
                .join("clang")
                .display()
                .to_string(),
            String::from("--version"),
        ),
        Some(String::from("clang version 23.1.7")),
    );
    host.cmds.insert(
        (
            Path::new("/opt/homebrew/opt/llvm/bin")
                .join("clang++")
                .display()
                .to_string(),
            String::from("--version"),
        ),
        None,
    );
    assert_eq!(
        resolve_coverage_clang_pair(&host, "gnu", &c_good, CoverageInstrumentation::Enabled),
        None
    );
    host.cmds.insert(
        (String::from("clang-23"), String::from("--version")),
        Some(String::from("clang version 23.1.7")),
    );
    host.cmds.insert(
        (String::from("clang++-23"), String::from("--version")),
        Some(String::from("clang version 23.1.7")),
    );
    assert!(
        resolve_coverage_clang_pair(&host, "gnu", &c_good, CoverageInstrumentation::Enabled)
            .is_some()
    );
    core::hint::black_box(Ok(()))
}

/// Covers `plan_mlir_and_llvm_link_directives` across `Static`, `CapiStaticPlusShared`, and `Shared` modes.
///
/// # Errors
///
/// Returns [`CoblangError`] if an expected success link-directive case fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mock_host_link_directives_coverage() -> Result<()> {
    let mut host = MockBuildHost::default();
    let cfg = PathBuf::from("/llvm/bin/llvm-config");
    let lib_dir = PathBuf::from("/llvm/lib");
    host.dirs.insert(PathBuf::from("/opt/homebrew/lib"));
    let names = vec![
        String::from("MLIRArith.lib"),
        String::from("libMLIRCAPIIR.a"),
        String::from("libMLIRCAPIRegisterEverything.a"),
        String::from("libMLIRCAPI.dylib"),
        String::from("libMLIRIR.a"),
        String::from("libMLIRMain.a"),
        String::from("libMLIR.dylib"),
        String::from("libOther.a"),
    ];

    assert!(
        plan_mlir_and_llvm_link_directives(
            &host,
            &cfg,
            &lib_dir,
            &names,
            LlvmLinkMode::Static,
            "linux",
            "gnu"
        )
        .is_err()
    );
    host.cmds.insert(
        (cfg.display().to_string(), String::from("--libnames")),
        Some(String::from("libLLVMSupport.a libLLVM.dylib notes.txt")),
    );
    assert!(
        plan_mlir_and_llvm_link_directives(
            &host,
            &cfg,
            &lib_dir,
            &names,
            LlvmLinkMode::Static,
            "linux",
            "gnu"
        )
        .is_err()
    );
    host.cmds.insert(
        (cfg.display().to_string(), String::from("--system-libs")),
        Some(String::from("/LIBPATH:/sys/lib -lz")),
    );
    let static_lines = plan_mlir_and_llvm_link_directives(
        &host,
        &cfg,
        &lib_dir,
        &names,
        LlvmLinkMode::Static,
        "linux",
        "gnu",
    )?;
    assert!(static_lines.contains(&String::from("cargo:rustc-link-lib=static=MLIRIR")));
    assert!(static_lines.contains(&String::from("cargo:rustc-link-lib=stdc++")));

    let capi_lines = plan_mlir_and_llvm_link_directives(
        &host,
        &cfg,
        &lib_dir,
        &names,
        LlvmLinkMode::CapiStaticPlusShared,
        "macos",
        "",
    )?;
    assert!(capi_lines.contains(&String::from("cargo:rustc-link-lib=static=MLIRCAPIIR")));
    assert!(capi_lines.contains(&String::from("cargo:rustc-link-lib=c++")));

    let shared_msvc = plan_mlir_and_llvm_link_directives(
        &host,
        &cfg,
        &lib_dir,
        &names,
        LlvmLinkMode::Shared,
        "windows",
        "msvc",
    )?;
    assert!(shared_msvc.contains(&String::from("cargo:rustc-link-lib=MLIR-C")));

    assert_eq!(
        coblang_mlir_ffi::toolchain_config::fallback_unix_lib_dirs_for_arch("x86_64"),
        &["/usr/local/lib"]
    );
    assert_eq!(
        coblang_mlir_ffi::toolchain_config::fallback_unix_lib_dirs_for_arch("aarch64"),
        &["/opt/homebrew/lib"]
    );
    assert_eq!(
        coblang_mlir_ffi::toolchain_config::fallback_unix_lib_dirs_for_arch(""),
        &["/opt/homebrew/lib", "/usr/local/lib"]
    );
    Ok(())
}

/// Covers `try_run_mlir_ffi_build_with_host` and `execute_mlir_ffi_build_script_with_host` end to end.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn mock_host_full_build_workflow_coverage() -> Result<()> {
    let cfg = Path::new("/llvm").join("bin").join("llvm-config");
    let lib_dir = PathBuf::from("/llvm/lib");
    let names = vec![String::from("libMLIRIR.a")];

    let mut bad_ver_host = MockBuildHost::default();
    bad_ver_host
        .envs
        .insert(String::from("COBLANG_LLVM_VERSION"), String::from("99"));
    assert_eq!(
        execute_mlir_ffi_build_script_with_host(&mut bad_ver_host, &mut |_| {}),
        ExitCode::from(1)
    );
    assert_eq!(bad_ver_host.errors.len(), 1);

    let mut step_host = MockBuildHost::default();
    step_host
        .envs
        .insert(String::from("MLIR_SYS_200_PREFIX"), String::from("/llvm"));
    assert!(try_run_mlir_ffi_build_with_host(&mut step_host, &mut |_| {}).is_err());

    step_host.cmds.insert(
        (cfg.display().to_string(), String::from("--version")),
        Some(String::from("20.1.8")),
    );
    step_host.cmds.insert(
        (cfg.display().to_string(), String::from("--includedir")),
        Some(String::from("/llvm/include")),
    );
    step_host
        .files
        .insert(Path::new("/llvm/include").join("mlir-c").join("IR.h"));
    assert!(try_run_mlir_ffi_build_with_host(&mut step_host, &mut |_| {}).is_err());

    step_host.cmds.insert(
        (cfg.display().to_string(), String::from("--libdir")),
        Some(String::from("/llvm/lib")),
    );
    assert!(try_run_mlir_ffi_build_with_host(&mut step_host, &mut |_| {}).is_err());

    step_host.cmds.insert(
        (cfg.display().to_string(), String::from("--cxxflags")),
        Some(String::from("/MD")),
    );
    step_host
        .envs
        .insert(String::from("CARGO_CFG_TARGET_ENV"), String::from("msvc"));
    step_host.envs.insert(
        String::from("CARGO_CFG_TARGET_FEATURE"),
        String::from("crt-static"),
    );
    assert!(try_run_mlir_ffi_build_with_host(&mut step_host, &mut |_| {}).is_err());

    step_host.envs.remove("CARGO_CFG_TARGET_FEATURE");
    assert!(try_run_mlir_ffi_build_with_host(&mut step_host, &mut |_| {}).is_err());

    step_host.cmds.insert(
        (cfg.display().to_string(), String::from("--libnames")),
        Some(String::from("libLLVMSupport.a libLLVM.dylib")),
    );
    step_host.cmds.insert(
        (cfg.display().to_string(), String::from("--system-libs")),
        Some(String::from("-lz")),
    );
    for (override_key, with_dir_list) in [
        (Some("LLVM_LINK_SHARED"), false),
        (Some("LLVM_LINK_STATIC"), true),
        (None, true),
    ] {
        step_host.envs.remove("LLVM_LINK_SHARED");
        step_host.envs.remove("LLVM_LINK_STATIC");
        if let Some(k) = override_key {
            step_host.envs.insert(String::from(k), String::from("1"));
        }
        if with_dir_list {
            step_host.dirs_list.insert(lib_dir.clone(), names.clone());
        }
        assert_eq!(
            execute_mlir_ffi_build_script_with_host(&mut step_host, &mut |_| {}),
            ExitCode::SUCCESS
        );
    }
    core::hint::black_box(Ok(()))
}
