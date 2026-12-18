//! Comprehensive coverage closure suite for `coblang-mlir` dialects, passes, verifiers, and Phase 6 lowering.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use coblang_common::{
    ByteLength, ByteOffset, CoblangError, DataItemId, DigitCount, ExpansionId, FeatureTag, FileId,
    LevelNumber, OptimizationLevel, PointerByteWidth, ProgramUnitId, Result, ScaleFactor, ScopeId,
    SourceSpan, SymbolId, TargetEndianness,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, DynamicOdoPresence, ExceptionCheckMask, FloatDecimalWidth,
    HirAdvancing, HirArithmeticMode, HirAsyncBinding, HirAsyncCallStmt, HirAsyncPerformStmt,
    HirAsyncWaitStmt, HirBitBinOp, HirBitExpr, HirCallArg, HirCallReturning, HirCallSpec,
    HirCheckExceptionStmt, HirClass, HirCommCd, HirCommDirection, HirCommEndpointMode,
    HirCommInitialMode, HirCommReceiveUnit, HirCommSendIndicator, HirCommStmt, HirCommToggleAction,
    HirCondition, HirConstValue, HirDataItem, HirDecimalSign, HirDisplayDevice,
    HirDynTableResizeMode, HirDynTableResizeStmt, HirDynamicTableSpec, HirExpr,
    HirExternalCaseMode, HirFigurative, HirFreeTarget, HirInitialState, HirM12Arg, HirM12Callee,
    HirM12FunctionCall, HirM20Expr, HirM20Stmt, HirMcsConvAction, HirMcsReceiveStmt,
    HirMcsSendStmt, HirMcsWaitMode, HirModule, HirOccursDim, HirOdoSlideMode, HirOoClassSpec,
    HirOoInlineInvokeExpr, HirOoReceiver, HirParamLengthMode, HirParamOptionality, HirParamSource,
    HirPassingMode, HirPerformStyle, HirPlace, HirProgram, HirProgramFormatting, HirRecursivity,
    HirRefMod, HirRelOp, HirRounding, HirScreenSpecialRegs, HirStmt, HirStorageSection,
    HirTxControlKind, HirTxControlStmt, HirTxEnrollScopeStmt, HirType, HirUsingParam,
    JustifiedSpec, NumericSignSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_mlir::lower_to_llvm::decode_mangled_cobol_prog_suffix;
use coblang_mlir::ops::{CobolProgramOp, EntryConventionMode, InitialStateMode, RecursivityMode};
use coblang_mlir::ops::{RtDispatchTarget, llvm_ptr_type, unwrap_built_op};
use coblang_mlir::storage_init::build_program_storage_plan;
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
    run_cobol_opt_passes, verify_cobol_module,
};
use melior::dialect::arith;
use melior::ir::attribute::{IntegerAttribute, StringAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Identifier, Location, Module, Region, RegionLike, Type};

/// Returns a `CoblangError::UnimplementedFeature` when `cond` is `false`.
///
/// # Arguments
///
/// * `cond` - Invariant condition expected to be `true`.
/// * `msg` - Diagnostic message reported on failure.
///
/// # Errors
///
/// Returns [`CoblangError::UnimplementedFeature`] when `!cond`.
fn check(cond: bool, msg: &'static str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(CoblangError::UnimplementedFeature {
            feature: FeatureTag::FeatureMoveInit,
            construct: String::from(msg),
            location: String::from("mlir_100_cov_suite.rs:1:1"),
        })
    }
}

/// Builds a [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Target [`FileId`].
/// * `off` - Byte offset.
/// * `len` - Byte length.
const fn mk_span(fid: FileId, off: u32, len: u32) -> SourceSpan {
    SourceSpan::new(
        fid,
        ByteOffset::new(off),
        ByteLength::new(len),
        ExpansionId::ROOT,
    )
}

/// Allocates a [`SourceMap`] with a single synthetic COBOL file.
///
/// # Errors
///
/// Returns [`CoblangError`] if registering the synthetic file fails.
fn mk_source_env() -> Result<(SourceMap, SourceSpan)> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("cov.cob"),
        String::from(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. COV.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
        ),
    )?;
    Ok((sm, mk_span(fid, 0, 24)))
}

/// Builds a Working-Storage [`HirDataItem`].
///
/// # Arguments
///
/// * `id_num` - Numeric [`DataItemId`].
/// * `name` - Optional symbol ID.
/// * `off` - Byte offset.
/// * `sz` - Total byte size.
/// * `ty` - Item [`HirType`].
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

/// Builds a plain [`HirPlace`] referencing `item` with `ty` at `off`.
///
/// # Arguments
///
/// * `id_num` - Numeric [`DataItemId`].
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

/// Wraps `programs` and `classes` into a [`ResolvedHirModule`] with `ptr_width`.
///
/// # Arguments
///
/// * `programs` - Top-level [`HirProgram`] units.
/// * `classes` - Top-level [`HirClass`] units.
/// * `ptr_width` - Target pointer byte width.
const fn mk_hir_mod(
    programs: Vec<HirProgram>,
    classes: Vec<HirClass>,
    ptr_width: PointerByteWidth,
) -> ResolvedHirModule {
    ResolvedHirModule(HirModule {
        pointer_width: ptr_width,
        target_endianness: TargetEndianness::Little,
        programs,
        functions: Vec::new(),
        classes,
        m13_units: Vec::new(),
    })
}

/// Builds a decimal [`HirConstValue`] integer literal expression.
///
/// # Arguments
///
/// * `sym` - Interned digit string symbol.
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

/// Covers `ops::unwrap_built_op` (`Ok`/`Err`), `AsyncProbeCallee`, and all 9 remaining `verifier.rs` error arms.
///
/// # Errors
///
/// Returns [`CoblangError`] if any expected verification failure unexpectedly succeeds.
#[test]
fn ops_and_verifier_all_error_arms() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let raw = ctx.raw();
    let loc = ctx.unknown_location();
    let i32_ty = IntegerType::new(raw, 32).into();
    let i64_ty = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(&ctx);

    let ok_op = unwrap_built_op(
        Ok(arith::constant(
            raw,
            IntegerAttribute::new(i32_ty, 1).into(),
            loc,
        )),
        loc,
    );
    check(ok_op.result_count() == 1, "unwrap_built_op Ok arm")?;
    let err_op = unwrap_built_op(
        OperationBuilder::new("arith.addi", loc)
            .enable_result_type_inference()
            .build(),
        loc,
    );
    check(err_op.result_count() == 0, "unwrap_built_op Err fallback")?;
    check(
        RtDispatchTarget::AsyncProbeCallee.symbol_name() == "coblang_rt_async_probe_callee",
        "AsyncProbeCallee symbol",
    )?;

    // 1. Nested invalid op inside `cobol.program` (`verifier.rs:70`).
    let m1 = Module::new(loc);
    let reg = Region::new();
    let blk = reg.append_block(Block::new(&[]));
    let _ignored = blk.append_operation(unwrap_built_op(
        OperationBuilder::new("cobol.nonexistent_inner", loc).build(),
        loc,
    ));
    let prog_op = CobolProgramOp {
        sym_name: String::from("P"),
        raw_c_alias: String::new(),
        rc_slot_sym: String::from("__rc"),
        initial_state: InitialStateMode::Retained,
        recursivity: RecursivityMode::NonRecursive,
        entry_convention: EntryConventionMode::Cobol,
        body: reg,
    }
    .build(&ctx, loc)?;
    let _ignored = m1.body().append_operation(prog_op);
    check(verify_cobol_module(m1).is_err(), "nested child_block err")?;

    verify_malformed_arity_and_storage_ops(&ctx, ptr_ty, i64_ty, i32_ty, loc)
}

