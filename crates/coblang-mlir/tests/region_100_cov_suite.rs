//! Region, branch, line, and function 100% coverage closure suite for `coblang-mlir`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use coblang_common::{
    ByteLength, ByteOffset, CoblangError, DataItemId, DigitCount, ExpansionId, FeatureTag,
    FileConnectorId, FileId, LevelNumber, LlvmToolchainVersion, OptimizationLevel,
    PointerByteWidth, ProgramUnitId, Result, ScaleFactor, ScopeId, SourceSpan, SymbolId,
    TargetEndianness,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    BinaryEndianness, Comp6Mode, DynamicOdoPresence, ExceptionCheckMask, FloatDecimalWidth,
    HirAdvancing, HirArithmeticMode, HirAssignSpec, HirAsyncWaitStmt, HirBinOp, HirBitBinOp,
    HirBitExpr, HirCheckExceptionStmt, HirClass, HirCommCd, HirCommDirection, HirCommEndpointMode,
    HirCommInitialMode, HirCommReceiveUnit, HirCommSendIndicator, HirCommStmt, HirCommToggleAction,
    HirCondition, HirConnectorKind, HirConnectorSharing, HirConstValue, HirDataItem,
    HirDecimalSign, HirDisplayDevice, HirDynTableResizeMode, HirDynTableResizeStmt,
    HirDynamicTableSpec, HirExpr, HirFileAccessMode, HirFileConnector, HirFileDeclSet,
    HirFileFormatOverride, HirFileLockMode, HirFileOptionality, HirFileOrganization,
    HirFileStartStmt, HirInitialState, HirInlineClausePresence, HirKeyCollationOverride,
    HirLoopKind, HirLoopTest, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirM20Expr, HirM20Stmt,
    HirMcsConvAction, HirMcsReceiveStmt, HirMcsSendStmt, HirMcsWaitMode, HirModule, HirOccursDim,
    HirOdoSlideMode, HirParamLengthMode, HirParamOptionality, HirParamSource, HirPassingMode,
    HirPerformStyle, HirPlace, HirPrintAdvancingMode, HirProgram, HirProgramFormatting,
    HirRaisingSpec, HirRecordFormat, HirRecursivity, HirRefMod, HirRelOp, HirRounding,
    HirScreenSpecialRegs, HirStartMode, HirStmt, HirStorageSection, HirType, HirUsingParam,
    JustifiedSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_mlir::lower_to_llvm::{build_global_ctors_attrs, decode_mangled_cobol_prog_suffix};
use coblang_mlir::ops::{
    CobolGobackOp, CobolProgramOp, CobolRtDispatchOp, CobolStorageOp, EntryConventionMode,
    GobackMode, InitialStateMode, RecursivityMode, RtDispatchTarget, StorageKind,
};
use coblang_mlir::passes::run_fuse_decimal_pass;
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_cobol_to_llvm_mlir_for_target,
    lower_hir_to_cobol_mlir, verify_cobol_module,
};
use melior::dialect::arith;
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Module, Region, RegionLike};

/// Returns `Err(CoblangError::UnimplementedFeature)` when `cond` is `false`.
///
/// # Arguments
///
/// * `cond` - Invariant condition expected to hold.
/// * `msg` - Diagnostic message reported when `!cond`.
///
/// # Errors
///
/// Returns [`CoblangError::UnimplementedFeature`] when `cond` is `false`.
fn check(cond: bool, msg: &'static str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(CoblangError::UnimplementedFeature {
            feature: FeatureTag::FeatureMoveInit,
            construct: String::from(msg),
            location: String::from("region_100_cov_suite.rs:1:1"),
        })
    }
}

/// Builds a [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
/// * `len` - Byte length of the span.
const fn mk_span(fid: FileId, len: u32) -> SourceSpan {
    SourceSpan::new(
        fid,
        ByteOffset::ZERO,
        ByteLength::new(len),
        ExpansionId::ROOT,
    )
}

/// Creates a [`SourceMap`] containing a single synthetic source buffer `content`.
///
/// # Arguments
///
/// * `name` - Logical source filename.
/// * `content` - Source text registered in the map.
///
/// # Errors
///
/// Returns [`CoblangError`] if registering the synthetic file fails.
fn mk_source_with(name: &str, content: &str) -> Result<(SourceMap, SourceSpan)> {
    let mut sm = SourceMap::new();
    let len = u32::try_from(content.len()).unwrap_or(16).max(1);
    let fid = sm.add_file(String::from(name), String::from(content))?;
    Ok((sm, mk_span(fid, len)))
}

/// Builds a Working-Storage [`HirDataItem`].
///
/// # Arguments
///
/// * `id_num` - Numeric [`DataItemId`].
/// * `name` - Optional symbol ID.
/// * `off` - Byte offset within its root buffer.
/// * `sz` - Total byte size.
/// * `ty` - Storage [`HirType`].
/// * `sp` - Source span.
const fn mk_item(
    id_num: u32,
    name: Option<SymbolId>,
    off: u32,
    sz: u32,
    ty: HirType,
    sp: SourceSpan,
) -> HirDataItem {
    HirDataItem {
        id: DataItemId::new(id_num),
        scope: ScopeId::new(0),
        name,
        level: LevelNumber::Hierarchy(1),
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty,
        byte_offset: ByteOffset::new(off),
        total_byte_size: sz,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: sp,
    }
}

