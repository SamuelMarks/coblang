//! Stage 11 MLIR coverage closure suite covering remaining functions, lines, and branches
//! across `lower_from_hir.rs`, `lower_m11.rs`, `lower_m12.rs`, `lower_m13.rs`, and `lower_m14.rs`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileId, LevelNumber,
    ProcedureId, ProgramUnitId, Result, ScaleFactor, ScopeId, SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{
    BinaryEndianness, Comp6Mode, DynamicOdoPresence, ExceptionCheckMask, HirAdvancing, HirBinOp,
    HirCallArg, HirCallReturning, HirCallSpec, HirCondition, HirConstValue, HirDataItem,
    HirDebugContents, HirDebugTraceStmt, HirDecimalSign, HirDeclRef, HirDisplayDevice,
    HirDisplayStyle, HirExpr, HirFileFormatOverride, HirInitialState, HirM12Arg, HirM12Callee,
    HirM12FunctionCall, HirModule, HirOccursDim, HirOdoSlideMode, HirParamLengthMode,
    HirParamOptionality, HirParamSource, HirPassingMode, HirPerformStyle, HirPlace, HirProgram,
    HirProgramFormatting, HirRecursivity, HirRefMod, HirRelOp, HirReturnMode, HirRounding,
    HirScreenSpecialRegs, HirStmt, HirStorageSection, HirType, HirUsingParam, JustifiedSpec,
    ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_mlir::{CobolMlirContext, lower_hir_to_cobol_mlir};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Builds a synthetic [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
/// * `off` - Byte offset.
/// * `len` - Byte length.
const fn mk_span_at(fid: FileId, off: u32, len: u32) -> SourceSpan {
    SourceSpan::new(
        fid,
        ByteOffset::new(off),
        ByteLength::new(len),
        ExpansionId::ROOT,
    )
}

/// Builds a dummy [`HirDeclRef`] for synthetic `DebugTrace` hooks.
const fn mk_decl_ref() -> HirDeclRef {
    HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    }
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

/// Compiles free-format COBOL `src` to `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
///
/// # Errors
///
/// Propagates front-end preprocessing, syntax, or semantic lowering errors.
fn compile_cobol_hir(src: &str) -> Result<(SourceMap, SymbolInterner, ResolvedHirModule)> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit = preprocess_source_file("s11.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &dcfg, &mut interner, &mut sink)?;
    Ok((sm, interner, hir))
}

/// Builds a decimal [`HirExpr::Const`] with unsigned/embedded sign.
///
/// # Arguments
///
/// * `text` - Interned digit text [`SymbolId`].
/// * `scale` - Decimal [`ScaleFactor`].
/// * `sp` - Source span.
const fn mk_s11_dec_const(text: SymbolId, scale: ScaleFactor, sp: SourceSpan) -> HirExpr {
    HirExpr::Const {
        value: HirConstValue::Decimal {
            text,
            scale,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    }
}

/// Covers `lower_from_hir.rs` unresolved `-fdump` variable error path.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn stage11_lower_from_hir_unresolved_dump_error() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("lfh_err.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span_at(fid, 0, 4);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("LFHERR")?;
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let mut err_prog = mk_prog(psym, HirProgramFormatting::default(), Vec::new(), sp);
    err_prog.entry_statements = vec![HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: mk_decl_ref(),
        line_text: String::from("__M13_RT__:DUMP:VAR:1:1:0"),
        name_text: String::from("MISSING"),
        subscripts: Vec::new(),
        contents: HirDebugContents::PlaceValue(mk_pl(999, 0, a4, sp)),
        span: sp,
    }))];
    let err_mod = ResolvedHirModule(HirModule {
        programs: vec![err_prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    assert!(lower_hir_to_cobol_mlir(&ctx, &err_mod, &sm, &interner).is_err());
    Ok(())
}

/// Covers `lower_from_hir.rs` refmod span filter, `muli`, `OSVS` div, `no_fast_cmp`, `has_se`, `pic_l`, and `GnuHardwareWidth`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn stage11_lower_from_hir_arith_display_and_dump_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("lfh.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span_at(fid, 0, 4);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("LFH")?;
    let osvs_sym = interner.intern("__COBLANG_ARITH_OSVS")?;
    let nfc_sym = interner.intern("__COBLANG_NO_FAST_COMPARE")?;
    let one_sym = interner.intern("1")?;

    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let pk_even = HirType::PackedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let bin4 = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    };
    let items = vec![
        mk_item(0, Some(osvs_sym), 0, 4, a4.clone(), sp),
        mk_item(1, Some(nfc_sym), 4, 4, a4.clone(), sp),
        mk_item(2, Some(psym), 8, 3, pk_even.clone(), sp),
        mk_item(3, Some(psym), 12, 4, bin4.clone(), sp),
        mk_item(4, Some(psym), 16, 4, a4.clone(), sp),
    ];
    let one_e = mk_s11_dec_const(one_sym, ScaleFactor::ZERO, sp);
    let sc_e = mk_s11_dec_const(one_sym, ScaleFactor::try_new(1)?, sp);
    let pl_pk = mk_pl(2, 8, pk_even, sp);
    let bin_p = mk_pl(3, 12, bin4, sp);
    let txt_p = mk_pl(4, 16, a4, sp);
    let mut rm_pl = txt_p.clone();
    rm_pl.check_mask = ExceptionCheckMask::BOUND_REF_MOD;
    rm_pl.refmod = Some(HirRefMod {
        offset: Box::new(one_e.clone()),
        length: Some(Box::new(one_e.clone())),
    });

    let fmt = HirProgramFormatting {
        display_style: HirDisplayStyle::GnuHardwareWidth,
        ..HirProgramFormatting::default()
    };
    let mut prog = mk_prog(psym, fmt, items, sp);
    prog.pic_l_depending
        .insert(DataItemId::new(0), (DataItemId::new(3), 1));
    prog.using_params.push(HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::Fixed,
        item: DataItemId::new(4),
        span: sp,
    });
    let mut stmts = build_lfh_arith_and_return_stmts(&pl_pk, &bin_p, &one_e, &sc_e, sp);
    stmts.extend(build_lfh_cmp_and_display_stmts(
        &bin_p, &txt_p, &rm_pl, &one_e, sp,
    ));
    prog.entry_statements = stmts;
    let ok_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &ok_mod, &sm, &interner)?;
    Ok(())
}

