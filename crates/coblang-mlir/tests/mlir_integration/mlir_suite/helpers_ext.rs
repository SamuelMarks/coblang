//! Shared test helper functions `helpers_ext` for `mlir_suite`.

use super::*;

/// Asserts `FileSection` / `ExternalWorkingStorage` / `Linkage` / `BasedStorage` / `HasDynamicOdo` lowering outcomes.
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `sm` - Populated `SourceMap`.
/// * `interner` - Symbol interner.
/// * `base_prog` - Template `HirProgram`.
/// * `base_item` - Template `HirDataItem`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn assert_synthetic_sections(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &SymbolInterner,
    base_prog: &coblang_hir::HirProgram,
    base_item: &coblang_hir::HirDataItem,
) {
    for (sec, expect_ok) in [
        (
            coblang_hir::HirStorageSection::FileSection(coblang_common::FileConnectorId::new(0)),
            true,
        ),
        (
            coblang_hir::HirStorageSection::ExternalWorkingStorage {
                external_name: base_prog.name,
                case_mode: coblang_hir::HirExternalCaseMode::CanonicalUpper,
            },
            true,
        ),
        (
            coblang_hir::HirStorageSection::ExternalWorkingStorage {
                external_name: base_prog.name,
                case_mode: coblang_hir::HirExternalCaseMode::ExactAlias,
            },
            true,
        ),
        (
            coblang_hir::HirStorageSection::InheritedGlobal {
                owner_unit: base_prog.id,
                owner_root: base_item.id,
            },
            true,
        ),
        (coblang_hir::HirStorageSection::Linkage, true),
        (coblang_hir::HirStorageSection::BasedStorage, true),
    ] {
        let mut p = base_prog.clone();
        p.data_items = vec![coblang_hir::HirDataItem {
            section: sec,
            ..base_item.clone()
        }];
        assert_eq!(
            lower_hir_to_cobol_mlir(ctx, &single_prog_mod(p), sm, interner).is_ok(),
            expect_ok
        );
    }
    let mut odo_item = base_item.clone();
    odo_item.ty = coblang_hir::HirType::Group {
        static_byte_len: 4,
        odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
    };
    let mut p_odo = base_prog.clone();
    p_odo.data_items = vec![odo_item];
    assert!(lower_hir_to_cobol_mlir(ctx, &single_prog_mod(p_odo), sm, interner).is_ok());
}