/// Exercises `verifier.rs` arity, attribute, and `init_hex` error arms.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `ptr_ty` - `!llvm.ptr` type.
/// * `i64_ty` - `i64` type.
/// * `i32_ty` - `i32` type.
/// * `loc` - Unknown [`Location`].
///
/// # Errors
///
/// Returns [`CoblangError`] if any malformed module passes verification.
fn verify_malformed_arity_and_storage_ops<'c>(
    ctx: &'c CobolMlirContext,
    ptr_ty: Type<'c>,
    i64_ty: Type<'c>,
    i32_ty: Type<'c>,
    loc: Location<'c>,
) -> Result<()> {
    let raw = ctx.raw();
    // 2..4: Subscript (0 results), RefMod (0 results), Display (1 result).
    for kind in 0..3_u8 {
        let m_clean = Module::new(loc);
        let reg = Region::new();
        let blk = reg.append_block(Block::new(&[(ptr_ty, loc), (i64_ty, loc)]));
        if let Some((a0, a1)) = blk.argument(0).ok().zip(blk.argument(1).ok()) {
            let bad = match kind {
                0 => OperationBuilder::new("cobol.subscript", loc)
                    .add_operands(&[a0.into(), a1.into()])
                    .build(),
                1 => OperationBuilder::new("cobol.refmod", loc)
                    .add_operands(&[a0.into(), a1.into(), a1.into()])
                    .build(),
                _ => OperationBuilder::new("cobol.display", loc)
                    .add_results(&[i32_ty])
                    .build(),
            };
            let _ignored = blk.append_operation(unwrap_built_op(bad, loc));
        }
        let _ignored = m_clean.body().append_operation(
            CobolProgramOp {
                sym_name: String::from("P"),
                raw_c_alias: String::new(),
                rc_slot_sym: String::from("__rc"),
                initial_state: InitialStateMode::Retained,
                recursivity: RecursivityMode::NonRecursive,
                entry_convention: EntryConventionMode::Cobol,
                body: reg,
            }
            .build(ctx, loc)?,
        );
        check(verify_cobol_module(m_clean).is_err(), "sub/refmod/disp err")?;
    }

    // 5..9: Program (1 result, missing attrs) & Storage (1 result, missing attrs, bad init_hex).
    for case_id in 0..5_u8 {
        let m = Module::new(loc);
        let op = match case_id {
            0 => OperationBuilder::new("cobol.program", loc)
                .add_results(&[i32_ty])
                .build(),
            1 => OperationBuilder::new("cobol.program", loc).build(),
            2 => OperationBuilder::new("cobol.storage", loc)
                .add_results(&[i32_ty])
                .build(),
            3 => OperationBuilder::new("cobol.storage", loc).build(),
            _ => OperationBuilder::new("cobol.storage", loc)
                .add_attributes(&[
                    (
                        Identifier::new(raw, "sym_name"),
                        StringAttribute::new(raw, "g").into(),
                    ),
                    (
                        Identifier::new(raw, "storage_kind"),
                        StringAttribute::new(raw, "working").into(),
                    ),
                    (
                        Identifier::new(raw, "byte_size"),
                        IntegerAttribute::new(i64_ty, 1).into(),
                    ),
                    (
                        Identifier::new(raw, "alignment"),
                        IntegerAttribute::new(i64_ty, 1).into(),
                    ),
                    (
                        Identifier::new(raw, "init_hex"),
                        StringAttribute::new(raw, "ZZ").into(),
                    ),
                ])
                .build(),
        };
        let _ignored = m.body().append_operation(unwrap_built_op(op, loc));
        check(verify_cobol_module(m).is_err(), "prog/storage verifier err")?;
    }
    Ok(())
}

/// Covers `FLOAT-DECIMAL-16` `BY VALUE`, open-ended UTF-8 `RefMod`, and mangled-suffix decoding.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR/LLVM lowering or mangled-suffix assertions fail.
#[test]
fn llvm_lowering_dec64_utf8_refmod_and_mangle_edges() -> Result<()> {
    for bad in ["", "_", "_G0_", "_2G_", "_2D", "_2DX", "a"] {
        check(
            decode_mangled_cobol_prog_suffix(bad).is_none(),
            "bad mangle",
        )?;
    }
    check(
        decode_mangled_cobol_prog_suffix("A_2D_B").as_deref() == Some("A-B"),
        "valid _2D_ mangle",
    )?;

    let (sm, sp) = mk_source_env()?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("DEC64P")?;
    let d_sym = interner.intern("D64")?;
    let u_sym = interner.intern("U8S")?;
    let two_sym = interner.intern("2")?;

    let d64_ty = HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal64,
    };
    let mut d64_item = mk_item(0, Some(d_sym), 0, 8, d64_ty, sp);
    d64_item.section = HirStorageSection::Linkage;

    let u8_ty = HirType::Utf8Chars {
        max_chars: 8,
        byte_len: 32,
    };
    let u8_item = mk_item(1, Some(u_sym), 0, 32, u8_ty.clone(), sp);
    let mut u8_rm_pl = mk_place(1, 0, u8_ty, sp);
    u8_rm_pl.refmod = Some(HirRefMod {
        offset: Box::new(mk_int_expr(two_sym, sp)),
        length: None,
    });

    let disp = HirStmt::Display {
        operands: vec![HirExpr::Place(u8_rm_pl)],
        device: HirDisplayDevice::Stdout,
        advancing: HirAdvancing::AdvanceLine,
        span: sp,
    };
    let mut prog = mk_prog(0, p_sym, vec![d64_item, u8_item], vec![disp], sp);
    prog.using_params.push(HirUsingParam {
        item: DataItemId::new(0),
        mode: HirPassingMode::ByValue,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::Fixed,
        source: HirParamSource::Using,
        span: sp,
    });

    let hir = mk_hir_mod(vec![prog], Vec::new(), PointerByteWidth::Bytes8);
    let ctx = CobolMlirContext::new();
    let cob_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let opt_mod = run_cobol_opt_passes(&ctx, cob_mod, OptimizationLevel::O2)?;
    let _llvm = lower_cobol_to_llvm_mlir(
        &ctx,
        &opt_mod,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;
    Ok(())
}