/// Builds arithmetic and `STOP RUN` return-code statements for `lower_from_hir.rs` edge coverage.
///
/// # Arguments
///
/// * `pl_pk` - Even-digit `COMP-3` place.
/// * `bin_p` - 4-byte binary integer place.
/// * `one_e` - Integer constant `1`.
/// * `sc_e` - Scaled decimal constant `0.1`.
/// * `sp` - Source span.
fn build_lfh_arith_and_return_stmts(
    pl_pk: &HirPlace,
    bin_p: &HirPlace,
    one_e: &HirExpr,
    sc_e: &HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    vec![
        HirStmt::AssignArith {
            targets: vec![(bin_p.clone(), HirRounding::Truncate)],
            expr: HirExpr::Binary {
                op: HirBinOp::Div,
                lhs: Box::new(HirExpr::Place(bin_p.clone())),
                rhs: Box::new(one_e.clone()),
                span: sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::AssignArith {
            targets: vec![(pl_pk.clone(), HirRounding::Truncate)],
            expr: HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(HirExpr::Place(pl_pk.clone())),
                rhs: Box::new(one_e.clone()),
                span: sp,
            },
            on_size_error: vec![HirStmt::Return {
                mode: HirReturnMode::Goback,
                code: None,
                span: sp,
            }],
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Binary {
                op: HirBinOp::Mul,
                lhs: Box::new(HirExpr::Place(bin_p.clone())),
                rhs: Box::new(one_e.clone()),
                span: sp,
            }),
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Neg(Box::new(HirExpr::Binary {
                op: HirBinOp::Mul,
                lhs: Box::new(one_e.clone()),
                rhs: Box::new(sc_e.clone()),
                span: sp,
            }))),
            span: sp,
        },
    ]
}