/// Exercises remaining synthetic `HirPlace` / `HighLevelOp` error branches in `lower_from_hir.rs`.
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `sm` - Populated `SourceMap`.
/// * `interner` - Symbol interner.
/// * `base_prog` - Template `HirProgram`.
/// * `spans` - Tuple `(ok_span, bad_span)`.
///
/// # Errors
///
/// Propagates [`CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn synthetic_hir_place_and_verb_edges(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &mut SymbolInterner,
    base_prog: &coblang_hir::HirProgram,
    spans: (SourceSpan, SourceSpan),
) -> Result<()> {
    use coblang_common::{DataItemId, ScaleFactor};
    use coblang_hir::{
        ExceptionCheckMask, HirAdvancing, HirConstValue, HirDecimalSign, HirDisplayDevice, HirExpr,
        HirPlace, HirRounding, HirStmt, HirType,
    };

    let (ok_span, bad_span) = spans;
    let zero_sym = interner.intern("0")?;
    let trim_sym = interner.intern("TRIM")?;
    let zero_expr = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: zero_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: ok_span,
    };
    let unknown_place = HirPlace {
        item: DataItemId::new(99),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Pointer,
        check_mask: ExceptionCheckMask::default(),
        span: ok_span,
    };
    let sub_place = HirPlace {
        subscripts: vec![(zero_expr.clone(), 1)],
        span: bad_span,
        ..unknown_place.clone()
    };

    let mut stmts = vec![
        HirStmt::Move {
            src: zero_expr.clone(),
            dst: sub_place,
            span: ok_span,
        },
        HirStmt::Move {
            src: zero_expr.clone(),
            dst: unknown_place.clone(),
            span: ok_span,
        },
        HirStmt::Initialize {
            targets: vec![unknown_place.clone()],
            filler: coblang_hir::HirInitFiller::ExcludeFiller,
            value_mode: coblang_hir::HirInitValueMode::DefaultCategory,
            replacements: Vec::new(),
            span: ok_span,
        },
        HirStmt::AssignArith {
            targets: vec![(unknown_place.clone(), HirRounding::Truncate)],
            expr: zero_expr,
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: ok_span,
        },
        HirStmt::Display {
            operands: vec![HirExpr::Neg(Box::new(HirExpr::Place(
                unknown_place.clone(),
            )))],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: ok_span,
        },
        HirStmt::Display {
            operands: vec![HirExpr::CallFunction {
                name: trim_sym,
                args: Vec::new(),
                span: ok_span,
            }],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: ok_span,
        },
        HirStmt::Return {
            mode: coblang_hir::HirReturnMode::StopRun,
            code: Some(HirExpr::Place(unknown_place)),
            span: ok_span,
        },
    ];
    for verb in [
        "OPEN", "SORT", "INITIATE", "SEARCH", "INVOKE", "XML", "CANCEL", "SET",
    ] {
        let vs = interner.intern(verb)?;
        stmts.push(HirStmt::HighLevelOp {
            verb: vs,
            span: bad_span,
        });
    }

    for st in stmts {
        let mut p = base_prog.clone();
        p.entry_statements = vec![st];
        assert!(lower_hir_to_cobol_mlir(ctx, &single_prog_mod(p), sm, interner).is_err());
    }
    Ok(())
}