/// Builds an unsubscripted [`HirPlace`].
///
/// # Arguments
///
/// * `id_num` - Target [`DataItemId`] raw index.
/// * `off` - Static byte offset.
/// * `ty` - Effective [`HirType`].
/// * `sp` - Source span.
const fn mk_place(id_num: u32, off: u32, ty: HirType, sp: SourceSpan) -> HirPlace {
    HirPlace {
        item: DataItemId::new(id_num),
        static_offset: ByteOffset::new(off),
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    }
}

/// Builds a minimal [`HirProgram`] shell.
///
/// # Arguments
///
/// * `unit_id` - Numeric [`ProgramUnitId`].
/// * `name` - Program [`SymbolId`].
/// * `data_items` - Program [`HirDataItem`] table.
/// * `stmts` - Entry [`HirStmt`] list.
/// * `sp` - Program [`SourceSpan`].
fn mk_prog(
    unit_id: u32,
    name: SymbolId,
    data_items: Vec<HirDataItem>,
    stmts: Vec<HirStmt>,
    sp: SourceSpan,
) -> HirProgram {
    HirProgram {
        id: ProgramUnitId::new(unit_id),
        scope: ScopeId::new(unit_id),
        name,
        formatting: HirProgramFormatting::default(),
        arithmetic_mode: HirArithmeticMode::Native,
        perform_style: HirPerformStyle::IsoStack,
        segment_limit: 50,
        odo_slide: HirOdoSlideMode::FixedOffsets,
        recursivity: HirRecursivity::NonRecursive,
        initial_state: HirInitialState::RetainStorage,
        alphabets: Vec::new(),
        collating_sequence: None,
        custom_classes: Vec::new(),
        switches: Vec::new(),
        files: Vec::new(),
        data_items,
        table_init_values: BTreeMap::new(),
        pic_l_depending: BTreeMap::new(),
        conditions_88: Vec::new(),
        reports: Vec::new(),
        comm_cds: Vec::new(),
        report_plans: Vec::new(),
        screen_plans: Vec::new(),
        screen_special_regs: HirScreenSpecialRegs::default(),
        using_params: Vec::new(),
        returning_item: None,
        entry_statements: stmts,
        procedures: Vec::new(),
        fallthrough_limit_pid: None,
        declaratives: Vec::new(),
        nested: Vec::new(),
        span: sp,
    }
}

/// Wraps `programs` into a [`ResolvedHirModule`] with `ptr_width` and `endian`.
///
/// # Arguments
///
/// * `programs` - Top-level [`HirProgram`] units.
/// * `ptr_width` - Target pointer byte width.
/// * `endian` - Target memory endianness.
const fn mk_mod(
    programs: Vec<HirProgram>,
    ptr_width: PointerByteWidth,
    endian: TargetEndianness,
) -> ResolvedHirModule {
    ResolvedHirModule(HirModule {
        pointer_width: ptr_width,
        target_endianness: endian,
        programs,
        functions: Vec::new(),
        classes: Vec::<HirClass>::new(),
        m13_units: Vec::new(),
    })
}