/// Builds `IF` reference-modification comparison and `DISPLAY` statements for `lower_from_hir.rs`.
///
/// # Arguments
///
/// * `bin_p` - 4-byte binary integer place.
/// * `txt_p` - Fixed-length parameter alphanumeric place.
/// * `rm_pl` - Bounds-checked reference-modified place.
/// * `one_e` - Integer constant `1`.
/// * `sp` - Source span.
fn build_lfh_cmp_and_display_stmts(
    bin_p: &HirPlace,
    txt_p: &HirPlace,
    rm_pl: &HirPlace,
    one_e: &HirExpr,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let pic_l_pl = mk_pl(0, 0, txt_p.effective_ty.clone(), sp);
    vec![
        HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: HirExpr::Place(rm_pl.clone()),
                    rhs: HirExpr::Place(txt_p.clone()),
                }),
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: HirExpr::Place(bin_p.clone()),
                    rhs: one_e.clone(),
                }),
            ),
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
        HirStmt::Display {
            operands: vec![
                HirExpr::LengthOf(pic_l_pl),
                HirExpr::LengthOf(txt_p.clone()),
                HirExpr::Neg(Box::new(one_e.clone())),
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
    ]
}

/// Builds `LOCAL-STORAGE` `INDEXED BY` and multi-level static/ODO group [`HirDataItem`]s for M11 tests.
///
/// # Arguments
///
/// * `sub_sym` - Shared item [`SymbolId`].
/// * `a4` - 4-byte alphanumeric [`HirType`].
/// * `g_static` - 8-byte static group [`HirType`].
/// * `sp` - Source span.
fn build_s11_m11_data_items(
    sub_sym: SymbolId,
    a4: &HirType,
    g_static: &HirType,
    sp: SourceSpan,
) -> Vec<HirDataItem> {
    let idx_owned = mk_item(0, Some(sub_sym), 0, 8, HirType::Index, sp);
    let mut ls_tbl = mk_item(1, Some(sub_sym), 0, 8, a4.clone(), sp);
    ls_tbl.section = HirStorageSection::LocalStorage;
    ls_tbl.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: vec![DataItemId::new(0)],
    }];
    let idx_unowned = mk_item(2, Some(sub_sym), 8, 8, HirType::Index, sp);
    let mut ls_plain = mk_item(3, Some(sub_sym), 8, 4, a4.clone(), sp);
    ls_plain.section = HirStorageSection::LocalStorage;

    let mut grp_st = mk_item(4, Some(sub_sym), 16, 8, g_static.clone(), sp);
    grp_st.children = vec![DataItemId::new(5)];
    let mut ch_st = mk_item(5, Some(sub_sym), 16, 8, g_static.clone(), sp);
    ch_st.level = LevelNumber::Hierarchy(5);
    ch_st.parent = Some(DataItemId::new(4));
    ch_st.children = vec![DataItemId::new(6)];
    ch_st.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let mut gch_st = mk_item(6, Some(sub_sym), 16, 4, a4.clone(), sp);
    gch_st.level = LevelNumber::Hierarchy(10);
    gch_st.parent = Some(DataItemId::new(5));

    let mut grp_odo_ch = mk_item(7, Some(sub_sym), 24, 8, g_static.clone(), sp);
    grp_odo_ch.children = vec![DataItemId::new(8)];
    let mut ch_odo = mk_item(8, Some(sub_sym), 24, 8, a4.clone(), sp);
    ch_odo.level = LevelNumber::Hierarchy(5);
    ch_odo.parent = Some(DataItemId::new(7));
    ch_odo.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: Some(DataItemId::new(0)),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    vec![
        idx_owned,
        ls_tbl,
        idx_unowned,
        ls_plain,
        grp_st,
        ch_st,
        gch_st,
        grp_odo_ch,
        ch_odo,
    ]
}

