//! Targeted HIR-to-MLIR coverage suite closing every remaining function, line, and branch in `lower_from_hir.rs`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, DigitCount, ExpansionId, FileId, LevelNumber,
    OptimizationLevel, ProcedureId, ProgramUnitId, Result, ScaleFactor, ScopeId, SourceSpan,
    SymbolId,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, DynamicOdoPresence,
    ExceptionCheckMask, FloatBinaryWidth, HirAdvancing, HirAltEntrySpec, HirBinOp, HirCondition,
    HirConstValue, HirDataItem, HirDebugCompileMode, HirDecimalSign, HirDisplayDevice,
    HirDisplayStyle, HirDivideRemainderSpec, HirEcDeclarativeRule, HirEnvTargetKind, HirExpr,
    HirFigurative, HirFunction, HirGlobalFlag, HirInitFiller, HirInitValueMode, HirInitialState,
    HirInternalCharset, HirM12Callee, HirM12FunctionCall, HirM13UnitSpec, HirM20Expr, HirModule,
    HirOccursDim, HirOdoSlideMode, HirOoInlineInvokeExpr, HirOoReceiver, HirParagraph,
    HirPerformStyle, HirPlace, HirProcKind, HirProgram, HirProgramFormatting, HirRecursivity,
    HirRefMod, HirRelOp, HirReturnMode, HirRounding, HirScreenSpecialRegs, HirSetTurnStmt,
    HirSignConvention, HirStmt, HirStorageSection, HirTurnMode, HirTurnTarget, HirType,
    JustifiedSpec, NumericSignSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};

/// Builds a synthetic [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
const fn mk_span(fid: FileId) -> SourceSpan {
    SourceSpan::new(fid, ByteOffset::ZERO, ByteLength::new(4), ExpansionId::ROOT)
}

/// Builds a minimal [`HirProgram`] shell.
///
/// # Arguments
///
/// * `name` - Program [`SymbolId`].
/// * `formatting` - [`HirProgramFormatting`] settings.
/// * `data_items` - [`HirDataItem`] vector.
/// * `sp` - Source span.
fn mk_prog(
    name: SymbolId,
    formatting: HirProgramFormatting,
    data_items: Vec<HirDataItem>,
    sp: SourceSpan,
) -> HirProgram {
    HirProgram {
        id: ProgramUnitId::new(0),
        scope: ScopeId::new(0),
        name,
        formatting,
        arithmetic_mode: coblang_hir::HirArithmeticMode::Native,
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
        entry_statements: Vec::new(),
        procedures: Vec::new(),
        fallthrough_limit_pid: None,
        declaratives: Vec::new(),
        nested: Vec::new(),
        span: sp,
    }
}

/// Builds a `WorkingStorage` [`HirDataItem`].
///
/// # Arguments
///
/// * `id_num` - Numeric item ID.
/// * `name` - Optional symbol.
/// * `off` - Byte offset.
/// * `sz` - Byte size.
/// * `ty` - [`HirType`].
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
/// * `id_num` - Target item ID.
/// * `off` - Static byte offset.
/// * `ty` - Effective [`HirType`].
/// * `sp` - Source span.
const fn mk_pl(id_num: u32, off: u32, ty: HirType, sp: SourceSpan) -> HirPlace {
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

/// Builds the synthetic 4-paragraph table covering independent-segment jumps, `PerformRange`
/// resets, and colliding `AltEntry` symbols.
///
/// # Arguments
///
/// * `p_sym` - Primary paragraph and duplicate entry [`SymbolId`].
/// * `e_hyph` - Secondary colliding `ENTRY` [`SymbolId`].
/// * `sp` - Source span.
fn build_segment_alter_procedures(
    p_sym: SymbolId,
    e_hyph: SymbolId,
    sp: SourceSpan,
) -> Vec<HirParagraph> {
    vec![
        HirParagraph {
            id: ProcedureId::new(0),
            name: p_sym,
            kind: HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: ProcedureId::new(0),
            statements: vec![HirStmt::Jump {
                targets: vec![ProcedureId::new(1)],
                depending_on: None,
                span: sp,
            }],
            span: sp,
        },
        HirParagraph {
            id: ProcedureId::new(1),
            name: p_sym,
            kind: HirProcKind::Paragraph,
            segment_priority: 55,
            section_end: ProcedureId::new(1),
            statements: vec![
                HirStmt::PerformRange {
                    start_proc: ProcedureId::new(1),
                    end_proc: ProcedureId::new(1),
                    span: sp,
                },
                HirStmt::PerformRange {
                    start_proc: ProcedureId::new(0),
                    end_proc: ProcedureId::new(0),
                    span: sp,
                },
                HirStmt::Jump {
                    targets: vec![ProcedureId::new(0)],
                    depending_on: None,
                    span: sp,
                },
            ],
            span: sp,
        },
        HirParagraph {
            id: ProcedureId::new(2),
            name: p_sym,
            kind: HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: ProcedureId::new(2),
            statements: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                entry_name: p_sym,
                using_params: Vec::new(),
                span: sp,
            }))],
            span: sp,
        },
        HirParagraph {
            id: ProcedureId::new(3),
            name: p_sym,
            kind: HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: ProcedureId::new(3),
            statements: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                entry_name: e_hyph,
                using_params: Vec::new(),
                span: sp,
            }))],
            span: sp,
        },
    ]
}