/// Builds an unsigned `HirExpr::Const` decimal literal for `opt_fastpath` unit tests.
///
/// # Arguments
///
/// * `text` - Interned symbol ID.
/// * `scale` - Scale factor.
/// * `sp` - Source span.
pub(super) const fn mk_dec_expr(
    text: coblang_common::SymbolId,
    scale: coblang_common::ScaleFactor,
    sp: SourceSpan,
) -> coblang_hir::HirExpr {
    coblang_hir::HirExpr::Const {
        value: coblang_hir::HirConstValue::Decimal {
            text,
            scale,
            sign: coblang_hir::HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    }
}

/// Compiles a minimal 4-line program and returns `(SourceMap, SymbolInterner, HirProgram)`.
///
/// # Errors
///
/// Propagates [`CoblangError`] if template compilation fails.
pub(super) fn empty_hir_template() -> Result<(SourceMap, SymbolInterner, coblang_hir::HirProgram)> {
    let (sm, interner, hir) = compile_to_hir(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        Dialect::Gnu,
    )?;
    let prog = hir
        .0
        .programs
        .first()
        .cloned()
        .ok_or_else(|| CoblangError::HirLowering {
            construct: coblang_common::HirConstructKind::ProgramUnit,
            location: coblang_common::SourceLocus::synthetic("<test>"),
            message: String::new(),
        })?;
    Ok((sm, interner, prog))
}

/// Exercises defensive guard branches in `cfg_perform.rs` on synthetic `cobol.*` operations.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
///
/// # Errors
///
/// Propagates [`CoblangError`] if synthetic module construction, verification, or LLVM lowering fails.
pub(super) fn synthetic_m8_cfg_defensive_branches(ctx: &CobolMlirContext) -> Result<()> {
    use melior::ir::r#type::IntegerType;

    let loc = ctx.unknown_location();
    let i32_ty = IntegerType::new(ctx.raw(), 32).into();
    let m = Module::new(loc);
    for (sym, sz) in [("__rc_top", 4_u32), ("__cobol_pfm_stk_TOP", 1028)] {
        let _ignored = m.body().append_operation(
            CobolStorageOp {
                sym_name: sym,
                storage_kind: StorageKind::Working,
                byte_size: sz,
                alignment: 4,
                init_bytes: &[0, 0, 0, 0],
            }
            .build(ctx, loc)?,
        );
    }

    let top_reg = build_synthetic_top_region(ctx, loc)?;
    let _ignored = m.body().append_operation(
        CobolProgramOp {
            sym_name: String::from("TOP"),
            raw_c_alias: String::new(),
            rc_slot_sym: String::from("__rc_top"),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::NonRecursive,
            entry_convention: EntryConventionMode::Cobol,
            body: top_reg,
        }
        .build(ctx, loc)?,
    );

    append_synthetic_m8_helper_programs(ctx, &m, loc, i32_ty)?;

    let verified = verify_cobol_module(m)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    Ok(())
}

/// Builds the synthetic top-level `cobol.program` body exercising defensive CFG paths.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if any synthetic `cobol.*` operation builder fails.
pub(super) fn build_synthetic_top_region<'c>(
    ctx: &'c CobolMlirContext,
    loc: melior::ir::Location<'c>,
) -> Result<Region<'c>> {
    use coblang_mlir::ops::{
        CobolAlterOp, CobolFlowExitOp, CobolGotoOp, CobolLoopOp, CobolPerformRangeOp,
        CobolSentenceOp, CobolYieldOp,
    };

    let top_reg = Region::new();
    let top_blk = top_reg.append_block(Block::new(&[]));
    let _ignored = top_blk.append_operation(
        CobolGotoOp {
            selector: None,
            targets: &[0],
            alter_slot_sym: "",
        }
        .build(ctx, loc)?,
    );
    let _ignored = top_blk.append_operation(
        CobolAlterOp {
            altered_para: 99,
            new_target: 0,
        }
        .build(ctx, loc)?,
    );
    for ek in ["perform_break", "perform_cycle", "section"] {
        let _ignored = top_blk.append_operation(
            CobolFlowExitOp {
                exit_kind: ek,
                section_end: 0,
            }
            .build(ctx, loc)?,
        );
    }
    let _ignored = top_blk.append_operation(
        CobolLoopOp {
            loop_kind: "after_tier",
            test_pos: "before",
            cond_region: Region::new(),
            body_region: Region::new(),
            step_region: Region::new(),
        }
        .build(ctx, loc)?,
    );
    let cr = Region::new();
    let cb = cr.append_block(Block::new(&[]));
    let _ignored = cb.append_operation(CobolYieldOp { value: None }.build(ctx, loc)?);
    let _ignored = top_blk.append_operation(
        CobolLoopOp {
            loop_kind: "user_perform",
            test_pos: "before",
            cond_region: cr,
            body_region: Region::new(),
            step_region: Region::new(),
        }
        .build(ctx, loc)?,
    );
    let _ignored = top_blk.append_operation(
        CobolSentenceOp {
            body_region: Region::new(),
        }
        .build(ctx, loc)?,
    );
    let _ignored = top_blk.append_operation(
        CobolPerformRangeOp {
            start_proc: u32::MAX,
            end_proc: 0,
        }
        .build(ctx, loc)?,
    );
    let _ignored = top_blk.append_operation(
        CobolGobackOp {
            mode: GobackMode::ExitProgram,
        }
        .build(ctx, loc)?,
    );
    Ok(top_reg)
}