/// Covers `lower_m11.rs`: whitespace-only `PROGRAM-ID`, `LOCAL-STORAGE` `INDEXED BY`, `place_has_dynamic_odo`, and `BY VALUE`/`BY CONTENT` `LENGTH OF`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn stage11_lower_m11_odo_length_and_local_index_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("m11e.cob"),
        String::from("       IDENTIFICATION DIVISION.\n       PROGRAM-ID. \"   \".\n"),
    )?;
    let sp = mk_span_at(fid, 0, 56);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("   ")?;
    let sub_sym = interner.intern("SUB")?;

    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let g_static = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let items = build_s11_m11_data_items(sub_sym, &a4, &g_static, sp);
    let pl_grp_st = mk_pl(4, 16, g_static.clone(), sp);
    let pl_grp_odo = mk_pl(7, 24, g_static, sp);
    let mut prog = mk_prog(psym, HirProgramFormatting::default(), items, sp);
    prog.entry_statements = vec![HirStmt::Call(Box::new(HirCallSpec {
        callee: HirExpr::Const {
            value: HirConstValue::Bytes(b"sub".to_vec()),
            span: sp,
        },
        args: vec![
            HirCallArg::ByContent(HirExpr::LengthOf(pl_grp_st.clone())),
            HirCallArg::ByContent(HirExpr::LengthOf(pl_grp_odo.clone())),
            HirCallArg::ByValue(HirExpr::LengthOf(pl_grp_st)),
            HirCallArg::ByValue(HirExpr::LengthOf(pl_grp_odo)),
        ],
        returning: HirCallReturning::ImplicitReturnCode,
        on_exception: Vec::new(),
        not_on_exception: Vec::new(),
        span: sp,
    }))];
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Builds a `FUNCTION TRIM` [`HirExpr::M12Call`] expression for Stage 11 M12 tests.
///
/// # Arguments
///
/// * `args` - Intrinsic argument list.
/// * `rm` - Optional post-call [`HirRefMod`].
/// * `return_ty` - Return [`HirType`].
/// * `loc_sym` - Location [`SymbolId`].
/// * `sp` - Source span.
fn mk_s11_trim_call(
    args: Vec<HirM12Arg>,
    rm: Option<HirRefMod>,
    return_ty: &HirType,
    loc_sym: SymbolId,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::Trim.to_abi_code(),
        },
        args,
        refmod: rm,
        return_ty: return_ty.clone(),
        location_sym: loc_sym,
        span: sp,
    }))
}

/// Locates the `National` and 8-byte `Alphanumeric` [`HirPlace`]s inside `prog`.
///
/// # Arguments
///
/// * `prog` - Target [`HirProgram`] to inspect.
fn find_s11_trim_places(prog: &HirProgram) -> (HirPlace, HirPlace) {
    let sp = prog.span;
    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let nat4 = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let nat_id = prog
        .data_items
        .iter()
        .find(|it| matches!(it.ty, HirType::National { .. }))
        .map_or(DataItemId::new(0), |it| it.id);
    let alp_id = prog
        .data_items
        .iter()
        .find(|it| matches!(it.ty, HirType::Alphanumeric { byte_len: 8, .. }))
        .map_or(DataItemId::new(0), |it| it.id);
    (
        mk_pl(nat_id.as_u32(), 0, nat4, sp),
        mk_pl(alp_id.as_u32(), 0, a8, sp),
    )
}