/// Covers independent-segment `ALTER`, `PerformRange` debug/segment resets, and colliding `ENTRY`/`UDF` symbols.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_segment_alter_debug_perform_and_symbol_collisions() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("seg.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("dupsym")?;
    let e_hyph = interner.intern("main")?;
    let u_hyph = interner.intern("main")?;

    let mut prog = mk_prog(p_sym, HirProgramFormatting::default(), Vec::new(), sp);
    prog.entry_statements = vec![
        HirStmt::Alter {
            pairs: vec![
                (ProcedureId::new(0), ProcedureId::new(1)),
                (ProcedureId::new(1), ProcedureId::new(0)),
            ],
            span: sp,
        },
        HirStmt::PerformRange {
            start_proc: ProcedureId::new(1),
            end_proc: ProcedureId::new(1),
            span: sp,
        },
    ];
    prog.procedures = build_segment_alter_procedures(p_sym, e_hyph, sp);

    let mut udf1_body = mk_prog(p_sym, HirProgramFormatting::default(), Vec::new(), sp);
    udf1_body.id = ProgramUnitId::new(1);
    let mut udf2_body = mk_prog(u_hyph, HirProgramFormatting::default(), Vec::new(), sp);
    udf2_body.id = ProgramUnitId::new(2);

    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        functions: vec![
            HirFunction {
                name: p_sym,
                external_name: p_sym,
                body: udf1_body,
            },
            HirFunction {
                name: u_hyph,
                external_name: u_hyph,
                body: udf2_body,
            },
        ],
        m13_units: vec![HirM13UnitSpec {
            unit_id: ProgramUnitId::new(0),
            debugging_mode: HirDebugCompileMode::WithDebuggingMode,
            debug_item: None,
            ec_declaratives: Vec::new(),
            file_debug_hooks: Vec::new(),
        }],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
}

/// Covers out-of-range `ProcedureId` (`prog.procedures.get(pid as usize) == None`) under `WithDebuggingMode`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_out_of_bounds_procedure_id_with_debugging_mode() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("seg_oob.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("dupsym")?;

    let mut oob_prog = mk_prog(p_sym, HirProgramFormatting::default(), Vec::new(), sp);
    oob_prog.procedures = vec![HirParagraph {
        id: ProcedureId::new(99),
        name: p_sym,
        kind: HirProcKind::Paragraph,
        segment_priority: 0,
        section_end: ProcedureId::new(99),
        statements: Vec::new(),
        span: sp,
    }];
    let oob_mod = ResolvedHirModule(HirModule {
        programs: vec![oob_prog],
        m13_units: vec![HirM13UnitSpec {
            unit_id: ProgramUnitId::new(0),
            debugging_mode: HirDebugCompileMode::WithDebuggingMode,
            debug_item: None,
            ec_declaratives: Vec::new(),
            file_debug_hooks: Vec::new(),
        }],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &oob_mod, &sm, &interner)?;
    Ok(())
}