/// Covers `StandardDecimal` compares, unmapped spans, deferred errors, M12 UTF-8 edges, and `storage_init`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any expected lowering outcome mismatches.
#[test]
fn hir_core_m11_m12_and_storage_split_edges() -> Result<()> {
    let (sm, sp) = mk_source_env()?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("ISOP")?;
    let c5_sym = interner.intern("C5")?;
    let zn_sym = interner.intern("ZN")?;
    let sv_sym = interner.intern("SV")?;
    let bad_flt = interner.intern("NOT_A_FLT")?;

    let ctx = CobolMlirContext::new();
    // 1. Unmapped `prog.span` (`[SPLIT-RG] fn L933`).
    let bad_span = mk_span(FileId::new(99_999), 0, 1);
    let bad_prog = mk_prog(0, p_sym, Vec::new(), Vec::new(), bad_span);
    let bad_hir = mk_hir_mod(vec![bad_prog], Vec::new(), PointerByteWidth::Bytes8);
    check(
        lower_hir_to_cobol_mlir(&ctx, &bad_hir, &sm, &interner).is_err(),
        "unmapped prog.span err",
    )?;

    // 2. Deferred error roundtrip (`keep_ok`/`keep_unit`/`finish_ok` `Err` arms in `--test`).
    let unres_disp = HirStmt::Display {
        operands: vec![HirExpr::Place(mk_place(99_999, 0, HirType::Index, sp))],
        device: HirDisplayDevice::Stdout,
        advancing: HirAdvancing::NoAdvancing,
        span: sp,
    };
    let def_hir = mk_hir_mod(
        vec![mk_prog(0, p_sym, Vec::new(), vec![unres_disp], sp)],
        Vec::new(),
        PointerByteWidth::Bytes8,
    );
    check(
        lower_hir_to_cobol_mlir(&ctx, &def_hir, &sm, &interner).is_err(),
        "deferred place err",
    )?;

    // 3. `StandardDecimal` compares + scaled `BY VALUE` formal + M12 UTF-8 `max_chars` 0 / u32::MAX.
    exercise_standard_decimal_m11_m12_and_storage(
        &ctx,
        &sm,
        &interner,
        (p_sym, c5_sym, zn_sym, sv_sym, bad_flt),
        sp,
    )
}

/// Builds a `FUNCTION UPPER-CASE(pl)` [`HirExpr`] for UTF-8 capacity edge testing.
///
/// # Arguments
///
/// * `pl` - Source storage [`HirPlace`].
/// * `loc_sym` - Exception location [`SymbolId`].
/// * `sp` - Source span.
fn mk_upper_case_call(pl: HirPlace, loc_sym: SymbolId, sp: SourceSpan) -> HirExpr {
    HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::UpperCase.to_abi_code(),
        },
        args: vec![HirM12Arg::Expr(HirExpr::Place(pl))],
        refmod: None,
        return_ty: HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        location_sym: loc_sym,
        span: sp,
    }))
}