/// Builds the synthetic `DISPLAY` statement exercising all `TRIM` fast-path arms on `prog`.
///
/// # Arguments
///
/// * `prog` - Target [`HirProgram`] providing `National` and `Alphanumeric` item IDs.
/// * `syms` - `[lead_sym, trail_sym, both_sym, one_sym]`.
fn build_s11_m12_trim_display(prog: &HirProgram, syms: [SymbolId; 4]) -> HirStmt {
    let [lead_sym, trail_sym, both_sym, one_sym] = syms;
    let sp = prog.span;
    let (pl_nat, pl_alp) = find_s11_trim_places(prog);
    let a8 = pl_alp.effective_ty.clone();
    let one_e = mk_s11_dec_const(one_sym, ScaleFactor::ZERO, sp);
    let rm_one = Some(HirRefMod {
        offset: Box::new(one_e.clone()),
        length: Some(Box::new(one_e.clone())),
    });
    HirStmt::Display {
        operands: vec![
            mk_s11_trim_call(
                vec![HirM12Arg::RawStoragePlace(pl_nat)],
                None,
                &a8,
                lead_sym,
                sp,
            ),
            mk_s11_trim_call(
                vec![
                    HirM12Arg::RawStoragePlace(pl_alp.clone()),
                    HirM12Arg::Keyword(lead_sym),
                ],
                None,
                &a8,
                lead_sym,
                sp,
            ),
            mk_s11_trim_call(
                vec![
                    HirM12Arg::RawStoragePlace(pl_alp.clone()),
                    HirM12Arg::Keyword(trail_sym),
                ],
                None,
                &a8,
                lead_sym,
                sp,
            ),
            mk_s11_trim_call(
                vec![
                    HirM12Arg::RawStoragePlace(pl_alp.clone()),
                    HirM12Arg::Keyword(both_sym),
                ],
                rm_one,
                &a8,
                lead_sym,
                sp,
            ),
            mk_s11_trim_call(
                vec![HirM12Arg::RawStoragePlace(pl_alp), HirM12Arg::Expr(one_e)],
                None,
                &a8,
                lead_sym,
                sp,
            ),
        ],
        device: HirDisplayDevice::Stdout,
        advancing: HirAdvancing::AdvanceLine,
        span: sp,
    }
}

/// Covers `lower_m12.rs` `TRIM` fast-path branches (`National`, `Keyword("LEADING"|"TRAILING"|"BOTH")`, non-keyword, and `refmod`) plus `lower_m14.rs` `GcIsam`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn stage11_lower_m12_trim_and_m14_gcisam_edges() -> Result<()> {
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. S11M14.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-GC ASSIGN TO 'gc.idx'
        ORGANIZATION IS INDEXED
        ACCESS MODE IS SEQUENTIAL
        RECORD KEY IS R-K
        FILE STATUS IS WS-FS.
DATA DIVISION.
FILE SECTION.
FD F-GC.
01 R-REC.
   05 R-K PIC X(4).
WORKING-STORAGE SECTION.
01 WS-FS PIC XX.
01 WS-A PIC X(8) VALUE '  ab  '.
01 WS-N PIC N(4).
PROCEDURE DIVISION.
    OPEN OUTPUT F-GC.
    CLOSE F-GC.
    STOP RUN.
";
    let (sm, mut interner, mut hir) = compile_cobol_hir(src)?;
    let syms = [
        interner.intern("LEADING")?,
        interner.intern("TRAILING")?,
        interner.intern("BOTH")?,
        interner.intern("1")?,
    ];
    if let Some(prog) = hir.0.programs.first_mut() {
        if let Some(fc) = prog.files.first_mut() {
            fc.file_format_override = HirFileFormatOverride::GcIsam;
        }
        let disp = build_s11_m12_trim_display(prog, syms);
        prog.entry_statements.insert(0, disp);
    }
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    Ok(())
}

/// Builds a `Spaces`-backed [`HirStmt::DebugTrace`] hook at `span`.
///
/// # Arguments
///
/// * `txt` - Hook command or line text.
/// * `name` - Hook name payload.
/// * `span` - Source span.
fn mk_s11_debug_trace(txt: &str, name: &str, span: SourceSpan) -> HirStmt {
    HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: mk_decl_ref(),
        line_text: String::from(txt),
        name_text: String::from(name),
        subscripts: Vec::new(),
        contents: HirDebugContents::Spaces,
        span,
    }))
}