/// Covers `WHEN-COMPILED` (`Ascii`/`Ebcdic`, plain & refmodded) and `RETURN-CODE` in `IbmMainframe`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_when_compiled_ibm_rc_and_high_op_tags() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("wc.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let wc_sym = interner.intern("WHEN-COMPILED")?;
    let rc_sym = interner.intern("RETURN-CODE")?;
    let one_sym = interner.intern("1")?;

    let a16 = HirType::Alphanumeric {
        byte_len: 16,
        justified: JustifiedSpec::Left,
    };
    let rc_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    };
    let mut wc_item = mk_item(0, Some(wc_sym), 0, 16, a16.clone(), sp);
    wc_item.section = HirStorageSection::SpecialRegister;
    let mut rc_item = mk_item(1, Some(rc_sym), 0, 4, rc_ty.clone(), sp);
    rc_item.section = HirStorageSection::SpecialRegister;
    let dst_item = mk_item(2, Some(wc_sym), 0, 16, a16.clone(), sp);

    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let mut wc_rm = mk_pl(0, 0, a16.clone(), sp);
    wc_rm.refmod = Some(HirRefMod {
        offset: Box::new(one_e.clone()),
        length: Some(Box::new(one_e)),
    });

    for charset in [HirInternalCharset::Ascii, HirInternalCharset::Ebcdic] {
        let fmt = HirProgramFormatting {
            sign_convention: HirSignConvention::IbmMainframe,
            internal_charset: charset,
            ..HirProgramFormatting::default()
        };
        let mut prog = mk_prog(
            wc_sym,
            fmt,
            vec![wc_item.clone(), rc_item.clone(), dst_item.clone()],
            sp,
        );
        prog.entry_statements = vec![
            HirStmt::Move {
                src: HirExpr::Place(mk_pl(0, 0, a16.clone(), sp)),
                dst: mk_pl(2, 0, a16.clone(), sp),
                span: sp,
            },
            HirStmt::Move {
                src: HirExpr::Place(wc_rm.clone()),
                dst: mk_pl(2, 0, a16.clone(), sp),
                span: sp,
            },
            HirStmt::Display {
                operands: vec![HirExpr::Place(mk_pl(1, 0, rc_ty.clone(), sp))],
                device: HirDisplayDevice::Stdout,
                advancing: HirAdvancing::AdvanceLine,
                span: sp,
            },
        ];
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Covers unlowered `HirStmt::HighLevelOp` rejection across `classify_high_op_tag` arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn hir_high_level_op_tags_rejected() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("hiop.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("HIOP")?;

    for verb in ["ACCEPT-SCREEN", "RAISE", "RESUME"] {
        let vsym = interner.intern(verb)?;
        let mut p = mk_prog(psym, HirProgramFormatting::default(), Vec::new(), sp);
        p.entry_statements = vec![HirStmt::HighLevelOp {
            verb: vsym,
            span: sp,
        }];
        let m = ResolvedHirModule(HirModule {
            programs: vec![p],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        assert!(lower_hir_to_cobol_mlir(&ctx, &m, &sm, &interner).is_err());
    }
    Ok(())
}

/// Builds the ODO table items and refmodded/subscripted [`HirExpr`] operands for bounds-check coverage.
///
/// # Arguments
///
/// * `psym` - Program and item [`SymbolId`].
/// * `one_sym` - Decimal `"1"` [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` construction fails.
fn build_bounds_check_fixture(
    psym: SymbolId,
    one_sym: SymbolId,
    sp: SourceSpan,
) -> Result<(Vec<HirDataItem>, Vec<HirExpr>)> {
    let i32_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let odo_cnt = mk_item(0, Some(psym), 0, 4, i32_ty, sp);
    let mut tbl = mk_item(1, Some(psym), 4, 32, a8.clone(), sp);
    tbl.dimensions = vec![HirOccursDim {
        min: 1,
        max: 4,
        element_byte_stride: 8,
        depending_on: Some(DataItemId::new(0)),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };

    let mut sub_rm = mk_pl(1, 4, a8.clone(), sp);
    sub_rm.subscripts = vec![(one_e.clone(), 8)];
    sub_rm.refmod = Some(HirRefMod {
        offset: Box::new(one_e.clone()),
        length: Some(Box::new(one_e.clone())),
    });
    sub_rm.check_mask = ExceptionCheckMask::BOUND_SUBSCRIPT
        .union(ExceptionCheckMask::SUBSCRIPT_MAX_STATIC)
        .union(ExceptionCheckMask::BOUND_ODO)
        .union(ExceptionCheckMask::BOUND_REF_MOD);

    let mut open_rm = mk_pl(1, 4, a8, sp);
    open_rm.refmod = Some(HirRefMod {
        offset: Box::new(one_e),
        length: None,
    });

    Ok((
        vec![odo_cnt, tbl],
        vec![HirExpr::Place(sub_rm), HirExpr::Place(open_rm)],
    ))
}

/// Covers bounds-check mask combinations (`BOUND_REF_MOD`, `BOUND_ODO`, `BOUND_SUBSCRIPT`, `SUBSCRIPT_MAX_STATIC`) with & without EC tracking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_bounds_check_combinations_with_and_without_ec() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("bc.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("BC")?;
    let one_sym = interner.intern("1")?;
    let (items, operands) = build_bounds_check_fixture(psym, one_sym, sp)?;

    for mode in [0_u8, 1, 2] {
        let mut prog = mk_prog(psym, HirProgramFormatting::default(), items.clone(), sp);
        if mode >= 1 {
            prog.entry_statements.push(HirStmt::SetTurn(HirSetTurnStmt {
                target: HirTurnTarget::All,
                mode: HirTurnMode::On,
                span: sp,
            }));
        }
        prog.entry_statements.push(HirStmt::Display {
            operands: operands.clone(),
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        });
        let ec_decls = if mode == 2 {
            vec![HirEcDeclarativeRule {
                target: coblang_hir::HirDeclRef {
                    owner_unit: ProgramUnitId::new(0),
                    proc_start: ProcedureId::new(0),
                    proc_end: ProcedureId::new(0),
                },
                visibility: HirGlobalFlag::Local,
                ec_codes: vec![0],
                oo_exception_classes: Vec::new(),
            }]
        } else {
            Vec::new()
        };
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            m13_units: vec![HirM13UnitSpec {
                unit_id: ProgramUnitId::new(0),
                debugging_mode: HirDebugCompileMode::Disabled,
                debug_item: None,
                ec_declaratives: ec_decls,
                file_debug_hooks: Vec::new(),
            }],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Builds a synthetic ODO group layout exercising all `find_internal_odo_items` edges and sliding/fixed ODO `MOVE`s.
///
/// # Arguments
///
/// * `psym` - Symbol ID.
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` construction fails.
fn build_odo_group_items(psym: SymbolId, sp: SourceSpan) -> Result<Vec<HirDataItem>> {
    let i16_ty = HirType::BinaryInt {
        byte_width: 2,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let mut g = mk_item(
        0,
        Some(psym),
        0,
        20,
        HirType::Group {
            static_byte_len: 20,
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
        },
        sp,
    );
    g.children = vec![
        DataItemId::new(1),
        DataItemId::new(2),
        DataItemId::new(3),
        DataItemId::new(4),
    ];
    let mut c_valid = mk_item(1, Some(psym), 0, 2, i16_ty.clone(), sp);
    c_valid.level = LevelNumber::Hierarchy(5);
    c_valid.parent = Some(DataItemId::new(0));

    let mut c_zero = mk_item(2, Some(psym), 0, 0, i16_ty.clone(), sp);
    c_zero.level = LevelNumber::Hierarchy(5);
    c_zero.parent = Some(DataItemId::new(0));

    let mut c_end = mk_item(3, Some(psym), 18, 2, i16_ty.clone(), sp);
    c_end.level = LevelNumber::Hierarchy(5);
    c_end.parent = Some(DataItemId::new(0));

    let mut tbl = mk_item(4, Some(psym), 2, 16, a4.clone(), sp);
    tbl.level = LevelNumber::Hierarchy(5);
    tbl.parent = Some(DataItemId::new(0));
    let mk_d = |dep: Option<DataItemId>| HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 2,
        depending_on: dep,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    tbl.dimensions = vec![
        mk_d(None),
        mk_d(Some(DataItemId::new(6))),
        mk_d(Some(DataItemId::new(2))),
        mk_d(Some(DataItemId::new(3))),
        mk_d(Some(DataItemId::new(1))),
    ];

    let mut cousin = mk_item(5, Some(psym), 20, 4, a4.clone(), sp);
    cousin.level = LevelNumber::Hierarchy(5);
    cousin.parent = Some(DataItemId::new(99));

    let ext_root = mk_item(6, Some(psym), 24, 2, i16_ty, sp);
    let pic_l_item = mk_item(7, Some(psym), 26, 4, a4.clone(), sp);
    let plain_dst = mk_item(8, Some(psym), 30, 4, a4, sp);

    Ok(vec![
        g, c_valid, c_zero, c_end, tbl, cousin, ext_root, pic_l_item, plain_dst,
    ])
}

/// Covers `pic_l_depending`, `find_internal_odo_items`, `emit_two_phase_odo_move`, and `MOVE_IBM`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_pic_l_depending_and_two_phase_odo_moves() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("odo.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("ODO")?;

    let items = build_odo_group_items(psym, sp)?;
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let g_ty = HirType::Group {
        static_byte_len: 20,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
    let g_pl = mk_pl(0, 0, g_ty, sp);
    let mut g_ibm = g_pl.clone();
    g_ibm.check_mask = ExceptionCheckMask::MOVE_IBM;

    let pic_l_pl = mk_pl(7, 26, a4.clone(), sp);
    let mut pic_l_stat = pic_l_pl.clone();
    pic_l_stat.check_mask = ExceptionCheckMask::STATIC_PIC_L_LEN;
    let plain_pl = mk_pl(8, 30, a4, sp);
    let mut plain_ibm = plain_pl.clone();
    plain_ibm.check_mask = ExceptionCheckMask::MOVE_IBM;
    let lit = HirExpr::Const {
        value: HirConstValue::Bytes(vec![b'A', b'B']),
        span: sp,
    };

    for slide in [HirOdoSlideMode::FixedOffsets, HirOdoSlideMode::SlideOffsets] {
        let mut prog = mk_prog(psym, HirProgramFormatting::default(), items.clone(), sp);
        prog.odo_slide = slide;
        prog.pic_l_depending
            .insert(DataItemId::new(7), (DataItemId::new(6), 1));
        prog.entry_statements = vec![
            HirStmt::Move {
                src: lit.clone(),
                dst: g_pl.clone(),
                span: sp,
            },
            HirStmt::Move {
                src: lit.clone(),
                dst: g_ibm.clone(),
                span: sp,
            },
            HirStmt::Move {
                src: HirExpr::Place(pic_l_pl.clone()),
                dst: plain_pl.clone(),
                span: sp,
            },
            HirStmt::Move {
                src: lit.clone(),
                dst: pic_l_pl.clone(),
                span: sp,
            },
            HirStmt::Move {
                src: HirExpr::Place(pic_l_stat.clone()),
                dst: pic_l_stat.clone(),
                span: sp,
            },
            HirStmt::Move {
                src: lit.clone(),
                dst: plain_ibm.clone(),
                span: sp,
            },
        ];
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Covers error rejection when a `HirStmt::Move` references a nonexistent destination `DataItemId`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn hir_move_missing_destination_item_rejected() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("bad_dst.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("ODO")?;
    let items = build_odo_group_items(psym, sp)?;
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let lit = HirExpr::Const {
        value: HirConstValue::Bytes(vec![b'A', b'B']),
        span: sp,
    };

    let mut bad_dst_prog = mk_prog(psym, HirProgramFormatting::default(), items, sp);
    bad_dst_prog.entry_statements = vec![HirStmt::Move {
        src: lit,
        dst: mk_pl(999, 0, a4, sp),
        span: sp,
    }];
    let bad_mod = ResolvedHirModule(HirModule {
        programs: vec![bad_dst_prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    assert!(lower_hir_to_cobol_mlir(&ctx, &bad_mod, &sm, &interner).is_err());
    Ok(())
}

/// Builds the data items and target places for OS/VS arithmetic and relational lowering coverage.
///
/// # Arguments
///
/// * `marker` - `__COBLANG_ARITH_OSVS` marker [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` or `ScaleFactor` construction fails.
fn build_osvs_fixture(
    marker: SymbolId,
    sp: SourceSpan,
) -> Result<(Vec<HirDataItem>, [HirPlace; 3])> {
    let z_pos = HirType::ZonedDecimal {
        digits: DigitCount::try_new(6)?,
        scale: ScaleFactor::try_new(2)?,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let z_neg_sc = HirType::NumericEdited {
        byte_len: 6,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::try_new(-2)?,
        sign_capability: Signedness::Unsigned,
        edit_ops: Vec::new(),
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let flt_ty = HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    };
    let items = vec![
        mk_item(0, Some(marker), 0, 1, z_pos.clone(), sp),
        mk_item(1, Some(marker), 8, 6, z_pos.clone(), sp),
        mk_item(2, Some(marker), 16, 6, z_neg_sc.clone(), sp),
        mk_item(3, Some(marker), 24, 8, flt_ty.clone(), sp),
    ];
    let p1 = mk_pl(1, 8, z_pos, sp);
    let p2 = mk_pl(2, 16, z_neg_sc, sp);
    let p3 = mk_pl(3, 24, flt_ty, sp);
    Ok((items, [p1, p2, p3]))
}

/// Builds the `(div_core, full_osvs, no_div)` expression trees for OS/VS arithmetic coverage.
///
/// # Arguments
///
/// * `p1` - Primary `ZonedDecimal` [`HirPlace`].
/// * `two_sym` - Decimal `"25"` [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `ScaleFactor` construction fails.
fn build_osvs_exprs(
    p1: &HirPlace,
    two_sym: SymbolId,
    sp: SourceSpan,
) -> Result<(HirExpr, HirExpr, HirExpr)> {
    let dec_c = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: two_sym,
            scale: ScaleFactor::try_new(1)?,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let zero_c = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let div_core = HirExpr::Binary {
        op: HirBinOp::Div,
        lhs: Box::new(HirExpr::Place(p1.clone())),
        rhs: Box::new(dec_c),
        span: sp,
    };
    let mul_sub = HirExpr::Binary {
        op: HirBinOp::Mul,
        lhs: Box::new(HirExpr::Neg(Box::new(div_core.clone()))),
        rhs: Box::new(HirExpr::Binary {
            op: HirBinOp::Sub,
            lhs: Box::new(zero_c),
            rhs: Box::new(HirExpr::LengthOf(p1.clone())),
            span: sp,
        }),
        span: sp,
    };
    let full_osvs = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(HirExpr::Place(p1.clone())),
        rhs: Box::new(mul_sub),
        span: sp,
    };
    let no_div = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(HirExpr::Place(p1.clone())),
        rhs: Box::new(HirExpr::Place(p1.clone())),
        span: sp,
    };
    Ok((div_core, full_osvs, no_div))
}

/// Builds the three relational `IF` statements comparing OS/VS division and non-division trees.
///
/// # Arguments
///
/// * `p1` - Primary `ZonedDecimal` [`HirPlace`].
/// * `div_core` - Division [`HirExpr`].
/// * `no_div` - Addition-only [`HirExpr`].
/// * `sp` - Source span.
fn build_osvs_compare_stmts(
    p1: HirPlace,
    div_core: HirExpr,
    no_div: HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    vec![
        HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: div_core.clone(),
                rhs: HirExpr::Place(p1.clone()),
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
        HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: HirExpr::Place(p1.clone()),
                rhs: div_core,
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
        HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: no_div,
                rhs: HirExpr::Place(p1),
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    ]
}

/// Covers IBM OS/VS arithmetic (`__COBLANG_ARITH_OSVS`), `osvs_ty_scale`, `osvs_targets_hint`, and `emit_decimal_expr_osvs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_osvs_arithmetic_and_compare_paths() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("osvs.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let marker = interner.intern("__COBLANG_ARITH_OSVS")?;
    let two_sym = interner.intern("25")?;

    let (items, [p1, p2, p3]) = build_osvs_fixture(marker, sp)?;
    let (div_core, full_osvs, no_div) = build_osvs_exprs(&p1, two_sym, sp)?;

    let mut prog = mk_prog(marker, HirProgramFormatting::default(), items, sp);
    prog.entry_statements = vec![
        HirStmt::SetTurn(HirSetTurnStmt {
            target: HirTurnTarget::All,
            mode: HirTurnMode::On,
            span: sp,
        }),
        HirStmt::AssignArith {
            targets: vec![
                (p1.clone(), HirRounding::NearestAwayFromZero),
                (p2, HirRounding::Truncate),
                (p3, HirRounding::Truncate),
            ],
            expr: full_osvs,
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::AssignArith {
            targets: vec![(p1.clone(), HirRounding::Truncate)],
            expr: no_div.clone(),
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
    ];
    prog.entry_statements
        .extend(build_osvs_compare_stmts(p1, div_core, no_div, sp));
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Builds the 6 packed, binary, and float data items and places for `is_small_int_addend` and bitwise tests.
///
/// # Arguments
///
/// * `psym` - Program and item [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` or `ScaleFactor` construction fails.
fn build_packed_addend_fixture(
    psym: SymbolId,
    sp: SourceSpan,
) -> Result<(Vec<HirDataItem>, [HirPlace; 6])> {
    let pk_even = HirType::PackedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let pk_odd = HirType::PackedDecimal {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let b_small = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let b_big = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let b_sc = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::try_new(2)?,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let flt_ty = HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    };

    let items = vec![
        mk_item(0, Some(psym), 0, 3, pk_even.clone(), sp),
        mk_item(1, Some(psym), 4, 3, pk_odd.clone(), sp),
        mk_item(2, Some(psym), 8, 4, b_small.clone(), sp),
        mk_item(3, Some(psym), 12, 8, b_big.clone(), sp),
        mk_item(4, Some(psym), 20, 4, b_sc.clone(), sp),
        mk_item(5, Some(psym), 24, 8, flt_ty.clone(), sp),
    ];
    let places = [
        mk_pl(0, 0, pk_even, sp),
        mk_pl(1, 4, pk_odd, sp),
        mk_pl(2, 8, b_small, sp),
        mk_pl(3, 12, b_big, sp),
        mk_pl(4, 20, b_sc, sp),
        mk_pl(5, 24, flt_ty, sp),
    ];
    Ok((items, places))
}

/// Builds the `AssignArith` `Add` statements exercising `NegZeroPolicy::PackedIntByteCapacity` and `is_small_int_addend`.
///
/// # Arguments
///
/// * `places` - `[place_even, place_odd, place_bin_small, place_bin_big, place_bin_scaled, place_float]`.
/// * `c_int` - Integer constant [`HirExpr`].
/// * `sp` - Source span.
fn build_packed_addend_stmts(
    places: [HirPlace; 6],
    c_int: &HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [
        place_even,
        place_odd,
        place_bin_small,
        place_bin_big,
        place_bin_scaled,
        place_float,
    ] = places;
    let mut stmts = Vec::new();
    for (dst, lhs, rhs) in [
        (
            place_even.clone(),
            c_int.clone(),
            HirExpr::Place(place_even.clone()),
        ),
        (place_odd.clone(), HirExpr::Place(place_odd), c_int.clone()),
        (
            place_even.clone(),
            HirExpr::Place(place_even.clone()),
            HirExpr::Place(place_bin_small.clone()),
        ),
        (
            place_even.clone(),
            HirExpr::Place(place_even.clone()),
            HirExpr::Place(place_bin_big),
        ),
        (
            place_even.clone(),
            HirExpr::Place(place_even.clone()),
            HirExpr::Place(place_bin_scaled),
        ),
        (
            place_even.clone(),
            HirExpr::Place(place_even.clone()),
            HirExpr::Place(place_float),
        ),
        (
            place_even.clone(),
            HirExpr::Place(place_even),
            HirExpr::LengthOf(place_bin_small),
        ),
    ] {
        stmts.push(HirStmt::AssignArith {
            targets: vec![(dst, HirRounding::Truncate)],
            expr: HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        });
    }
    stmts
}

/// Builds the bitwise decimal and `AddressOf` decimal `AssignArith` statements.
///
/// # Arguments
///
/// * `place_even` - Even-digit `PackedDecimal` destination [`HirPlace`].
/// * `place_bin_small` - Small `BinaryInt` operand [`HirPlace`].
/// * `c_int` - Integer constant [`HirExpr`].
/// * `sp` - Source span.
fn build_bitwise_and_addr_decimal_stmts(
    place_even: HirPlace,
    place_bin_small: HirPlace,
    c_int: &HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let mut stmts = Vec::new();
    for (op, lhs) in [
        (HirBinOp::BitAnd, HirExpr::Place(place_bin_small.clone())),
        (HirBinOp::BitOr, HirExpr::Place(place_bin_small.clone())),
        (HirBinOp::BitXor, HirExpr::Place(place_bin_small.clone())),
        (
            HirBinOp::BitShiftLeft,
            HirExpr::Place(place_bin_small.clone()),
        ),
        (
            HirBinOp::BitShiftRight,
            HirExpr::Place(place_bin_small.clone()),
        ),
        (
            HirBinOp::BitRotateLeft,
            HirExpr::Place(place_bin_small.clone()),
        ),
        (HirBinOp::BitRotateRight, c_int.clone()),
    ] {
        stmts.push(HirStmt::AssignArith {
            targets: vec![(place_even.clone(), HirRounding::Truncate)],
            expr: HirExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(c_int.clone()),
                span: sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        });
    }
    stmts.push(HirStmt::AssignArith {
        targets: vec![(place_even, HirRounding::Truncate)],
        expr: HirExpr::AddressOf(place_bin_small),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span: sp,
    });
    stmts
}

/// Covers `NegZeroPolicy::PackedIntByteCapacity`, `is_small_int_addend`, `emit_bitwise_decimal`, and `emit_address_of_decimal`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_packed_int_addend_bitwise_and_address_of_decimal() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("bw.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("BW")?;
    let one_sym = interner.intern("1")?;

    let (items, places) = build_packed_addend_fixture(psym, sp)?;
    let [place_even_ref, _, place_bin_small_ref, ..] = &places;
    let place_even = place_even_ref.clone();
    let place_bin_small = place_bin_small_ref.clone();
    let c_int = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };

    let mut stmts = build_packed_addend_stmts(places, &c_int, sp);
    stmts.extend(build_bitwise_and_addr_decimal_stmts(
        place_even,
        place_bin_small,
        &c_int,
        sp,
    ));

    let mut prog = mk_prog(psym, HirProgramFormatting::default(), items, sp);
    prog.entry_statements = stmts;
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Builds the ODO group hierarchy and table items for `DIVIDE REMAINDER` and dynamic `INITIALIZE` tests.
///
/// # Arguments
///
/// * `psym` - Program and item [`SymbolId`].
/// * `sp` - Source span.
fn build_dynamic_init_items(psym: SymbolId, sp: SourceSpan) -> Vec<HirDataItem> {
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let idx_item = mk_item(0, Some(psym), 0, 8, HirType::Index, sp);
    let mut tbl = mk_item(1, Some(psym), 8, 16, a4.clone(), sp);
    tbl.dimensions = vec![HirOccursDim {
        min: 1,
        max: 4,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];

    let odo_g_ty = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
    let mut g_unb = mk_item(2, Some(psym), 24, 8, odo_g_ty.clone(), sp);
    g_unb.initial_value = Some(HirConstValue::Bytes(vec![b'Z']));
    g_unb.children = vec![DataItemId::new(3)];
    let mut c_unb = mk_item(3, Some(psym), 24, 4, a4.clone(), sp);
    c_unb.level = LevelNumber::Hierarchy(5);
    c_unb.parent = Some(DataItemId::new(2));
    c_unb.dimensions = vec![HirOccursDim {
        min: 0,
        max: u32::MAX,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];

    let mut g_ovr = mk_item(4, Some(psym), 32, 8, odo_g_ty, sp);
    g_ovr.initial_value = Some(HirConstValue::Bytes(vec![b'A']));
    g_ovr.children = vec![DataItemId::new(5)];
    let mut c_ovr = mk_item(5, Some(psym), 32, 4, a4.clone(), sp);
    c_ovr.level = LevelNumber::Hierarchy(5);
    c_ovr.parent = Some(DataItemId::new(4));
    c_ovr.initial_value = Some(HirConstValue::Bytes(vec![b'B']));
    let sib = mk_item(6, Some(psym), 40, 4, a4, sp);

    vec![idx_item, tbl, g_unb, c_unb, g_ovr, c_ovr, sib]
}

/// Builds the `Return` and `DivideRemainder` statements exercising `eval_expr_as_i64` and `emit_deferred_remainder_divrem`.
///
/// # Arguments
///
/// * `idx_pl` - `USAGE INDEX` [`HirPlace`].
/// * `rm_pl` - Reference-modified [`HirPlace`].
/// * `sub_rem` - Subscripted remainder [`HirPlace`].
/// * `one_e` - Unscaled decimal `"1"` [`HirExpr`].
/// * `sc_e` - Scaled decimal [`HirExpr`].
/// * `sp` - Source span.
fn build_eval_i64_and_divrem_stmts(
    idx_pl: &HirPlace,
    rm_pl: &HirPlace,
    sub_rem: HirPlace,
    one_e: &HirExpr,
    sc_e: HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    vec![
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Neg(Box::new(HirExpr::Neg(Box::new(
                HirExpr::LengthOf(idx_pl.clone()),
            ))))),
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Binary {
                op: HirBinOp::Sub,
                lhs: Box::new(HirExpr::Place(idx_pl.clone())),
                rhs: Box::new(HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Zero),
                    span: sp,
                }),
                span: sp,
            }),
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Neg(Box::new(HirExpr::Place(rm_pl.clone())))),
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(HirExpr::Binary {
                    op: HirBinOp::Add,
                    lhs: Box::new(HirExpr::Place(idx_pl.clone())),
                    rhs: Box::new(HirExpr::Place(idx_pl.clone())),
                    span: sp,
                }),
                rhs: Box::new(sc_e),
                span: sp,
            }),
            span: sp,
        },
        HirStmt::DivideRemainder(Box::new(HirDivideRemainderSpec {
            dividend: one_e.clone(),
            divisor: one_e.clone(),
            quotient: (idx_pl.clone(), HirRounding::Truncate),
            remainder: sub_rem,
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        })),
        HirStmt::DivideRemainder(Box::new(HirDivideRemainderSpec {
            dividend: one_e.clone(),
            divisor: one_e.clone(),
            quotient: (idx_pl.clone(), HirRounding::Truncate),
            remainder: rm_pl.clone(),
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        })),
    ]
}