/// Appends synthetic paragraph helper `cobol.program`s (`__cobol_proc_TOP_0`, `__cobol_proc_nounderscore`, `__cobol_proc_TOP_bad`).
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `m` - Target module.
/// * `loc` - Source location.
/// * `i32_ty` - 32-bit integer type.
///
/// # Errors
///
/// Propagates [`CoblangError`] if helper `cobol.program` construction fails.
pub(super) fn append_synthetic_m8_helper_programs<'c>(
    ctx: &'c CobolMlirContext,
    m: &Module<'c>,
    loc: melior::ir::Location<'c>,
    i32_ty: melior::ir::Type<'c>,
) -> Result<()> {
    use coblang_mlir::ops::CobolGotoOp;
    use melior::dialect::arith;
    use melior::ir::attribute::IntegerAttribute;

    let p0_reg = Region::new();
    let p0_blk = p0_reg.append_block(Block::new(&[]));
    let c0_op = p0_blk.append_operation(arith::constant(
        ctx.raw(),
        IntegerAttribute::new(i32_ty, 1).into(),
        loc,
    ));
    if let Ok(sel_v) = c0_op.result(0) {
        let _ignored = p0_blk.append_operation(
            CobolGotoOp {
                selector: Some(sel_v.into()),
                targets: &[],
                alter_slot_sym: "",
            }
            .build(ctx, loc)?,
        );
    }
    let _ignored = p0_blk.append_operation(
        CobolGotoOp {
            selector: None,
            targets: &[],
            alter_slot_sym: "",
        }
        .build(ctx, loc)?,
    );
    let _ignored = p0_blk.append_operation(
        CobolGobackOp {
            mode: GobackMode::ParaFallthrough,
        }
        .build(ctx, loc)?,
    );
    let _ignored = m.body().append_operation(
        CobolProgramOp {
            sym_name: String::from("__cobol_proc_TOP_0"),
            raw_c_alias: String::new(),
            rc_slot_sym: String::from("__rc_top"),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::NonRecursive,
            entry_convention: EntryConventionMode::Cobol,
            body: p0_reg,
        }
        .build(ctx, loc)?,
    );

    for bad_sym in ["__cobol_proc_nounderscore", "__cobol_proc_TOP_bad"] {
        let br = Region::new();
        let bb = br.append_block(Block::new(&[]));
        let _ignored = bb.append_operation(
            CobolGobackOp {
                mode: GobackMode::ExitProgram,
            }
            .build(ctx, loc)?,
        );
        let _ignored = m.body().append_operation(
            CobolProgramOp {
                sym_name: String::from(bad_sym),
                raw_c_alias: String::new(),
                rc_slot_sym: String::from("__rc_top"),
                initial_state: InitialStateMode::Retained,
                recursivity: RecursivityMode::NonRecursive,
                entry_convention: EntryConventionMode::Cobol,
                body: br,
            }
            .build(ctx, loc)?,
        );
    }
    Ok(())
}