/// Exercises `StandardDecimal` compares, scaled `BY VALUE`, M12 `bytes_cat_code`, and `storage_init` errors.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Active [`SymbolInterner`].
/// * `syms` - `(p_sym, c5_sym, zn_sym, sv_sym, bad_flt)` symbol tuple.
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering or expected error checks fail.
fn exercise_standard_decimal_m11_m12_and_storage(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &SymbolInterner,
    syms: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
) -> Result<()> {
    let (p_sym, c5_sym, zn_sym, sv_sym, bad_flt) = syms;
    let d4 = DigitCount::try_new(4)?;
    let sc2 = ScaleFactor::try_new(2)?;
    let c5_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: d4,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let scaled_bv_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: d4,
        scale: sc2,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let zn_ty = HirType::ZonedDecimal {
        digits: d4,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let u8_zero = HirType::Utf8Chars {
        max_chars: 0,
        byte_len: 4,
    };
    let u8_huge = HirType::Utf8Chars {
        max_chars: u32::MAX,
        byte_len: 16,
    };
    let mut bv_item = mk_item(2, Some(sv_sym), 0, 4, scaled_bv_ty, sp);
    bv_item.section = HirStorageSection::Linkage;
    let items = vec![
        mk_item(0, Some(c5_sym), 0, 4, c5_ty.clone(), sp),
        mk_item(1, Some(zn_sym), 4, 4, zn_ty.clone(), sp),
        bv_item,
        mk_item(3, None, 8, 4, u8_zero.clone(), sp),
        mk_item(4, None, 12, 16, u8_huge.clone(), sp),
    ];
    let c5_e = HirExpr::Place(mk_place(0, 0, c5_ty, sp));
    let zn_e = HirExpr::Place(mk_place(1, 4, zn_ty.clone(), sp));
    let mut stmts = Vec::new();
    for (op, expr) in [(HirRelOp::Eq, c5_e), (HirRelOp::Lt, zn_e)] {
        stmts.push(HirStmt::If {
            cond: HirCondition::Compare {
                op,
                lhs: expr.clone(),
                rhs: expr,
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        });
    }
    stmts.push(HirStmt::Display {
        operands: vec![
            mk_upper_case_call(mk_place(3, 8, u8_zero, sp), p_sym, sp),
            mk_upper_case_call(mk_place(4, 12, u8_huge, sp), p_sym, sp),
        ],
        device: HirDisplayDevice::Stdout,
        advancing: HirAdvancing::NoAdvancing,
        span: sp,
    });
    let mut prog = mk_prog(0, p_sym, items, stmts, sp);
    prog.arithmetic_mode = HirArithmeticMode::StandardDecimal;
    prog.using_params.push(HirUsingParam {
        item: DataItemId::new(2),
        mode: HirPassingMode::ByValue,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::Fixed,
        source: HirParamSource::Using,
        span: sp,
    });
    let hir = mk_hir_mod(vec![prog.clone()], Vec::new(), PointerByteWidth::Bytes8);
    let _cm = lower_hir_to_cobol_mlir(ctx, &hir, sm, interner)?;
    exercise_storage_init_errors_and_comm_cd_redefines(
        &mut prog,
        zn_ty,
        (p_sym, bad_flt),
        sm,
        interner,
        sp,
    )
}

/// Exercises `storage_init.rs` unresolved external symbol, `> 64 KiB` `.bss` errors, and `comm_cds` `REDEFINES`.
///
/// # Arguments
///
/// * `prog` - Scratch [`HirProgram`] updated with `comm_cds` overlay items.
/// * `zn_ty` - Zoned decimal [`HirType`].
/// * `syms` - `(p_sym, bad_flt)` symbol tuple.
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Active [`SymbolInterner`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns [`CoblangError`] if expected storage-plan errors or `CD` overlay lowering fail.
fn exercise_storage_init_errors_and_comm_cd_redefines(
    prog: &mut HirProgram,
    zn_ty: HirType,
    syms: (SymbolId, SymbolId),
    sm: &SourceMap,
    interner: &SymbolInterner,
    sp: SourceSpan,
) -> Result<()> {
    let (p_sym, bad_flt) = syms;
    let mut ext_it = mk_item(0, None, 0, 4, zn_ty, sp);
    ext_it.section = HirStorageSection::ExternalWorkingStorage {
        external_name: SymbolId::new(99_999),
        case_mode: HirExternalCaseMode::CanonicalUpper,
    };
    let p_ext = mk_prog(0, p_sym, vec![ext_it.clone()], Vec::new(), sp);
    check(
        build_program_storage_plan(&p_ext, "P", sm, interner).is_err(),
        "ext err",
    )?;
    for sec in [
        HirStorageSection::WorkingStorage,
        HirStorageSection::BasedStorage,
    ] {
        let mut big = ext_it.clone();
        big.section = sec;
        big.total_byte_size = 70_000;
        big.initial_value = Some(HirConstValue::Float(bad_flt));
        let p_big = mk_prog(0, p_sym, vec![big], Vec::new(), sp);
        check(
            build_program_storage_plan(&p_big, "P", sm, interner).is_err(),
            "big bss err",
        )?;
    }
    let cd_base = mk_item(
        0,
        None,
        0,
        12,
        HirType::Alphanumeric {
            byte_len: 12,
            justified: JustifiedSpec::Left,
        },
        sp,
    );
    let mut cd_ov = mk_item(1, None, 0, 12, cd_base.ty.clone(), sp);
    cd_ov.redefines = Some(DataItemId::new(0));
    cd_ov.initial_value = Some(HirConstValue::Bytes(b"QUEUE".to_vec()));
    prog.data_items = vec![cd_base, cd_ov];
    prog.comm_cds.push(HirCommCd {
        cd_item: DataItemId::new(0),
        direction: HirCommDirection::Io,
        initial: HirCommInitialMode::Initial,
        dest_occurs: 1,
        span: sp,
    });
    let _plan = build_program_storage_plan(prog, "P", sm, interner)?;
    Ok(())
}

/// Covers all `lower_bit.rs` and `lower_comm.rs` branches, relational operators, and optional clauses.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR or LLVM lowering fails.
#[test]
fn bit_and_comm_full_branch_suite() -> Result<()> {
    let (sm, sp) = mk_source_env()?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("BITCOMM")?;
    let one_sym = interner.intern("1")?;
    let bit_ty = HirType::Bit { bit_len: 8 };
    let alp_ty = HirType::Alphanumeric {
        byte_len: 16,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_item(0, None, 0, 1, bit_ty.clone(), sp),
        mk_item(1, None, 1, 1, bit_ty.clone(), sp),
        mk_item(2, None, 2, 16, alp_ty.clone(), sp),
    ];
    let b0_pl = mk_place(0, 0, bit_ty.clone(), sp);
    let b1_pl = mk_place(1, 1, bit_ty, sp);
    let a_pl = mk_place(2, 2, alp_ty, sp);
    let mut stmts = build_bit_branch_stmts(&b0_pl, &b1_pl, &a_pl, sp);
    append_comm_stmts(&mut stmts, &a_pl, mk_int_expr(one_sym, sp), sp);

    let prog = mk_prog(0, p_sym, items, stmts, sp);
    let hir = mk_hir_mod(vec![prog], Vec::new(), PointerByteWidth::Bytes8);
    let ctx = CobolMlirContext::new();
    let cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _lm = lower_cobol_to_llvm_mlir(&ctx, &cm, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
}

/// Builds `USAGE BIT` `MOVE` and relational comparison statements across all `HirRelOp` arms.
///
/// # Arguments
///
/// * `b0_pl` - Destination 8-bit [`HirPlace`].
/// * `b1_pl` - Secondary 8-bit [`HirPlace`].
/// * `a_pl` - Alphanumeric [`HirPlace`].
/// * `sp` - Source span.
fn build_bit_branch_stmts(
    b0_pl: &HirPlace,
    b1_pl: &HirPlace,
    a_pl: &HirPlace,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let lit_b = HirBitExpr::Literal {
        bits: vec![b'1', b'0', b'1', b'1'],
        span: sp,
    };
    let comb_b = HirBitExpr::Binary {
        op: HirBitBinOp::Or,
        lhs: Box::new(HirBitExpr::Binary {
            op: HirBitBinOp::And,
            lhs: Box::new(lit_b.clone()),
            rhs: Box::new(HirBitExpr::Place(Box::new(a_pl.clone()))),
            span: sp,
        }),
        rhs: Box::new(HirBitExpr::Not {
            operand: Box::new(HirBitExpr::Place(Box::new(b1_pl.clone()))),
            span: sp,
        }),
        span: sp,
    };
    let bit_m20 = HirExpr::M20(Box::new(HirM20Expr::Bit(Box::new(comb_b))));
    let lit_m20 = HirExpr::M20(Box::new(HirM20Expr::Bit(Box::new(lit_b))));
    let self_m20 = HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: sp }));
    let zero_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };

    let mut stmts = Vec::new();
    for src in [bit_m20, zero_e, HirExpr::Place(b1_pl.clone())] {
        stmts.push(HirStmt::Move {
            src,
            dst: b0_pl.clone(),
            span: sp,
        });
    }
    for rhs in [HirExpr::Place(a_pl.clone()), self_m20] {
        stmts.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: lit_m20.clone(),
                rhs,
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        });
    }
    for rel in [
        HirRelOp::Eq,
        HirRelOp::Ne,
        HirRelOp::Lt,
        HirRelOp::Le,
        HirRelOp::Gt,
        HirRelOp::Ge,
    ] {
        stmts.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: rel,
                lhs: HirExpr::Place(b0_pl.clone()),
                rhs: HirExpr::Place(b1_pl.clone()),
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        });
    }
    stmts
}