/// Builds the two dynamic ODO `HirStmt::Initialize` statements with and without category replacements.
///
/// # Arguments
///
/// * `idx_pl` - `USAGE INDEX` [`HirPlace`].
/// * `rm_pl` - Reference-modified [`HirPlace`].
/// * `one_e` - Unscaled decimal `"1"` [`HirExpr`].
/// * `sp` - Source span.
fn build_dynamic_init_stmts(
    idx_pl: HirPlace,
    rm_pl: HirPlace,
    one_e: HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let odo_g_ty = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
    vec![
        HirStmt::Initialize {
            targets: vec![
                rm_pl,
                mk_pl(2, 24, odo_g_ty.clone(), sp),
                mk_pl(4, 32, odo_g_ty.clone(), sp),
            ],
            filler: HirInitFiller::ExcludeFiller,
            value_mode: HirInitValueMode::RestoreValue,
            replacements: Vec::new(),
            span: sp,
        },
        HirStmt::Initialize {
            targets: vec![mk_pl(2, 24, odo_g_ty, sp)],
            filler: HirInitFiller::IncludeFiller,
            value_mode: HirInitValueMode::RestoreValue,
            replacements: vec![
                (DataCategory::Alphanumeric, HirExpr::AddressOf(idx_pl)),
                (
                    DataCategory::Numeric,
                    HirExpr::Binary {
                        op: HirBinOp::Add,
                        lhs: Box::new(one_e.clone()),
                        rhs: Box::new(one_e),
                        span: sp,
                    },
                ),
            ],
            span: sp,
        },
    ]
}