/// Builds an unscaled decimal integer constant [`HirExpr`].
///
/// # Arguments
///
/// * `sym` - Interned integer literal text symbol.
/// * `sp` - Source span.
const fn mk_int_expr(sym: SymbolId, sp: SourceSpan) -> HirExpr {
    HirExpr::Const {
        value: HirConstValue::Decimal {
            text: sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    }
}

/// Builds a `Cobol74` [`HirFileConnector`] for `lower_m14.rs` dialect profile coverage.
///
/// # Arguments
///
/// * `name` - File connector [`SymbolId`].
/// * `sp` - Source span.
fn mk_cobol74_file_connector(name: SymbolId, sp: SourceSpan) -> HirFileConnector {
    HirFileConnector {
        id: FileConnectorId::new(0),
        name,
        kind: HirConnectorKind::Fd,
        sharing: HirConnectorSharing::UnitOwned {
            owner_unit: ProgramUnitId::new(0),
            owner_fc: FileConnectorId::new(0),
        },
        record_area_group: FileConnectorId::new(0),
        organization: HirFileOrganization::Indexed,
        access_mode: HirFileAccessMode::Dynamic,
        optionality: HirFileOptionality::Required,
        assign: HirAssignSpec::Literal(String::from("c74.dat")),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        depending_on_item: None,
        records: vec![DataItemId::new(0)],
        status_item: None,
        secondary_status_item: None,
        relative_key_item: None,
        primary_split_name: None,
        primary_key_items: vec![DataItemId::new(0)],
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
        lock_mode: HirFileLockMode::Default,
        lock_batch_hint: coblang_common::FileLockBatchHint::None,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        linage: None,
        collating_alphabet: None,
        primary_collating_override: HirKeyCollationOverride::InheritFile,
        file_format_override: HirFileFormatOverride::Cobol74,
        span: sp,
    }
}

/// Covers `M13PropagateRaising::symbol_name`, `decode_mangled_cobol_prog_suffix` short escape `?`,
/// MLIR 23 `build_global_ctors_attrs`, and `fuse_decimal`'s `SsaValueOrigin::IntConst` arm.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR verification or invariant checks fail.
#[test]
fn fuse_decimal_int_const_and_llvm_helper_regions() -> Result<()> {
    check(
        RtDispatchTarget::M13PropagateRaising.symbol_name() == "coblang_rt_m13_propagate_raising",
        "M13PropagateRaising symbol",
    )?;
    check(
        decode_mangled_cobol_prog_suffix("_A").is_none(),
        "truncated second hex nibble",
    )?;
    check(
        decode_mangled_cobol_prog_suffix("_AZ_").is_none(),
        "invalid second hex nibble",
    )?;

    let ctx = CobolMlirContext::new();
    let raw = ctx.raw();
    let v23_attrs =
        build_global_ctors_attrs(raw, "__coblang_register_tu", LlvmToolchainVersion::V23);
    check(v23_attrs.len() == 3, "V23 global_ctors includes data attr")?;

    let loc = ctx.unknown_location();
    let module = Module::new(loc);
    let rc_op = CobolStorageOp {
        sym_name: "__rc",
        storage_kind: StorageKind::Working,
        byte_size: 4,
        alignment: 4,
        init_bytes: &[0; 4],
    }
    .build(&ctx, loc)?;
    let _ignored = module.body().append_operation(rc_op);

    let reg = Region::new();
    let blk = reg.append_block(Block::new(&[]));
    let i64_ty = IntegerType::new(raw, 64).into();
    let c4_ref = blk.append_operation(arith::constant(
        raw,
        IntegerAttribute::new(i64_ty, 4).into(),
        loc,
    ));
    for c4_res in (0..1).filter_map(|i| c4_ref.result(i).ok()) {
        let c4 = c4_res.into();
        let push_op = CobolRtDispatchOp {
            target: RtDispatchTarget::DecPushField,
            operands: &[c4, c4, c4, c4],
        }
        .build(&ctx, loc)?;
        let _ignored = blk.append_operation(push_op);
    }
    let gb_op = CobolGobackOp {
        mode: GobackMode::ExitProgram,
    }
    .build(&ctx, loc)?;
    let _ignored = blk.append_operation(gb_op);

    let prog_op = CobolProgramOp {
        sym_name: String::from("FUSEP"),
        raw_c_alias: String::new(),
        rc_slot_sym: String::from("__rc"),
        initial_state: InitialStateMode::Retained,
        recursivity: RecursivityMode::NonRecursive,
        entry_convention: EntryConventionMode::Cobol,
        body: reg,
    }
    .build(&ctx, loc)?;
    let _ignored = module.body().append_operation(prog_op);
    let verified = verify_cobol_module(module)?;
    let _fused = run_fuse_decimal_pass(&ctx, verified)?;
    Ok(())
}

/// Builds statements exercising `PROCEDURE DIVISION RAISING` OO fallback and `OCCURS DYNAMIC` writes/resizes.
///
/// # Arguments
///
/// * `bin_ty` - 4-byte native `BinaryInt` [`HirType`].
/// * `dec_ty` - 3-byte `PackedDecimal` [`HirType`].
/// * `one_e` - Integer `1` [`HirExpr`].
/// * `ec_sym` - Exception location [`SymbolId`].
/// * `sp` - Source span.
fn build_cobol2014_raising_and_dyntbl_stmts(
    bin_ty: &HirType,
    dec_ty: &HirType,
    one_e: &HirExpr,
    ec_sym: SymbolId,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let mk_init = |tid: u32, cid: u32, len: u32| {
        HirStmt::M20(Box::new(HirM20Stmt::DynTableInit(Box::new(
            HirDynamicTableSpec {
                table_item: DataItemId::new(tid),
                dim_index: 0,
                capacity_item: DataItemId::new(cid),
                elem_byte_len: len,
                min_from: 0,
                max_to: 8,
                init_prototype_bytes: vec![0; len as usize],
                span: sp,
            },
        ))))
    };
    let mut bin_elem = mk_place(0, 0, bin_ty.clone(), sp);
    bin_elem.subscripts = vec![(one_e.clone(), 4)];
    bin_elem.check_mask = ExceptionCheckMask::DYN_TABLE_WRITE;

    let mut dec_elem = mk_place(1, 0, dec_ty.clone(), sp);
    dec_elem.subscripts = vec![(one_e.clone(), 3)];
    dec_elem.check_mask = ExceptionCheckMask::DYN_TABLE_WRITE;

    vec![
        HirStmt::M20(Box::new(HirM20Stmt::UnitRaisingContract(Box::new(
            HirRaisingSpec {
                ec_codes: Vec::new(),
                oo_classes: vec![String::from("AppEx")],
                span: sp,
            },
        )))),
        mk_init(0, 2, 4),
        mk_init(1, 3, 3),
        HirStmt::M20(Box::new(HirM20Stmt::DynTableResize(Box::new(
            HirDynTableResizeStmt {
                table_item: DataItemId::new(0),
                mode: HirDynTableResizeMode::Absolute,
                operand: one_e.clone(),
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::DynTableResize(Box::new(
            HirDynTableResizeStmt {
                table_item: DataItemId::new(0),
                mode: HirDynTableResizeMode::StepDown,
                operand: one_e.clone(),
                span: sp,
            },
        )))),
        HirStmt::Move {
            src: one_e.clone(),
            dst: bin_elem,
            span: sp,
        },
        HirStmt::Move {
            src: one_e.clone(),
            dst: dec_elem,
            span: sp,
        },
        HirStmt::CheckException(HirCheckExceptionStmt {
            location_sym: ec_sym,
            statement_sym: ec_sym,
            span: sp,
        }),
    ]
}

/// Builds a minimal `OCCURS DYNAMIC` `PackedDecimal` table write statement list without `EC-*` tracking.
///
/// # Arguments
///
/// * `dec_ty` - 3-byte `COMP-3` [`HirType`].
/// * `one_e` - Integer `1` [`HirExpr`].
/// * `sp` - Source span.
fn build_no_ec_dyntbl_dec_stmts(dec_ty: &HirType, one_e: &HirExpr, sp: SourceSpan) -> Vec<HirStmt> {
    let mut dec_elem = mk_place(1, 0, dec_ty.clone(), sp);
    dec_elem.subscripts = vec![(one_e.clone(), 3)];
    dec_elem.check_mask = ExceptionCheckMask::DYN_TABLE_WRITE;
    vec![
        HirStmt::M20(Box::new(HirM20Stmt::DynTableInit(Box::new(
            HirDynamicTableSpec {
                table_item: DataItemId::new(1),
                dim_index: 0,
                capacity_item: DataItemId::new(3),
                elem_byte_len: 3,
                min_from: 0,
                max_to: 8,
                init_prototype_bytes: vec![0; 3],
                span: sp,
            },
        )))),
        HirStmt::Move {
            src: one_e.clone(),
            dst: dec_elem,
            span: sp,
        },
    ]
}

/// Covers all remaining regions in `lower_cobol2014.rs`, `lower_m13.rs`, and `lower_m20.rs` (`UnitRaisingContract`).
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR or LLVM lowering fails.
#[test]
fn cobol2014_raising_oo_and_dyntbl_writes_regions() -> Result<()> {
    let (sm, sp) = mk_source_with(
        "c2014.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. C14.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("C14")?;
    let one_sym = interner.intern("1")?;
    let one_e = mk_int_expr(one_sym, sp);

    let bin_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dec_ty = HirType::PackedDecimal {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let cap_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dim_bin = HirOccursDim {
        min: 0,
        max: 8,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let dim_dec = HirOccursDim {
        element_byte_stride: 3,
        ..dim_bin.clone()
    };
    let mut tbl_bin = mk_item(0, None, 0, 32, bin_ty.clone(), sp);
    tbl_bin.dimensions = vec![dim_bin];
    let mut tbl_dec = mk_item(1, None, 0, 24, dec_ty.clone(), sp);
    tbl_dec.dimensions = vec![dim_dec];
    let cap_a = mk_item(2, None, 0, 8, cap_ty.clone(), sp);
    let cap_b = mk_item(3, None, 0, 8, cap_ty, sp);

    let stmts = build_cobol2014_raising_and_dyntbl_stmts(&bin_ty, &dec_ty, &one_e, p_sym, sp);
    let no_ec_stmts = build_no_ec_dyntbl_dec_stmts(&dec_ty, &one_e, sp);
    let items = vec![tbl_bin, tbl_dec, cap_a, cap_b];
    let prog = mk_prog(0, p_sym, items.clone(), stmts, sp);
    let no_ec_sym = interner.intern("C14NOEC")?;
    let prog_no_ec = mk_prog(1, no_ec_sym, items, no_ec_stmts, sp);
    let hir = mk_mod(
        vec![prog, prog_no_ec],
        PointerByteWidth::Bytes8,
        TargetEndianness::Little,
    );

    let ctx = CobolMlirContext::new();
    let cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let ir = lower_cobol_to_llvm_mlir(&ctx, &cm, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    check(
        ir.to_mlir_text()
            .contains("coblang_rt_m13_propagate_raising"),
        "emits M13PropagateRaising",
    )
}

/// Covers all remaining branches and regions in `lower_cobol2023.rs` and `lower_comm.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR lowering fails.
#[test]
fn cobol2023_ec_mcs_wait_and_comm_input_output_regions() -> Result<()> {
    let (sm, sp) = mk_source_with(
        "c23comm.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. C23.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("C23")?;
    let alp8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_item(0, None, 0, 8, alp8.clone(), sp),
        mk_item(1, None, 8, 8, HirType::Pointer, sp),
    ];
    let ws_pl = mk_place(0, 0, alp8, sp);
    let h_pl = mk_place(1, 8, HirType::Pointer, sp);
    let nop_disp = HirStmt::Display {
        operands: vec![HirExpr::Place(ws_pl.clone())],
        device: HirDisplayDevice::Stdout,
        advancing: HirAdvancing::NoAdvancing,
        span: sp,
    };
    let mut stmts = vec![
        HirStmt::CheckException(HirCheckExceptionStmt {
            location_sym: p_sym,
            statement_sym: p_sym,
            span: sp,
        }),
        HirStmt::M20(Box::new(HirM20Stmt::AsyncWait(Box::new(
            HirAsyncWaitStmt {
                handles: vec![h_pl],
                count_into: None,
                completed_into: None,
                on_exception: Vec::new(),
                not_on_exception: vec![nop_disp.clone()],
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::McsSend(Box::new(HirMcsSendStmt {
            destination: Some(HirExpr::Const {
                value: HirConstValue::Bytes(b"Q1".to_vec()),
                span: sp,
            }),
            source: HirExpr::Place(ws_pl.clone()),
            conversation: None,
            conv_action: HirMcsConvAction::None,
            wait_mode: HirMcsWaitMode::NoWait,
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })))),
        HirStmt::M20(Box::new(HirM20Stmt::McsReceive(Box::new(
            HirMcsReceiveStmt {
                source: None,
                destination: ws_pl.clone(),
                conversation: None,
                conv_action: HirMcsConvAction::None,
                wait_mode: HirMcsWaitMode::NoWait,
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: sp,
            },
        )))),
    ];
    append_comm_input_output_stmts(&mut stmts, &ws_pl, &nop_disp, sp);
    let prog = mk_prog(0, p_sym, items, stmts, sp);
    let hir = mk_mod(
        vec![prog],
        PointerByteWidth::Bytes8,
        TargetEndianness::Little,
    );
    let ctx = CobolMlirContext::new();
    let _cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    Ok(())
}

/// Appends `Input`/`Output` `CD`, `InputQueue`/`OutputDestination`, `Esi`/`Emi`, and `Message` `NO DATA` statements.
///
/// # Arguments
///
/// * `stmts` - Target statement list.
/// * `cd_pl` - `CD` buffer [`HirPlace`].
/// * `nop_disp` - Handler statement for `NO DATA`.
/// * `sp` - Source span.
fn append_comm_input_output_stmts(
    stmts: &mut Vec<HirStmt>,
    cd_pl: &HirPlace,
    nop_disp: &HirStmt,
    sp: SourceSpan,
) {
    let cd_in = HirCommCd {
        cd_item: cd_pl.item,
        direction: HirCommDirection::Input,
        initial: HirCommInitialMode::Initial,
        dest_occurs: 1,
        span: sp,
    };
    let cd_out = HirCommCd {
        direction: HirCommDirection::Output,
        ..cd_in
    };
    stmts.extend([
        HirStmt::Comm(Box::new(HirCommStmt::EnableDisable {
            action: HirCommToggleAction::Enable,
            mode: HirCommEndpointMode::InputQueue,
            cd: cd_in,
            cd_place: cd_pl.clone(),
            key: None,
            span: sp,
        })),
        HirStmt::Comm(Box::new(HirCommStmt::EnableDisable {
            action: HirCommToggleAction::Enable,
            mode: HirCommEndpointMode::OutputDestination,
            cd: cd_out,
            cd_place: cd_pl.clone(),
            key: None,
            span: sp,
        })),
        HirStmt::Comm(Box::new(HirCommStmt::Send {
            cd: cd_out,
            cd_place: cd_pl.clone(),
            from: Some(HirExpr::Place(cd_pl.clone())),
            indicator: HirCommSendIndicator::Esi,
            advancing_lines: None,
            span: sp,
        })),
        HirStmt::Comm(Box::new(HirCommStmt::Send {
            cd: cd_out,
            cd_place: cd_pl.clone(),
            from: Some(HirExpr::Place(cd_pl.clone())),
            indicator: HirCommSendIndicator::Emi,
            advancing_lines: None,
            span: sp,
        })),
        HirStmt::Comm(Box::new(HirCommStmt::Receive {
            cd: cd_in,
            cd_place: cd_pl.clone(),
            unit: HirCommReceiveUnit::Message,
            into: cd_pl.clone(),
            no_data: vec![nop_disp.clone()],
            with_data: Vec::new(),
            span: sp,
        })),
    ]);
}

/// Covers `lower_bit.rs` (`Xor` and non-bit `M20` `Move`), `lower_m11.rs` (`AS   .`), `lower_m12.rs` (`FunctionPointer`),
/// and `lower_m14.rs` (`HirFileFormatOverride::Cobol74`).
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR lowering fails.
#[test]
fn bit_xor_m11_trailing_as_m12_fn_ptr_and_m14_cobol74_regions() -> Result<()> {
    let (sm, sp) = mk_source_with(
        "as_edge.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P AS   .\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("P")?;

    let alp8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let bit4 = HirType::Bit { bit_len: 4 };
    let items = vec![
        mk_item(0, Some(p_sym), 0, 8, alp8.clone(), sp),
        mk_item(1, None, 8, 1, bit4.clone(), sp),
        mk_item(2, None, 16, 8, HirType::ProgramPointer, sp),
    ];
    let bit_pl = mk_place(1, 8, bit4, sp);
    let fp_pl = mk_place(2, 16, HirType::ProgramPointer, sp);

    let xor_bit = HirExpr::M20(Box::new(HirM20Expr::Bit(Box::new(HirBitExpr::Binary {
        op: HirBitBinOp::Xor,
        lhs: Box::new(HirBitExpr::Literal {
            bits: b"1010".to_vec(),
            span: sp,
        }),
        rhs: Box::new(HirBitExpr::Literal {
            bits: b"0110".to_vec(),
            span: sp,
        }),
        span: sp,
    }))));
    let fn_ptr_call = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::FunctionPointer {
            ptr_place: Box::new(fp_pl),
            proto_external: None,
        },
        args: Vec::new(),
        refmod: None,
        return_ty: alp8,
        location_sym: p_sym,
        span: sp,
    }));
    let stmts = vec![
        HirStmt::Move {
            src: xor_bit,
            dst: bit_pl.clone(),
            span: sp,
        },
        HirStmt::Move {
            src: HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: sp })),
            dst: bit_pl,
            span: sp,
        },
        HirStmt::Display {
            operands: vec![fn_ptr_call],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::FileStart(Box::new(HirFileStartStmt {
            file: FileConnectorId::new(0),
            mode: HirStartMode::First,
            inline_presence: HirInlineClausePresence::Absent,
            on_invalid_key: Vec::new(),
            not_on_invalid_key: Vec::new(),
            decls: HirFileDeclSet::default(),
            span: sp,
        })),
    ];
    let mut prog = mk_prog(0, p_sym, items, stmts, sp);
    prog.files.push(mk_cobol74_file_connector(p_sym, sp));

    let hir = mk_mod(
        vec![prog],
        PointerByteWidth::Bytes8,
        TargetEndianness::Little,
    );
    let ctx = CobolMlirContext::new();
    let _cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    for (idx, hdr) in [
        "IDENTIFICATION DIVISION.\nPROGRAM-ID.AS 'Y'.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P AS1.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P AS \"X\".\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P AS X.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P AS \"UNTERM\n",
    ]
    .into_iter()
    .enumerate()
    {
        let (hdr_map, hdr_span) = mk_source_with(&format!("as_{idx}.cob"), hdr)?;
        let h_prog = mk_prog(0, p_sym, Vec::new(), Vec::new(), hdr_span);
        let h_hir = mk_mod(
            vec![h_prog],
            PointerByteWidth::Bytes8,
            TargetEndianness::Little,
        );
        let _hm = lower_hir_to_cobol_mlir(&ctx, &h_hir, &hdr_map, &interner)?;
    }
    Ok(())
}

/// Builds the two `HirStmt::Loop` fixtures exercising `LoopDecimalHoistCollector` subscript pinning and opaque subscripts.
///
/// # Arguments
///
/// * `p3_ty` - 3-byte `COMP-3` [`HirType`].
/// * `syms` - `(one_sym, two_sym, three_sym)` integer literal symbols.
/// * `sp` - Source span.
fn build_hoisted_decimal_loop_stmts(
    p3_ty: &HirType,
    syms: (SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let (one_sym, two_sym, three_sym) = syms;
    let one_e = mk_int_expr(one_sym, sp);
    let two_e = mk_int_expr(two_sym, sp);
    let three_e = mk_int_expr(three_sym, sp);

    let idx_pl = mk_place(2, 0, p3_ty.clone(), sp);
    let acc_pl = mk_place(3, 0, p3_ty.clone(), sp);
    let mut elem_by_idx = mk_place(4, 0, p3_ty.clone(), sp);
    elem_by_idx.subscripts = vec![(HirExpr::Place(idx_pl.clone()), 3)];

    let mod_sub = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::Mod.to_abi_code(),
        },
        args: vec![HirM12Arg::Expr(two_e), HirM12Arg::Expr(three_e.clone())],
        refmod: None,
        return_ty: p3_ty.clone(),
        location_sym: one_sym,
        span: sp,
    }));
    let mut elem_by_mod = mk_place(4, 0, p3_ty.clone(), sp);
    elem_by_mod.subscripts = vec![(mod_sub, 3)];

    let loop_pinned = HirStmt::Loop {
        kind: HirLoopKind::UserPerform,
        test_before: HirLoopTest::Before,
        until: HirCondition::Compare {
            op: HirRelOp::Gt,
            lhs: HirExpr::Place(idx_pl.clone()),
            rhs: three_e.clone(),
        },
        body: vec![
            HirStmt::Move {
                src: HirExpr::Place(elem_by_idx),
                dst: acc_pl.clone(),
                span: sp,
            },
            HirStmt::Move {
                src: one_e,
                dst: idx_pl,
                span: sp,
            },
        ],
        cycle_step: Vec::new(),
        span: sp,
    };
    let loop_opaque = HirStmt::Loop {
        kind: HirLoopKind::UserPerform,
        test_before: HirLoopTest::Before,
        until: HirCondition::Compare {
            op: HirRelOp::Gt,
            lhs: HirExpr::Place(acc_pl.clone()),
            rhs: three_e,
        },
        body: vec![HirStmt::Move {
            src: HirExpr::Place(elem_by_mod),
            dst: acc_pl,
            span: sp,
        }],
        cycle_step: Vec::new(),
        span: sp,
    };
    vec![loop_pinned, loop_opaque]
}

/// Builds the 8 [`HirDataItem`]s (`FLOAT-DECIMAL-34`, `Utf8`, `COMP-3` scalars/table, and `01` group) for `EDGP`.
///
/// # Arguments
///
/// * `tys` - `(raw_u8_ty, alp4_ty, p3_ty)` storage types.
/// * `sp` - Source span.
fn build_edgp_data_items(tys: (&HirType, &HirType, &HirType), sp: SourceSpan) -> Vec<HirDataItem> {
    let (raw_u8_ty, alp4, p3_ty) = tys;
    let d128_ty = HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal128,
    };
    let mut d128_item = mk_item(0, None, 0, 16, d128_ty, sp);
    d128_item.section = HirStorageSection::Linkage;
    let u8_item = mk_item(1, None, 0, 16, raw_u8_ty.clone(), sp);
    let idx_item = mk_item(2, None, 0, 3, p3_ty.clone(), sp);
    let acc_item = mk_item(3, None, 0, 3, p3_ty.clone(), sp);
    let mut tbl_item = mk_item(4, None, 0, 15, p3_ty.clone(), sp);
    tbl_item.dimensions = vec![HirOccursDim {
        min: 1,
        max: 5,
        element_byte_stride: 3,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let grp8 = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let mut root_grp = mk_item(5, None, 0, 8, grp8, sp);
    root_grp.children = vec![DataItemId::new(6), DataItemId::new(7)];
    let mut left_sub = mk_item(6, None, 0, 4, alp4.clone(), sp);
    left_sub.level = LevelNumber::Hierarchy(5);
    left_sub.parent = Some(DataItemId::new(5));
    let mut right_sub = mk_item(7, None, 4, 4, alp4.clone(), sp);
    right_sub.level = LevelNumber::Hierarchy(5);
    right_sub.parent = Some(DataItemId::new(5));
    vec![
        d128_item, u8_item, idx_item, acc_item, tbl_item, root_grp, left_sub, right_sub,
    ]
}

/// Covers `FLOAT-DECIMAL-34` (`val_dec128`), open-ended `Utf8` `RefMod`, and 32-bit `CobolTrimOp`.
///
/// Also exercises `HirCondition::Xor`, `ALPHABETIC-PRE85`, big-endian chunk compare,
/// `BOUND_REF_MOD` group extent, and `LoopDecimalHoistCollector`.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR or LLVM lowering fails.
#[test]
fn lower_from_hir_and_llvm_dec128_utf8_trim_and_loop_hoist_regions() -> Result<()> {
    let (sm, sp) = mk_source_with(
        "edges.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. EDGP.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("EDGP")?;
    let trim_sym = interner.intern("TRIM")?;
    let pre85_sym = interner.intern("ALPHABETIC-PRE85")?;
    let one_sym = interner.intern("1")?;
    let two_sym = interner.intern("2")?;
    let three_sym = interner.intern("3")?;

    let raw_u8_ty = HirType::Utf8 { byte_len: 16 };
    let p3_ty = HirType::PackedDecimal {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let alp4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let items = build_edgp_data_items((&raw_u8_ty, &alp4, &p3_ty), sp);
    let stmts = build_edgp_statements(
        (&raw_u8_ty, &alp4, &p3_ty),
        (trim_sym, pre85_sym),
        (one_sym, two_sym, three_sym),
        sp,
    );
    let mut prog = mk_prog(0, p_sym, items, stmts, sp);
    prog.formatting.target_endianness = TargetEndianness::Big;
    prog.using_params.push(HirUsingParam {
        item: DataItemId::new(0),
        mode: HirPassingMode::ByValue,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::Fixed,
        source: HirParamSource::Using,
        span: sp,
    });

    let ctx = CobolMlirContext::new();
    let hir_be = mk_mod(
        vec![prog.clone()],
        PointerByteWidth::Bytes8,
        TargetEndianness::Big,
    );
    let cm_be = lower_hir_to_cobol_mlir(&ctx, &hir_be, &sm, &interner)?;
    let _llvm_be =
        lower_cobol_to_llvm_mlir(&ctx, &cm_be, OptimizationLevel::O0, MainEntryMode::OmitMain)?;

    prog.formatting.target_endianness = TargetEndianness::Little;
    let hir_w32 = mk_mod(
        vec![prog],
        PointerByteWidth::Bytes4,
        TargetEndianness::Little,
    );
    let cm_w32 = lower_hir_to_cobol_mlir(&ctx, &hir_w32, &sm, &interner)?;
    let _llvm_w32 = lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &cm_w32,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
        Some("wasm32-wasip1"),
    )?;
    Ok(())
}

/// Builds the `EDGP` statement sequence exercising UTF-8 `RefMod`, `TRIM`, `Xor`, `ALPHABETIC-PRE85`,
/// big-endian `<` comparison, checked subordinate `RefMod`, and hoisted-decimal loops.
///
/// # Arguments
///
/// * `tys` - `(raw_u8_ty, alp4_ty, p3_ty)` storage types.
/// * `fn_syms` - `(trim_sym, pre85_sym)` interned symbols.
/// * `num_syms` - `(one_sym, two_sym, three_sym)` integer literal symbols.
/// * `sp` - Source span.
fn build_edgp_statements(
    tys: (&HirType, &HirType, &HirType),
    fn_syms: (SymbolId, SymbolId),
    num_syms: (SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let (raw_u8_ty, alp4, p3_ty) = tys;
    let (trim_sym, pre85_sym) = fn_syms;
    let (one_sym, two_sym, _) = num_syms;

    let mut u8_rm = mk_place(1, 0, raw_u8_ty.clone(), sp);
    u8_rm.refmod = Some(HirRefMod {
        offset: Box::new(mk_int_expr(two_sym, sp)),
        length: None,
    });
    let mut sub_checked_rm = mk_place(6, 0, alp4.clone(), sp);
    sub_checked_rm.check_mask = ExceptionCheckMask::BOUND_REF_MOD;
    sub_checked_rm.refmod = Some(HirRefMod {
        offset: Box::new(mk_int_expr(one_sym, sp)),
        length: Some(Box::new(mk_int_expr(two_sym, sp))),
    });
    let left_sub_pl = mk_place(6, 0, alp4.clone(), sp);
    let right_sub_pl = mk_place(7, 4, alp4.clone(), sp);
    let trim_expr = HirExpr::CallFunction {
        name: trim_sym,
        args: vec![HirExpr::Place(left_sub_pl.clone())],
        span: sp,
    };

    let mut out = vec![
        HirStmt::Display {
            operands: vec![
                HirExpr::Place(u8_rm),
                HirExpr::Place(sub_checked_rm),
                trim_expr,
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::If {
            cond: HirCondition::Xor(
                Box::new(HirCondition::ClassCheck {
                    expr: HirExpr::Place(left_sub_pl.clone()),
                    class_name: pre85_sym,
                }),
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Lt,
                    lhs: HirExpr::Place(left_sub_pl),
                    rhs: HirExpr::Place(right_sub_pl),
                }),
            ),
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    ];
    out.extend(build_hoisted_decimal_loop_stmts(p3_ty, num_syms, sp));
    out
}

/// Covers ISO `HirArithmeticMode::{Standard, StandardBinary, StandardDecimal}` `AssignArith` lowering.
///
/// # Errors
///
/// Returns [`CoblangError`] if valid ISO arithmetic lowering fails.
#[test]
fn iso_arithmetic_modes_assign_arith_regions() -> Result<()> {
    let (sm, sp) = mk_source_with(
        "iso_arith.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. ISOA.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let mut interner = SymbolInterner::new();
    let one_sym = interner.intern("1")?;
    let one_e = mk_int_expr(one_sym, sp);

    let bin_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dec_ty = HirType::PackedDecimal {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let items = vec![
        mk_item(0, None, 0, 4, bin_ty.clone(), sp),
        mk_item(1, None, 4, 3, dec_ty.clone(), sp),
    ];
    let bin_pl = mk_place(0, 0, bin_ty, sp);
    let dec_pl = mk_place(1, 4, dec_ty, sp);
    let arith_stmts = vec![
        HirStmt::AssignArith {
            targets: vec![(bin_pl.clone(), HirRounding::Truncate)],
            expr: HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(HirExpr::Place(bin_pl)),
                rhs: Box::new(one_e.clone()),
                span: sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::AssignArith {
            targets: vec![(dec_pl.clone(), HirRounding::Truncate)],
            expr: HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(HirExpr::Place(dec_pl)),
                rhs: Box::new(one_e),
                span: sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
    ];

    let mut progs = Vec::new();
    for (uid, (label, mode)) in [
        ("ISOS", HirArithmeticMode::Standard),
        ("ISOB", HirArithmeticMode::StandardBinary),
        ("ISOD", HirArithmeticMode::StandardDecimal),
    ]
    .into_iter()
    .enumerate()
    {
        let sym = interner.intern(label)?;
        let mut p = mk_prog(
            u32::try_from(uid).unwrap_or(0),
            sym,
            items.clone(),
            arith_stmts.clone(),
            sp,
        );
        p.arithmetic_mode = mode;
        progs.push(p);
    }
    let ctx = CobolMlirContext::new();
    let hir_iso = mk_mod(progs, PointerByteWidth::Bytes8, TargetEndianness::Little);
    let _cm = lower_hir_to_cobol_mlir(&ctx, &hir_iso, &sm, &interner)?;
    Ok(())
}

/// Covers `lower_move_source_args` unresolved source place `Err` and `lower_single_program` nested unmapped span `Err`.
///
/// # Errors
///
/// Returns [`CoblangError`] if either invalid HIR fixture unexpectedly succeeds.
#[test]
fn unresolved_move_source_and_nested_bad_span_error_regions() -> Result<()> {
    let (sm, sp) = mk_source_with(
        "err_edges.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. ERRP.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
    )?;
    let mut interner = SymbolInterner::new();
    let bad_sym = interner.intern("BADSRC")?;
    let child_sym = interner.intern("BADCHILD")?;
    let dec_ty = HirType::PackedDecimal {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let items = vec![mk_item(0, None, 0, 3, dec_ty.clone(), sp)];
    let dec_pl = mk_place(0, 0, dec_ty, sp);
    let bad_src_pl = mk_place(
        999,
        0,
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        sp,
    );
    let bad_move = HirStmt::Move {
        src: HirExpr::Place(bad_src_pl),
        dst: dec_pl,
        span: sp,
    };
    let bad_prog = mk_prog(0, bad_sym, items, vec![bad_move], sp);
    let bad_hir = mk_mod(
        vec![bad_prog],
        PointerByteWidth::Bytes8,
        TargetEndianness::Little,
    );
    let ctx = CobolMlirContext::new();
    check(
        lower_hir_to_cobol_mlir(&ctx, &bad_hir, &sm, &interner).is_err(),
        "unresolved move source place returns Err",
    )?;

    let bad_child_sp = mk_span(FileId::new(999), 4);
    let bad_child = mk_prog(1, child_sym, Vec::new(), Vec::new(), bad_child_sp);
    let mut outer_prog = mk_prog(0, bad_sym, Vec::new(), Vec::new(), sp);
    outer_prog.nested.push(bad_child);
    let nested_hir = mk_mod(
        vec![outer_prog],
        PointerByteWidth::Bytes8,
        TargetEndianness::Little,
    );
    check(
        lower_hir_to_cobol_mlir(&ctx, &nested_hir, &sm, &interner).is_err(),
        "unmapped nested program span returns Err",
    )
}