/// Appends Communications Module (`ENABLE`/`DISABLE`/`SEND`/`RECEIVE`/`PURGE`/`ACCEPT COUNT`) statements to `stmts`.
///
/// # Arguments
///
/// * `stmts` - Destination statement list.
/// * `cd_pl` - `CD` buffer [`HirPlace`].
/// * `one_e` - Integer `1` [`HirExpr`].
/// * `sp` - Source span.
fn append_comm_stmts(stmts: &mut Vec<HirStmt>, cd_pl: &HirPlace, one_e: HirExpr, sp: SourceSpan) {
    let cd = HirCommCd {
        cd_item: cd_pl.item,
        direction: HirCommDirection::Io,
        initial: HirCommInitialMode::Initial,
        dest_occurs: 2,
        span: sp,
    };
    for (action, mode, key) in [
        (
            HirCommToggleAction::Enable,
            HirCommEndpointMode::InputTerminal,
            None,
        ),
        (
            HirCommToggleAction::Disable,
            HirCommEndpointMode::IoTerminal,
            Some(HirExpr::Place(cd_pl.clone())),
        ),
    ] {
        stmts.push(HirStmt::Comm(Box::new(HirCommStmt::EnableDisable {
            action,
            mode,
            cd,
            cd_place: cd_pl.clone(),
            key,
            span: sp,
        })));
    }
    for (from, indicator, adv) in [
        (None, HirCommSendIndicator::None, Some(one_e.clone())),
        (
            Some(HirExpr::Place(cd_pl.clone())),
            HirCommSendIndicator::Egi,
            None,
        ),
        (None, HirCommSendIndicator::Dynamic(one_e), None),
    ] {
        stmts.push(HirStmt::Comm(Box::new(HirCommStmt::Send {
            cd,
            cd_place: cd_pl.clone(),
            from,
            indicator,
            advancing_lines: adv,
            span: sp,
        })));
    }
    stmts.push(HirStmt::Comm(Box::new(HirCommStmt::Receive {
        cd,
        cd_place: cd_pl.clone(),
        unit: HirCommReceiveUnit::Segment,
        into: cd_pl.clone(),
        no_data: Vec::new(),
        with_data: vec![HirStmt::Comm(Box::new(HirCommStmt::Purge {
            cd,
            cd_place: cd_pl.clone(),
            span: sp,
        }))],
        span: sp,
    })));
    stmts.push(HirStmt::Comm(Box::new(HirCommStmt::AcceptCount {
        cd,
        cd_place: cd_pl.clone(),
        span: sp,
    })));
}

/// Covers all `lower_cobol2014.rs` dynamic-capacity table branches across little and big endianness.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR lowering fails on either endianness.
#[test]
fn cobol2014_dyntbl_all_branches_suite() -> Result<()> {
    let (sm, sp) = mk_source_env()?;
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("DYN14")?;
    let one_sym = interner.intern("1")?;
    let one_e = mk_int_expr(one_sym, sp);

    let grp8 = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let alp2 = HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    };
    let cap_i64 = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dim_dyn = HirOccursDim {
        min: 0,
        max: 4,
        element_byte_stride: 8,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let dim_fix = HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 2,
        ..dim_dyn.clone()
    };

    let items = build_cobol2014_test_items(&grp8, &alp2, &cap_i64, &[dim_dyn, dim_fix], sp);
    let stmts = build_cobol2014_test_stmts(&grp8, &alp2, &one_e, sp);

    let ctx = CobolMlirContext::new();
    for end in [TargetEndianness::Little, TargetEndianness::Big] {
        let mut prog = mk_prog(0, p_sym, items.clone(), stmts.clone(), sp);
        prog.formatting.target_endianness = end;
        let mut hir = mk_hir_mod(vec![prog], Vec::new(), PointerByteWidth::Bytes8);
        hir.0.target_endianness = end;
        let _cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    }
    Ok(())
}

/// Builds the 10 [`HirDataItem`]s exercising every `UnitCobol2014Plan::from_program` hierarchy branch.
///
/// # Arguments
///
/// * `grp8` - 8-byte group [`HirType`].
/// * `alp2` - 2-byte alphanumeric [`HirType`].
/// * `cap_i64` - 8-byte native `BinaryInt` `CAPACITY` [`HirType`].
/// * `dims` - `[dynamic_dim, fixed_inner_dim]` slice.
/// * `sp` - Source span.
fn build_cobol2014_test_items(
    grp8: &HirType,
    alp2: &HirType,
    cap_i64: &HirType,
    dims: &[HirOccursDim],
    sp: SourceSpan,
) -> Vec<HirDataItem> {
    let mut wrap_grp = mk_item(0, None, 0, 8, grp8.clone(), sp);
    wrap_grp.children = vec![DataItemId::new(1)];
    let mut dyn_tbl = mk_item(1, None, 0, 8, grp8.clone(), sp);
    dyn_tbl.level = LevelNumber::Hierarchy(5);
    dyn_tbl.parent = Some(DataItemId::new(0));
    dyn_tbl.children = vec![DataItemId::new(2)];
    dyn_tbl.dimensions = dims.to_vec();
    let mut sub_fld = mk_item(2, None, 4, 2, alp2.clone(), sp);
    sub_fld.level = LevelNumber::Hierarchy(10);
    sub_fld.parent = Some(DataItemId::new(1));
    sub_fld.dimensions = dims.to_vec();
    let cap_item = mk_item(3, None, 0, 8, cap_i64.clone(), sp);
    let top_tbl = mk_item(4, None, 0, 4, alp2.clone(), sp);
    let mut bad_par_tbl = mk_item(5, None, 0, 4, alp2.clone(), sp);
    bad_par_tbl.parent = Some(DataItemId::new(999));
    let mut multi_grp = mk_item(6, None, 0, 8, grp8.clone(), sp);
    multi_grp.children = vec![DataItemId::new(7), DataItemId::new(8)];
    let mut child_a = mk_item(7, None, 0, 4, alp2.clone(), sp);
    child_a.parent = Some(DataItemId::new(6));
    let mut off_grp = mk_item(8, None, 0, 8, grp8.clone(), sp);
    off_grp.children = vec![DataItemId::new(9)];
    let mut off_tbl = mk_item(9, None, 4, 4, alp2.clone(), sp);
    off_tbl.parent = Some(DataItemId::new(8));
    vec![
        wrap_grp,
        dyn_tbl,
        sub_fld,
        cap_item,
        top_tbl,
        bad_par_tbl,
        multi_grp,
        child_a,
        off_grp,
        off_tbl,
    ]
}