/// Covers `eval_expr_as_i64`, `expr_is_unscaled_integer`, `emit_deferred_remainder_divrem`, and dynamic `INITIALIZE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_eval_i64_divrem_deferred_and_dynamic_initialize() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("di.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("DI")?;
    let one_sym = interner.intern("1")?;

    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let idx_pl = mk_pl(0, 0, HirType::Index, sp);
    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let sc_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::try_new(1)?,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let mut rm_pl = mk_pl(6, 40, a4.clone(), sp);
    rm_pl.refmod = Some(HirRefMod {
        offset: Box::new(one_e.clone()),
        length: Some(Box::new(one_e.clone())),
    });
    let mut sub_rem = mk_pl(1, 8, a4, sp);
    sub_rem.subscripts = vec![(one_e.clone(), 4)];

    let mut stmts = build_eval_i64_and_divrem_stmts(&idx_pl, &rm_pl, sub_rem, &one_e, sc_e, sp);
    stmts.extend(build_dynamic_init_stmts(idx_pl, rm_pl, one_e, sp));

    let mut prog = mk_prog(
        psym,
        HirProgramFormatting::default(),
        build_dynamic_init_items(psym, sp),
        sp,
    );
    prog.entry_statements = stmts;
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Builds a `HirExpr::CallFunction` invoking `TRIM` with a raw byte direction keyword.
///
/// # Arguments
///
/// * `trim_sym` - `"TRIM"` [`SymbolId`].
/// * `place` - Source alphanumeric [`HirPlace`].
/// * `dir` - Direction keyword bytes (`b"LEADING"`, `b"TRAILING"`, or `b"BOTH"`).
/// * `sp` - Source span.
fn mk_trim_call_fn(trim_sym: SymbolId, place: &HirPlace, dir: &[u8], sp: SourceSpan) -> HirExpr {
    HirExpr::CallFunction {
        name: trim_sym,
        args: vec![
            HirExpr::Place(place.clone()),
            HirExpr::Const {
                value: HirConstValue::Bytes(dir.to_vec()),
                span: sp,
            },
        ],
        span: sp,
    }
}