/// Covers `lower_m13.rs`: `preserve_quoted_entry_prof_payload`, `EV_CUR` bad int, `resolve_end_declaratives_line`, and `resolve_at_end_clause_line`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn stage11_lower_m13_prof_entry_and_trace_span_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let file_dbl = sm.add_file(
        String::from("edq.cob"),
        String::from("       ENTRY \"MyEnt\".\n"),
    )?;
    let file_sgl = sm.add_file(
        String::from("esq.cob"),
        String::from("       ENTRY 'SqEnt'.\n"),
    )?;
    let f_unq = sm.add_file(
        String::from("eunq.cob"),
        String::from("       ENTRY \"unterm\n"),
    )?;
    let f_eof = sm.add_file(String::from("eof.cob"), String::from("a\n"))?;
    let f_decl = sm.add_file(
        String::from("decl.cob"),
        String::from("       END-IF. END FOO. SEARCH ALL TBL.\n       SEARCH TBL END DISPLAY 1\n"),
    )?;

    let span_dbl = mk_span_at(file_dbl, 7, 10);
    let span_sgl = mk_span_at(file_sgl, 7, 10);
    let sp_unq = mk_span_at(f_unq, 7, 10);
    let sp_eof = mk_span_at(f_eof, 2, 0);
    let sp_decl = mk_span_at(f_decl, 0, 39);
    let sp_end_only = mk_span_at(f_decl, 40, 31);

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M13E")?;
    let mut prog = mk_prog(psym, HirProgramFormatting::default(), Vec::new(), span_dbl);
    prog.entry_statements = vec![
        mk_s11_debug_trace("__M13_RT__:PROF:REG:1", "S\tP\tMYENT", span_dbl),
        mk_s11_debug_trace("__M13_RT__:PROF:REG:1", "S\tP\tSQENT", span_sgl),
        mk_s11_debug_trace("__M13_RT__:PROF:REG:1", "S\tP\tUNTERM", sp_unq),
        mk_s11_debug_trace("__M13_RT__:PROF:REG:1", "S\tP\tEOF", sp_eof),
        mk_s11_debug_trace("__M13_RT__:TRACE:EV_CUR:bad", "ITEM", span_dbl),
        mk_s11_debug_trace("__M13_RT__:TRACE:MOD_ENTRY_DECL", "M13E", sp_decl),
        mk_s11_debug_trace(
            "__M13_RT__:TRACE:EV:3",
            "AT END",
            mk_span_at(f_decl, 24, 15),
        ),
        mk_s11_debug_trace("__M13_RT__:TRACE:EV:3", "AT END", sp_end_only),
    ];
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Covers `lower_m13.rs` `WithDebuggingMode` paragraph lowering with `PROF:ENTER` and numeric trace lines.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn stage11_lower_m13_with_debugging_mode_paragraphs() -> Result<()> {
    let mut sm = SourceMap::new();
    let file_dbl = sm.add_file(
        String::from("edq.cob"),
        String::from("       ENTRY \"MyEnt\".\n"),
    )?;
    let span_dbl = mk_span_at(file_dbl, 7, 10);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M13E")?;
    let mut dbg_prog = mk_prog(psym, HirProgramFormatting::default(), Vec::new(), span_dbl);
    dbg_prog.procedures = vec![
        coblang_hir::HirParagraph {
            id: ProcedureId::new(0),
            name: psym,
            kind: coblang_hir::HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: ProcedureId::new(0),
            statements: vec![mk_s11_debug_trace(
                "__M13_RT__:PROF:ENTER:0",
                "P0",
                span_dbl,
            )],
            span: span_dbl,
        },
        coblang_hir::HirParagraph {
            id: ProcedureId::new(1),
            name: psym,
            kind: coblang_hir::HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: ProcedureId::new(1),
            statements: vec![mk_s11_debug_trace("10", "P1", span_dbl)],
            span: span_dbl,
        },
    ];
    let dbg_mod = ResolvedHirModule(HirModule {
        programs: vec![dbg_prog],
        m13_units: vec![coblang_hir::HirM13UnitSpec {
            unit_id: ProgramUnitId::new(0),
            debugging_mode: coblang_hir::HirDebugCompileMode::WithDebuggingMode,
            debug_item: None,
            ec_declaratives: Vec::new(),
            file_debug_hooks: Vec::new(),
        }],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &dbg_mod, &sm, &interner)?;
    Ok(())
}