/// Builds the statements exercising every `lower_cobol2014.rs` statement and place-view branch.
///
/// # Arguments
///
/// * `grp8` - 8-byte group [`HirType`].
/// * `alp2` - 2-byte alphanumeric [`HirType`].
/// * `one_e` - Integer `1` [`HirExpr`].
/// * `sp` - Source span.
fn build_cobol2014_test_stmts(
    grp8: &HirType,
    alp2: &HirType,
    one_e: &HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let mk_init = |tid: u32, cid: u32| {
        HirStmt::M20(Box::new(HirM20Stmt::DynTableInit(Box::new(
            HirDynamicTableSpec {
                table_item: DataItemId::new(tid),
                dim_index: 0,
                capacity_item: DataItemId::new(cid),
                elem_byte_len: 8,
                min_from: 0,
                max_to: 16,
                init_prototype_bytes: vec![b' '; 8],
                span: sp,
            },
        ))))
    };
    let rm = Some(HirRefMod {
        offset: Box::new(one_e.clone()),
        length: Some(Box::new(one_e.clone())),
    });
    let mut sub_2d_rm = mk_place(2, 4, alp2.clone(), sp);
    sub_2d_rm.subscripts = vec![(one_e.clone(), 8), (one_e.clone(), 2)];
    sub_2d_rm.refmod.clone_from(&rm);
    let sub_unsub = mk_place(2, 4, alp2.clone(), sp);
    let mut whole_rm = mk_place(0, 0, grp8.clone(), sp);
    whole_rm.refmod = rm;
    let whole_dst = mk_place(0, 0, grp8.clone(), sp);

    vec![
        mk_init(1, 3),
        mk_init(4, 999),
        mk_init(5, 999),
        mk_init(7, 999),
        mk_init(9, 999),
        mk_init(998, 999),
        HirStmt::M20(Box::new(HirM20Stmt::DynTableResize(Box::new(
            HirDynTableResizeStmt {
                table_item: DataItemId::new(1),
                mode: HirDynTableResizeMode::StepUp,
                operand: one_e.clone(),
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::DynTableResize(Box::new(
            HirDynTableResizeStmt {
                table_item: DataItemId::new(777),
                mode: HirDynTableResizeMode::Absolute,
                operand: one_e.clone(),
                span: sp,
            },
        )))),
        HirStmt::Free {
            targets: vec![
                HirFreeTarget::DynamicTable(DataItemId::new(1)),
                HirFreeTarget::DynamicTable(DataItemId::new(777)),
            ],
            span: sp,
        },
        HirStmt::Display {
            operands: vec![
                HirExpr::Place(sub_2d_rm),
                HirExpr::Place(sub_unsub),
                HirExpr::Place(whole_rm),
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::NoAdvancing,
            span: sp,
        },
        HirStmt::Move {
            src: HirExpr::Const {
                value: HirConstValue::Bytes(b"ABCD".to_vec()),
                span: sp,
            },
            dst: whole_dst,
            span: sp,
        },
    ]
}

/// Covers all `lower_cobol2023.rs` transaction, `ASYNC`, `WAIT`, and `MCS` paths plus M20 OO edges.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR or LLVM lowering fails.
#[test]
fn cobol2023_tx_async_mcs_and_m20_suite() -> Result<()> {
    let (sm, sp) = mk_source_env()?;
    let mut interner = SymbolInterner::new();
    let out_sym = interner.intern("OUTERP")?;
    let hid_sym = interner.intern("HIDSUB")?;
    let peer_sym = interner.intern("PEERP")?;
    let ec_sym = interner.intern("ECPEER")?;
    let two_sym = interner.intern("2")?;
    let bad_flt = interner.intern("BAD_OO_FLT")?;
    let two_e = mk_int_expr(two_sym, sp);

    let progs = build_cobol2023_unit_programs((out_sym, hid_sym, peer_sym, ec_sym), &two_e, sp);

    let ctx = CobolMlirContext::new();
    for pw in [PointerByteWidth::Bytes8, PointerByteWidth::Bytes4] {
        let hir = mk_hir_mod(progs.clone(), Vec::new(), pw);
        let cm = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
        if pw == PointerByteWidth::Bytes8 {
            let _lm = lower_cobol_to_llvm_mlir(
                &ctx,
                &cm,
                OptimizationLevel::O0,
                MainEntryMode::OmitMain,
            )?;
        }
    }

    exercise_oo_class_template_error_in_test(&ctx, &sm, &mut interner, out_sym, bad_flt, sp)
}

/// Builds the `[OUTERP, PEERP, ECPEER]` program units covering COBOL 2023 `ASYNC`, `WAIT`, and `MCS`.
///
/// # Arguments
///
/// * `syms` - `(out_sym, hid_sym, peer_sym, ec_sym)` program symbol tuple.
/// * `two_e` - Integer `2` [`HirExpr`].
/// * `sp` - Source span.
fn build_cobol2023_unit_programs(
    syms: (SymbolId, SymbolId, SymbolId, SymbolId),
    two_e: &HirExpr,
    sp: SourceSpan,
) -> Vec<HirProgram> {
    let (out_sym, hid_sym, peer_sym, ec_sym) = syms;
    let alp8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let h_ty = HirType::Pointer;
    let items = vec![
        mk_item(0, None, 0, 8, alp8.clone(), sp),
        mk_item(1, None, 8, 8, h_ty.clone(), sp),
    ];
    let ws_pl = mk_place(0, 0, alp8, sp);
    let h_pl = mk_place(1, 8, h_ty, sp);

    let hidden_sub = mk_prog(1, hid_sym, Vec::new(), Vec::new(), sp);
    let nop_disp = HirStmt::Display {
        operands: vec![HirExpr::Place(ws_pl.clone())],
        device: HirDisplayDevice::Stdout,
        advancing: HirAdvancing::NoAdvancing,
        span: sp,
    };
    let static_async = HirStmt::M20(Box::new(HirM20Stmt::AsyncCall(Box::new(
        HirAsyncCallStmt {
            call: Box::new(HirCallSpec {
                callee: HirExpr::Const {
                    value: HirConstValue::Bytes(b"HIDSUB".to_vec()),
                    span: sp,
                },
                args: Vec::new(),
                returning: HirCallReturning::Omitted,
                on_exception: Vec::new(),
                not_on_exception: vec![nop_disp.clone()],
                span: sp,
            }),
            binding: HirAsyncBinding::Detached,
            span: sp,
        },
    ))));
    let mut outer_prog = mk_prog(0, out_sym, items.clone(), vec![static_async], sp);
    outer_prog.nested.push(hidden_sub);

    let peer_stmts = build_cobol2023_peer_stmts(&ws_pl, &h_pl, two_e, &nop_disp, sp);
    let peer_prog = mk_prog(2, peer_sym, items.clone(), peer_stmts, sp);

    let dyn_async = HirStmt::M20(Box::new(HirM20Stmt::AsyncCall(Box::new(
        HirAsyncCallStmt {
            call: Box::new(HirCallSpec {
                callee: HirExpr::Place(ws_pl),
                args: Vec::new(),
                returning: HirCallReturning::Omitted,
                on_exception: vec![nop_disp.clone()],
                not_on_exception: vec![nop_disp],
                span: sp,
            }),
            binding: HirAsyncBinding::Handle(h_pl),
            span: sp,
        },
    ))));
    let ec_stmts = vec![
        HirStmt::CheckException(HirCheckExceptionStmt {
            location_sym: ec_sym,
            statement_sym: ec_sym,
            span: sp,
        }),
        dyn_async,
    ];
    let ec_prog = mk_prog(3, ec_sym, items, ec_stmts, sp);
    vec![outer_prog, peer_prog, ec_prog]
}

/// Builds the full COBOL 2023 transaction, `ASYNC`, `WAIT`, and `MCS` statement list for `PEERP`.
///
/// # Arguments
///
/// * `ws_pl` - Working-Storage [`HirPlace`].
/// * `h_pl` - `ASYNC-HANDLE` [`HirPlace`].
/// * `two_e` - Integer `2` [`HirExpr`].
/// * `nop_disp` - Handler [`HirStmt`].
/// * `sp` - Source span.
fn build_cobol2023_peer_stmts(
    ws_pl: &HirPlace,
    h_pl: &HirPlace,
    two_e: &HirExpr,
    nop_disp: &HirStmt,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let handlers = [nop_disp.clone()];
    let mut out = vec![
        HirStmt::M20(Box::new(HirM20Stmt::TxEnrollScope(Box::new(
            HirTxEnrollScopeStmt {
                file_entries: vec![
                    (String::from("F1"), None),
                    (String::from("F2"), Some(ws_pl.clone())),
                ],
                ws_items: vec![ws_pl.clone()],
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::TxControl(HirTxControlStmt {
            kind: HirTxControlKind::Commit,
            span: sp,
        }))),
        HirStmt::M20(Box::new(HirM20Stmt::TxControl(HirTxControlStmt {
            kind: HirTxControlKind::Rollback,
            span: sp,
        }))),
        HirStmt::M20(Box::new(HirM20Stmt::AsyncPerform(Box::new(
            HirAsyncPerformStmt {
                body: handlers.to_vec(),
                binding: HirAsyncBinding::Detached,
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::AsyncPerform(Box::new(
            HirAsyncPerformStmt {
                body: handlers.to_vec(),
                binding: HirAsyncBinding::Handle(h_pl.clone()),
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::AsyncCall(Box::new(
            HirAsyncCallStmt {
                call: Box::new(HirCallSpec {
                    callee: HirExpr::Const {
                        value: HirConstValue::Bytes(b"HIDSUB".to_vec()),
                        span: sp,
                    },
                    args: Vec::new(),
                    returning: HirCallReturning::Omitted,
                    on_exception: handlers.to_vec(),
                    not_on_exception: handlers.to_vec(),
                    span: sp,
                }),
                binding: HirAsyncBinding::Handle(h_pl.clone()),
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::AsyncCall(Box::new(
            HirAsyncCallStmt {
                call: Box::new(HirCallSpec {
                    callee: HirExpr::Place(ws_pl.clone()),
                    args: Vec::new(),
                    returning: HirCallReturning::Omitted,
                    on_exception: handlers.to_vec(),
                    not_on_exception: handlers.to_vec(),
                    span: sp,
                }),
                binding: HirAsyncBinding::Detached,
                span: sp,
            },
        )))),
    ];
    append_cobol2023_wait_and_mcs_stmts(&mut out, ws_pl, h_pl, two_e, &handlers, sp);
    out
}

/// Appends `WAIT FOR` and `MCS` (`SEND` / `RECEIVE`) statements to `out`.
///
/// # Arguments
///
/// * `out` - Destination statement vector.
/// * `ws_pl` - Working-Storage [`HirPlace`].
/// * `h_pl` - `ASYNC-HANDLE` [`HirPlace`].
/// * `two_e` - Integer `2` [`HirExpr`].
/// * `handlers` - Exception handler slice.
/// * `sp` - Source span.
fn append_cobol2023_wait_and_mcs_stmts(
    out: &mut Vec<HirStmt>,
    ws_pl: &HirPlace,
    h_pl: &HirPlace,
    two_e: &HirExpr,
    handlers: &[HirStmt],
    sp: SourceSpan,
) {
    out.extend([
        HirStmt::M20(Box::new(HirM20Stmt::AsyncWait(Box::new(
            HirAsyncWaitStmt {
                handles: vec![h_pl.clone()],
                count_into: Some(ws_pl.clone()),
                completed_into: Some(ws_pl.clone()),
                on_exception: handlers.to_vec(),
                not_on_exception: handlers.to_vec(),
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::McsSend(Box::new(HirMcsSendStmt {
            destination: None,
            source: HirExpr::Place(ws_pl.clone()),
            conversation: None,
            conv_action: HirMcsConvAction::Keeping,
            wait_mode: HirMcsWaitMode::WaitSeconds(two_e.clone()),
            on_exception: handlers.to_vec(),
            not_on_exception: handlers.to_vec(),
            span: sp,
        })))),
        HirStmt::M20(Box::new(HirM20Stmt::McsReceive(Box::new(
            HirMcsReceiveStmt {
                source: None,
                destination: ws_pl.clone(),
                conversation: Some(ws_pl.clone()),
                conv_action: HirMcsConvAction::Ending,
                wait_mode: HirMcsWaitMode::WaitDefault,
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: sp,
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::McsReceive(Box::new(
            HirMcsReceiveStmt {
                source: Some(HirExpr::Place(ws_pl.clone())),
                destination: ws_pl.clone(),
                conversation: None,
                conv_action: HirMcsConvAction::None,
                wait_mode: HirMcsWaitMode::WaitSeconds(two_e.clone()),
                on_exception: handlers.to_vec(),
                not_on_exception: handlers.to_vec(),
                span: sp,
            },
        )))),
    ]);
}

/// Covers OO template `VALUE` error propagation and M20 special-register lowering in `--test`.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Mutable [`SymbolInterner`].
/// * `cls_sym` - Class [`SymbolId`].
/// * `bad_flt` - Invalid float literal [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns [`CoblangError`] if expected OO error or special-register lowering fails.
fn exercise_oo_class_template_error_in_test(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &mut SymbolInterner,
    cls_sym: SymbolId,
    bad_flt: SymbolId,
    sp: SourceSpan,
) -> Result<()> {
    let tmpl_sym = interner.intern("__OO_INSTANCE_TEMPLATE")?;
    let eo_sym = interner.intern("EXCEPTION-OBJECT")?;
    let mcs_sym = interner.intern("MCS-STATUS")?;
    let one_sym = interner.intern("1")?;
    let mut bad_tmpl = mk_item(
        0,
        Some(tmpl_sym),
        0,
        1,
        HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    bad_tmpl.initial_value = Some(HirConstValue::Float(bad_flt));
    let bad_cls = HirClass {
        name: cls_sym,
        inherits: Vec::new(),
        methods: Vec::new(),
        oo_spec: Some(HirOoClassSpec {
            external_name: String::from("BADCLS"),
            parent_externals: Vec::new(),
            instance_byte_size: 8,
            instance_template_items: vec![bad_tmpl],
            method_specs: Vec::new(),
        }),
        span: sp,
    };
    let bad_mod = mk_hir_mod(Vec::new(), vec![bad_cls], PointerByteWidth::Bytes8);
    check(
        lower_hir_to_cobol_mlir(ctx, &bad_mod, sm, interner).is_err(),
        "bad oo template err",
    )?;
    exercise_m20_intrinsics_and_inline_invoke_in_test(
        ctx,
        sm,
        interner,
        (cls_sym, eo_sym, mcs_sym, one_sym),
        sp,
    )
}

/// Exercises M20 special registers, `LENGTH`/`BYTE-LENGTH`, and `OoInlineInvoke` across pointer widths.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Active [`SymbolInterner`].
/// * `syms` - `(cls_sym, eo_sym, mcs_sym, one_sym)` symbol tuple.
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR lowering fails.
fn exercise_m20_intrinsics_and_inline_invoke_in_test(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &SymbolInterner,
    syms: (SymbolId, SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
) -> Result<()> {
    let (cls_sym, eo_sym, mcs_sym, one_sym) = syms;
    let alp4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let u8_ty = HirType::Utf8Chars {
        max_chars: 4,
        byte_len: 16,
    };
    let nat_ty = HirType::National {
        char_len: 2,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_item(0, Some(eo_sym), 0, 4, alp4.clone(), sp),
        mk_item(1, Some(mcs_sym), 4, 4, alp4.clone(), sp),
        mk_item(2, None, 8, 16, u8_ty.clone(), sp),
        mk_item(3, None, 24, 4, nat_ty.clone(), sp),
    ];
    let eo_pl = mk_place(0, 0, alp4.clone(), sp);
    let mcs_pl = mk_place(1, 4, alp4.clone(), sp);
    let u8_pl = mk_place(2, 8, u8_ty.clone(), sp);
    let mut u8_rm = mk_place(2, 8, u8_ty, sp);
    u8_rm.refmod = Some(HirRefMod {
        offset: Box::new(mk_int_expr(one_sym, sp)),
        length: None,
    });
    let nat_pl = mk_place(3, 24, nat_ty, sp);
    let bit_e = HirExpr::M20(Box::new(HirM20Expr::Bit(Box::new(HirBitExpr::Literal {
        bits: vec![b'1'],
        span: sp,
    }))));
    let inv_e = build_m20_inline_invoke_expr(&bit_e, &eo_pl, one_sym, sp);
    let mut stmts = vec![
        HirStmt::Display {
            operands: vec![
                HirExpr::Place(eo_pl.clone()),
                HirExpr::Place(mcs_pl),
                bit_e.clone(),
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::NoAdvancing,
            span: sp,
        },
        HirStmt::AssignArith {
            expr: bit_e,
            targets: vec![(eo_pl.clone(), HirRounding::Truncate)],
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::M20(Box::new(HirM20Stmt::OoSetRef(Box::new((
            eo_pl.clone(),
            inv_e,
            sp,
        ))))),
    ];
    append_m20_length_intrinsic_stmts(
        &mut stmts,
        &[u8_pl, u8_rm, nat_pl],
        &eo_pl,
        &alp4,
        cls_sym,
        sp,
    );
    for pw in [PointerByteWidth::Bytes8, PointerByteWidth::Bytes4] {
        let m20_mod = mk_hir_mod(
            vec![mk_prog(0, cls_sym, items.clone(), stmts.clone(), sp)],
            Vec::new(),
            pw,
        );
        let _cm = lower_hir_to_cobol_mlir(ctx, &m20_mod, sm, interner)?;
    }
    Ok(())
}

/// Appends `LENGTH` and `BYTE-LENGTH` intrinsic assignment statements to `stmts`.
///
/// # Arguments
///
/// * `stmts` - Destination statement vector.
/// * `places` - `[u8_pl, u8_rm, nat_pl]` storage places.
/// * `eo_pl` - Target [`HirPlace`].
/// * `ret_ty` - Return [`HirType`].
/// * `loc_sym` - Exception location [`SymbolId`].
/// * `sp` - Source span.
fn append_m20_length_intrinsic_stmts(
    stmts: &mut Vec<HirStmt>,
    places: &[HirPlace; 3],
    eo_pl: &HirPlace,
    ret_ty: &HirType,
    loc_sym: SymbolId,
    sp: SourceSpan,
) {
    let [u8_pl, u8_rm, nat_pl] = places;
    for (id, pl) in [
        (IntrinsicId::Length, u8_pl.clone()),
        (IntrinsicId::Length, u8_rm.clone()),
        (IntrinsicId::Length, nat_pl.clone()),
        (IntrinsicId::Length, eo_pl.clone()),
        (IntrinsicId::ByteLength, u8_pl.clone()),
    ] {
        stmts.push(HirStmt::AssignArith {
            expr: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: HirM12Callee::Intrinsic {
                    abi_code: id.to_abi_code(),
                },
                args: vec![HirM12Arg::RawStoragePlace(pl)],
                refmod: None,
                return_ty: ret_ty.clone(),
                location_sym: loc_sym,
                span: sp,
            })),
            targets: vec![(eo_pl.clone(), HirRounding::Truncate)],
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        });
    }
}

/// Builds an `OoInlineInvoke` expression exercising `BY CONTENT` (`Place` & `Bytes`) and `BY VALUE` args.
///
/// # Arguments
///
/// * `bit_e` - Receiver [`HirExpr`].
/// * `eo_pl` - Argument [`HirPlace`].
/// * `one_sym` - Integer `1` [`SymbolId`].
/// * `sp` - Source span.
fn build_m20_inline_invoke_expr(
    bit_e: &HirExpr,
    eo_pl: &HirPlace,
    one_sym: SymbolId,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::M20(Box::new(HirM20Expr::OoInlineInvoke(Box::new(
        HirOoInlineInvokeExpr {
            receiver: HirOoReceiver::ObjectExpr(bit_e.clone()),
            method_name: HirExpr::Const {
                value: HirConstValue::Bytes(b"M".to_vec()),
                span: sp,
            },
            args: vec![
                HirCallArg::ByContent(HirExpr::Place(eo_pl.clone())),
                HirCallArg::ByContent(HirExpr::Const {
                    value: HirConstValue::Bytes(b"X".to_vec()),
                    span: sp,
                }),
                HirCallArg::ByValue(mk_int_expr(one_sym, sp)),
            ],
            return_ty: HirType::ObjectRef { class_sym: None },
            span: sp,
        },
    ))))
}