/// Builds a synthetic `HirM20Expr::OoInlineInvoke` returning `ret_ty`.
///
/// # Arguments
///
/// * `ret_ty` - Return [`HirType`] of the inline method invocation.
/// * `sp` - Source span.
fn mk_oo_inline_invoke(ret_ty: HirType, sp: SourceSpan) -> HirExpr {
    HirExpr::M20(Box::new(HirM20Expr::OoInlineInvoke(Box::new(
        HirOoInlineInvokeExpr {
            receiver: HirOoReceiver::FactoryClass(String::from("CLS")),
            method_name: HirExpr::Const {
                value: HirConstValue::Bytes(vec![b'M']),
                span: sp,
            },
            args: Vec::new(),
            return_ty: ret_ty,
            span: sp,
        },
    ))))
}

/// Builds the `Display` and `DisplayEnv` statements exercising IBM display places, `Concat`, `HEX-OF`, and `TRIM`.
///
/// # Arguments
///
/// * `syms` - `[psym, hex_sym, trim_sym]`.
/// * `places` - `[p_pk, p_ze, p_a4]`.
/// * `sp` - Source span.
fn build_ibm_display_stmts(
    syms: [SymbolId; 3],
    places: &[HirPlace; 3],
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [psym, hex_sym, trim_sym] = syms;
    let [p_pk, p_ze, p_a4] = places;
    let a4 = p_a4.effective_ty.clone();
    let m12_disp_of = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::DisplayOf.to_abi_code(),
        },
        args: Vec::new(),
        refmod: None,
        return_ty: a4.clone(),
        location_sym: psym,
        span: sp,
    }));
    let m12_trim_rm = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::Trim.to_abi_code(),
        },
        args: Vec::new(),
        refmod: Some(HirRefMod {
            offset: Box::new(HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::Zero),
                span: sp,
            }),
            length: None,
        }),
        return_ty: a4,
        location_sym: psym,
        span: sp,
    }));
    vec![
        HirStmt::Display {
            operands: vec![
                HirExpr::Place(p_pk.clone()),
                HirExpr::Place(p_ze.clone()),
                HirExpr::Place(p_a4.clone()),
                HirExpr::LengthOf(p_a4.clone()),
                HirExpr::Binary {
                    op: HirBinOp::Concat,
                    lhs: Box::new(m12_disp_of),
                    rhs: Box::new(HirExpr::Binary {
                        op: HirBinOp::Concat,
                        lhs: Box::new(HirExpr::Place(p_a4.clone())),
                        rhs: Box::new(HirExpr::Place(p_a4.clone())),
                        span: sp,
                    }),
                    span: sp,
                },
                HirExpr::CallFunction {
                    name: hex_sym,
                    args: vec![HirExpr::Place(p_a4.clone())],
                    span: sp,
                },
                mk_trim_call_fn(trim_sym, p_a4, b"LEADING", sp),
                mk_trim_call_fn(trim_sym, p_a4, b"TRAILING", sp),
                mk_trim_call_fn(trim_sym, p_a4, b"BOTH", sp),
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::DisplayEnv {
            operands: vec![
                m12_trim_rm,
                HirExpr::Binary {
                    op: HirBinOp::Concat,
                    lhs: Box::new(HirExpr::Place(p_a4.clone())),
                    rhs: Box::new(HirExpr::Place(p_a4.clone())),
                    span: sp,
                },
            ],
            target: HirEnvTargetKind::EnvironmentValue,
            span: sp,
        },
    ]
}

/// Builds the `HirStmt::Cancel` covering figurative, decimal, and float constant targets.
///
/// # Arguments
///
/// * `flt_sym` - Float literal [`SymbolId`].
/// * `one_sym` - Decimal `"1"` [`SymbolId`].
/// * `sp` - Source span.
fn build_cancel_literals_stmt(flt_sym: SymbolId, one_sym: SymbolId, sp: SourceSpan) -> HirStmt {
    HirStmt::Cancel {
        targets: vec![
            HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::Zero),
                span: sp,
            },
            HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::HighValue),
                span: sp,
            },
            HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::Quote),
                span: sp,
            },
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: one_sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: sp,
            },
            HirExpr::Const {
                value: HirConstValue::Float(flt_sym),
                span: sp,
            },
        ],
        span: sp,
    }
}