/// Exercises all Milestone M11 `CALL` (`BY REFERENCE` / `BY CONTENT` / `BY VALUE` / `OMITTED` /
///
/// `RETURNING` / `ON EXCEPTION`), `PROCEDURE DIVISION USING / CHAINING / RETURNING`, `IS INITIAL`,
/// `LOCAL-STORAGE`, `NUMBER-OF-CALL-PARAMETERS`, `IS OMITTED`, `CANCEL`, `EXIT PROGRAM RETURNING`,
/// and `STOP RUN expr` lowering paths.
///
/// # Arguments
///
/// * `ctx` - Shared `CobolMlirContext`.
///
/// # Errors
///
/// Propagates [`CoblangError`] if M11 compilation, MLIR verification, or LLVM lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn verify_m11_subprogram_call_cancel_chaining_coverage(
    ctx: &CobolMlirContext,
) -> Result<()> {
    let full_m11_src = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. CALLER-MAIN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A     PIC X(4) VALUE 'ABCD'.
01 WS-BIG   PIC X(12) VALUE '0123456789AB'.
01 WS-COMP  PIC S9(4) COMP VALUE 12.
01 WS-NAT   PIC S9(9) COMP-5 VALUE 34.
01 WS-PTR   USAGE POINTER VALUE NULL.
01 WS-PPTR  USAGE PROGRAM-POINTER VALUE NULL.
01 WS-DYN   PIC X(8) VALUE 'EXTMOD'.
01 WS-CH    PIC X(4) VALUE 'INIT'.
01 BS-X     PIC X BASED.
PROCEDURE DIVISION CHAINING WS-CH RETURNING OMITTED.
    DISPLAY NUMBER-OF-CALL-PARAMETERS BS-X.
    CALL 'SUB-INMOD' USING BY REFERENCE WS-A 'RLIT' WS-COMP OMITTED
                           BY CONTENT WS-A 'LIT' NULL 99
                           BY VALUE ADDRESS OF WS-A WS-PTR WS-NAT WS-A WS-BIG 7
         RETURNING WS-NAT
         NOT ON EXCEPTION DISPLAY WS-NAT
    END-CALL.
    CALL 'SUB-INMOD' RETURNING OMITTED.
    CALL WS-DYN USING WS-A RETURNING WS-NAT
         ON EXCEPTION DISPLAY 'EX'
         NOT ON EXCEPTION DISPLAY 'OK'
    END-CALL.
    CALL WS-PPTR RETURNING NOTHING.
    CALL 'EXT2' RETURNING WS-NAT
         NOT ON EXCEPTION DISPLAY 'N'
    END-CALL.
    CALL 'EXT3' RETURNING WS-NAT.
    CANCEL 'SUB-INMOD' WS-DYN.
    STOP RUN 33.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-INMOD IS INITIAL.
DATA DIVISION.
LOCAL-STORAGE SECTION.
01 LS-TMP   PIC X(2) VALUE 'XY'.
LINKAGE SECTION.
01 LK-REF   PIC X(4).
01 LK-RLIT  PIC X(4).
01 LK-BE    PIC S9(4) COMP.
01 LK-OPT   PIC X(2).
01 LK-CNT1  PIC X(4).
01 LK-CNT2  PIC X(3).
01 LK-CNT3  USAGE POINTER.
01 LK-CNT4  PIC S9(9) COMP-5.
01 LK-VALP  USAGE POINTER.
01 LK-VALQ  USAGE POINTER.
01 LK-VALN  PIC S9(9) COMP-5.
01 LK-VALA  PIC X(4).
01 LK-VALB  PIC X(12).
01 LK-VALBE PIC S9(4) COMP.
PROCEDURE DIVISION USING BY REFERENCE LK-REF LK-RLIT LK-BE OPTIONAL LK-OPT
                         BY CONTENT LK-CNT1 LK-CNT2 LK-CNT3 LK-CNT4
                         BY VALUE LK-VALP LK-VALQ LK-VALN LK-VALA LK-VALB LK-VALBE
                   RETURNING LK-VALN.
    IF LK-OPT IS OMITTED
        DISPLAY LS-TMP LK-REF
    END-IF.
    EXIT PROGRAM RETURNING 5.
END PROGRAM SUB-INMOD.
END PROGRAM CALLER-MAIN.
";
    let (sm, int, hir) = compile_to_hir(full_m11_src, Dialect::Gnu)?;
    let verified = lower_hir_to_cobol_mlir(ctx, &hir, &sm, &int)?;
    let lowered = lower_cobol_to_llvm_mlir(
        ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    assert!(lowered.to_mlir_text().contains("__coblang_cancel_"));
    verify_m11_synthetic_call_and_cancel_guards(ctx, &sm, &int, hir)
}

/// Exercises synthetic HIR error/guard arms on `CANCEL`, `CALL`, ghost `USING`/`RETURNING` IDs,
/// and `CobolCallOp(DynamicLiteral)`.
///
/// # Arguments
///
/// * `ctx` - Shared `CobolMlirContext`.
/// * `sm` - Source map.
/// * `int` - Symbol interner.
/// * `hir` - Base `ResolvedHirModule`.
///
/// # Errors
///
/// Propagates [`CoblangError`] if ghost-parameter HIR lowering fails unexpectedly.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn verify_m11_synthetic_call_and_cancel_guards(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    int: &SymbolInterner,
    hir: ResolvedHirModule,
) -> Result<()> {
    use coblang_common::DataItemId;
    use coblang_hir::{
        ExceptionCheckMask, HirCallArg, HirCallReturning, HirCallSpec, HirExpr,
        HirParamOptionality, HirParamSource, HirPassingMode, HirPlace, HirStmt, HirType,
        HirUsingParam, JustifiedSpec,
    };

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(0),
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let bad_expr = HirExpr::LengthOf(HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::new(0),
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    });
    for bad_stmt in [
        HirStmt::Cancel {
            targets: vec![bad_expr.clone()],
            span: sp,
        },
        HirStmt::Call(Box::new(HirCallSpec {
            callee: bad_expr,
            args: Vec::new(),
            returning: HirCallReturning::ImplicitReturnCode,
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
    ] {
        let mut h = hir.clone();
        if let Some(p) = h.0.programs.first_mut() {
            p.entry_statements.insert(0, bad_stmt);
        }
        assert!(lower_hir_to_cobol_mlir(ctx, &h, sm, int).is_err());
    }

    let mut h_ghost = hir;
    if let Some(p) = h_ghost.0.programs.first_mut() {
        for src_kind in [HirParamSource::Using, HirParamSource::Chaining] {
            p.using_params.push(HirUsingParam {
                source: src_kind,
                mode: HirPassingMode::ByReference,
                optionality: HirParamOptionality::Optional,
                length_mode: coblang_hir::HirParamLengthMode::Fixed,
                item: DataItemId::new(999),
                span: sp,
            });
        }
        p.returning_item = Some(DataItemId::new(999));
        _ = HirCallArg::Omitted;
    }
    assert!(lower_hir_to_cobol_mlir(ctx, &h_ghost, sm, int).is_ok());
    verify_dynamic_literal_call_op_llvm_lowering(ctx)
}

/// Exercises `CobolCallOp(DynamicLiteral)` with a non-empty `callee` in `lower_to_llvm`.
///
/// # Arguments
///
/// * `ctx` - Shared `CobolMlirContext`.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `CobolCallOp` construction, verification, or LLVM lowering fails.
pub(super) fn verify_dynamic_literal_call_op_llvm_lowering(ctx: &CobolMlirContext) -> Result<()> {
    let loc = ctx.unknown_location();
    let dyn_mod = Module::new(loc);
    let _ignored = dyn_mod.body().append_operation(
        CobolStorageOp {
            sym_name: "__rc_dyn",
            storage_kind: StorageKind::Working,
            byte_size: 4,
            alignment: 4,
            init_bytes: &[0; 4],
        }
        .build(ctx, loc)?,
    );
    let body_reg = Region::new();
    let body_blk = body_reg.append_block(Block::new(&[]));
    let _ignored = body_blk.append_operation(
        CobolCallOp {
            dispatch: CallDispatchKind::DynamicLiteral,
            callee: "EXT_TARGET",
            args: &[],
            exception_branches: ExceptionBranches::None,
        }
        .build(ctx, loc)?,
    );
    let _ignored = body_blk.append_operation(
        CobolGobackOp {
            mode: GobackMode::ExitProgram,
        }
        .build(ctx, loc)?,
    );
    let _ignored = dyn_mod.body().append_operation(
        CobolProgramOp {
            sym_name: String::from("__coblang_prog_DYNTEST"),
            raw_c_alias: String::new(),
            rc_slot_sym: String::from("__rc_dyn"),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::NonRecursive,
            entry_convention: EntryConventionMode::Cobol,
            body: body_reg,
        }
        .build(ctx, loc)?,
    );
    let verified_dyn = verify_cobol_module(dyn_mod)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        ctx,
        &verified_dyn,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    Ok(())
}