/// Builds the `ClassCheck` and OO/`M12Call` `Compare` `If` statements.
///
/// # Arguments
///
/// * `syms` - `[psym, trim_sym, num_cls]`.
/// * `p_a4` - 4-byte alphanumeric [`HirPlace`].
/// * `pk_ty` - 5-digit `PackedDecimal` [`HirType`].
/// * `sp` - Source span.
fn build_class_and_oo_cmp_stmts(
    syms: [SymbolId; 3],
    p_a4: &HirPlace,
    pk_ty: &HirType,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [psym, trim_sym, num_cls] = syms;
    let a4 = p_a4.effective_ty.clone();
    let m12_disp_of = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::DisplayOf.to_abi_code(),
        },
        args: Vec::new(),
        refmod: None,
        return_ty: a4.clone(),
        location_sym: psym,
        span: sp,
    }));
    let m12_num = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::Abs.to_abi_code(),
        },
        args: Vec::new(),
        refmod: None,
        return_ty: pk_ty.clone(),
        location_sym: psym,
        span: sp,
    }));
    vec![
        HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::ClassCheck {
                    expr: m12_disp_of,
                    class_name: num_cls,
                }),
                Box::new(HirCondition::ClassCheck {
                    expr: HirExpr::Const {
                        value: HirConstValue::Bytes(vec![b'1']),
                        span: sp,
                    },
                    class_name: num_cls,
                }),
            ),
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
        HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: m12_num,
                    rhs: mk_oo_inline_invoke(pk_ty.clone(), sp),
                }),
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: mk_oo_inline_invoke(a4, sp),
                    rhs: mk_trim_call_fn(trim_sym, p_a4, b"BOTH", sp),
                }),
            ),
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    ]
}

/// Covers `DISPLAY` (`Concat`, `DisplayOf`, `try_emit_ibm_display_place`, `HEX-OF`, `TRIM` `CallFunction`), `CANCEL` literals, `Class`, and `Compare`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hir_display_ibm_concat_trim_cancel_class_and_cmp() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("dc.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("DC")?;
    let hex_sym = interner.intern("HEX-OF")?;
    let trim_sym = interner.intern("TRIM")?;
    let num_cls = interner.intern("NUMERIC")?;
    let flt_sym = interner.intern("1.5E+01")?;
    let one_sym = interner.intern("1")?;

    let pk_ty = HirType::PackedDecimal {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let z_emb = HirType::ZonedDecimal {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_item(0, Some(psym), 0, 3, pk_ty.clone(), sp),
        mk_item(1, Some(psym), 4, 5, z_emb.clone(), sp),
        mk_item(2, Some(psym), 10, 4, a4.clone(), sp),
    ];
    let places = [
        mk_pl(0, 0, pk_ty.clone(), sp),
        mk_pl(1, 4, z_emb, sp),
        mk_pl(2, 10, a4, sp),
    ];

    let [.., p_a4] = &places;
    let mut stmts = build_ibm_display_stmts([psym, hex_sym, trim_sym], &places, sp);
    stmts.push(build_cancel_literals_stmt(flt_sym, one_sym, sp));
    stmts.extend(build_class_and_oo_cmp_stmts(
        [psym, trim_sym, num_cls],
        p_a4,
        &pk_ty,
        sp,
    ));

    for style in [
        HirDisplayStyle::IsoPicWidth,
        HirDisplayStyle::GnuPrettyWidth,
    ] {
        let fmt = HirProgramFormatting {
            sign_convention: HirSignConvention::IbmMainframe,
            display_style: style,
            ..HirProgramFormatting::default()
        };
        let mut prog = mk_prog(psym, fmt, items.clone(), sp);
        prog.entry_statements.clone_from(&stmts);
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}
