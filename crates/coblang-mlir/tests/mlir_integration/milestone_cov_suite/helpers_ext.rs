//! Shared test helper functions `helpers_ext` for `milestone_cov_suite`.

use super::*;

/// Builds `__M13_RT__:TRACE:CONT:*` hooks across `READY`/`RESET`/`CONTINUE`/`MOVE` spans.
///
/// # Arguments
///
/// * `spans` - `&[sp_rdy, sp_rst, sp_cnt, sp_mov, sp_rdy_now, sp_rst_now]`.
pub(super) fn build_m13_trace_cont_hooks(spans: &[SourceSpan; 6]) -> Vec<HirStmt> {
    let [sp_rdy, sp_rst, sp_cnt, sp_mov, sp_rdy_now, sp_rst_now] = *spans;
    vec![
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rst,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_rst,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_cnt,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_cnt,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_mov,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rdy_now,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rst_now,
        ),
    ]
}

/// Builds `__M13_RT__:DUMP:*` and `__M13_RT__:MEM:*` hooks.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `sp_rdy` - Source span.
pub(super) fn build_m13_dump_and_mem_hooks(pl: &HirPlace, sp_rdy: SourceSpan) -> Vec<HirStmt> {
    vec![
        mk_dbg(
            "__M13_RT__:DUMP:ENTER:1",
            "\tJan 01",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:ENTER:0",
            "\tJan 01",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:LOC",
            "PAR-A\tMOVE",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:LEAVE",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:VAR:1:1:0",
            "WS-A",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:VAR:bad",
            "WS-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:OTHER",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:MEM:INIT",
            "WS-A",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:MEM:INIT",
            "WS-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg("__M13_RT__:MEM:CHECK", "", HirDebugContents::Spaces, sp_rdy),
        mk_dbg("__M13_RT__:MEM:OTHER", "", HirDebugContents::Spaces, sp_rdy),
    ]
}

/// Concatenates all M13 runtime control, profiling, trace, dump, and memory-check hooks.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `spans` - `&[sp_rdy, sp_rst, sp_cnt, sp_mov, sp_ntr, sp_rdy_now, sp_rst_now]`.
pub(super) fn build_all_m13_hooks(pl: &HirPlace, spans: &[SourceSpan; 7]) -> Vec<HirStmt> {
    let [
        sp_rdy,
        sp_rst,
        sp_cnt,
        sp_mov,
        sp_ntr,
        sp_rdy_now,
        sp_rst_now,
    ] = *spans;
    let mut hooks = build_m13_flow_and_sec_exit_hooks(pl, sp_rdy, sp_ntr);
    hooks.extend(build_m13_sync_io_and_ec_hooks(pl, sp_rdy));
    hooks.extend(build_m13_prof_hooks(sp_rdy));
    hooks.extend(build_m13_trace_event_hooks(sp_rdy, sp_ntr));
    hooks.extend(build_m13_trace_cont_hooks(&[
        sp_rdy, sp_rst, sp_cnt, sp_mov, sp_rdy_now, sp_rst_now,
    ]));
    hooks.extend(build_m13_dump_and_mem_hooks(pl, sp_rdy));
    hooks
}

/// Registers the M13 `$SET TRACE` fixture in `sm` and returns all 7 statement [`SourceSpan`]s.
///
/// # Arguments
///
/// * `sm` - Target [`SourceMap`].
///
/// # Errors
///
/// Returns `CoblangError` if `SourceMap::add_file` fails.
pub(super) fn build_m13_hook_spans(sm: &mut SourceMap) -> Result<[SourceSpan; 7]> {
    let src_text = "      $SET FOO TRACE\n      $set trace\n      $Set trace\n      *c\n       READY TRACE.\n       RESET TRACE.\n       CONTINUE.\n       MOVE A TO B.\n       READY NOW.\n       RESET NOW.\n      $SET NOTRACE\n       CONTINUE.";
    let fid = sm.add_file(String::from("dir/m13h.cob"), String::from(src_text))?;
    let span_at = |needle: &str| {
        let off = u32::try_from(src_text.find(needle).unwrap_or(0)).unwrap_or(0);
        SourceSpan::new(
            fid,
            ByteOffset::new(off),
            ByteLength::new(8),
            ExpansionId::ROOT,
        )
    };
    let ntr_off = u32::try_from(src_text.rfind("CONTINUE").unwrap_or(0)).unwrap_or(0);
    let sp_ntr = SourceSpan::new(
        fid,
        ByteOffset::new(ntr_off),
        ByteLength::new(8),
        ExpansionId::ROOT,
    );
    Ok([
        span_at("READY TRACE"),
        span_at("RESET TRACE"),
        span_at("CONTINUE"),
        span_at("MOVE A"),
        sp_ntr,
        span_at("READY NOW"),
        span_at("RESET NOW"),
    ])
}

/// Builds the synthetic [`HirProgram`] for 4-byte `HirType::Index` and `HasDynamicOdo` init-plan tests.
///
/// # Arguments
///
/// * `psym` - Program and item [`SymbolId`].
/// * `two_sym` - Decimal `"2"` [`SymbolId`].
/// * `odo_grp_ty` - `HasDynamicOdo` group [`HirType`].
/// * `sp` - Source span.
pub(super) fn build_storage_init_edge_prog(
    psym: SymbolId,
    two_sym: SymbolId,
    odo_grp_ty: &HirType,
    sp: SourceSpan,
) -> HirProgram {
    let mut idx_def = mk_ws_item(0, Some(psym), 0, 4, HirType::Index, sp);
    idx_def.total_byte_size = 4;
    let mut idx_val = mk_ws_item(1, Some(psym), 0, 4, HirType::Index, sp);
    idx_val.initial_value = Some(HirConstValue::Decimal {
        text: two_sym,
        scale: ScaleFactor::ZERO,
        sign: HirDecimalSign::UnsignedOrEmbedded,
    });

    let mut g_no_val = mk_ws_item(2, Some(psym), 0, 8, odo_grp_ty.clone(), sp);
    g_no_val.initial_value = None;

    let mut g_bdd = mk_ws_item(3, Some(psym), 0, 8, odo_grp_ty.clone(), sp);
    g_bdd.initial_value = Some(HirConstValue::Bytes(vec![b'A', b'B']));
    g_bdd.children = vec![DataItemId::new(4)];
    let mut ch_bdd = mk_ws_item(4, Some(psym), 0, 4, HirType::Index, sp);
    ch_bdd.level = LevelNumber::Hierarchy(5);
    ch_bdd.parent = Some(DataItemId::new(3));
    let sib = mk_ws_item(5, Some(psym), 0, 8, HirType::Index, sp);

    let mut g_unb = mk_ws_item(6, Some(psym), 0, 8, odo_grp_ty.clone(), sp);
    g_unb.initial_value = Some(HirConstValue::Bytes(vec![b'X']));
    g_unb.children = vec![DataItemId::new(7)];
    let mut ch_unb = mk_ws_item(7, Some(psym), 0, 4, HirType::Index, sp);
    ch_unb.level = LevelNumber::Hierarchy(5);
    ch_unb.parent = Some(DataItemId::new(6));
    ch_unb.dimensions = vec![HirOccursDim {
        min: 0,
        max: u32::MAX,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];

    empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        vec![
            idx_def, idx_val, g_no_val, g_bdd, ch_bdd, sib, g_unb, ch_unb,
        ],
        sp,
    )
}

/// Builds a native-endian `BinaryInt` [`HirPlace`] for Phase 3 `opt_fastpath` tests.
///
/// # Arguments
///
/// * `bw` - Byte width.
/// * `digs` - `PIC` digit count.
/// * `scale` - Decimal scale factor.
/// * `sign` - [`Signedness`].
/// * `trunc` - [`TruncationPolicy`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
pub(super) fn mk_phase3_bin_place(
    bw: u8,
    digs: u8,
    scale: i16,
    sign: Signedness,
    trunc: TruncationPolicy,
    sp: SourceSpan,
) -> Result<HirPlace> {
    Ok(mk_place(
        0,
        0,
        HirType::BinaryInt {
            byte_width: bw,
            digits: DigitCount::try_new(digs)?,
            scale: ScaleFactor::try_new(scale)?,
            sign,
            endian: BinaryEndianness::Native,
            trunc,
        },
        sp,
    ))
}

/// Builds an [`HirExpr::M12Call`] node for Phase 3 and Phase 4 fast-path planner tests.
///
/// # Arguments
///
/// * `callee` - [`HirM12Callee`] target.
/// * `args` - Call arguments.
/// * `refmod` - Optional post-call [`HirRefMod`].
/// * `return_ty` - Return [`HirType`].
/// * `location_sym` - Location [`SymbolId`].
/// * `sp` - Source span.
pub(super) fn mk_m12_expr(
    callee: HirM12Callee,
    args: Vec<HirM12Arg>,
    refmod: Option<HirRefMod>,
    return_ty: &HirType,
    location_sym: SymbolId,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee,
        args,
        refmod,
        return_ty: return_ty.clone(),
        location_sym,
        span: sp,
    }))
}

/// Builds an unscaled native `FullBinaryRange` `BinaryInt` [`HirPlace`].
///
/// # Arguments
///
/// * `bw` - Byte width.
/// * `digs` - `PIC` digit count.
/// * `sign` - [`Signedness`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` fails.
pub(super) fn mk_full_bin_place(
    bw: u8,
    digs: u8,
    sign: Signedness,
    sp: SourceSpan,
) -> Result<HirPlace> {
    mk_phase3_bin_place(bw, digs, 0, sign, TruncationPolicy::FullBinaryRange, sp)
}

/// Builds synthetic HIR subscript expressions (`ZERO`, negative, 19-digit, and `M12Call` guard variants).
///
/// # Arguments
///
/// * `syms` - `[sym_neg2, sym_19d, sym_udf, sym_loc]`.
/// * `sp` - Source span.
pub(super) fn build_phase3_synthetic_subscript_exprs(
    syms: [SymbolId; 4],
    sp: SourceSpan,
) -> Vec<HirExpr> {
    let [sym_neg2, sym_19d, sym_udf, sym_loc] = syms;
    let one_c = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let neg_c = mk_dec_const(sym_neg2, ScaleFactor::ZERO, HirDecimalSign::Negative, sp);
    let big_c = mk_dec_const(
        sym_19d,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mod_callee = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let a2 = HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    };
    let m12_rm = mk_m12_expr(
        mod_callee.clone(),
        vec![
            HirM12Arg::Expr(one_c.clone()),
            HirM12Arg::Expr(one_c.clone()),
        ],
        Some(HirRefMod {
            offset: Box::new(one_c.clone()),
            length: None,
        }),
        &a2,
        sym_loc,
        sp,
    );
    let m12_1arg = mk_m12_expr(
        mod_callee,
        vec![HirM12Arg::Expr(one_c.clone())],
        None,
        &HirType::Index,
        sym_loc,
        sp,
    );
    let m12_udf = mk_m12_expr(
        HirM12Callee::UserDefined {
            external_name: sym_udf,
        },
        Vec::new(),
        None,
        &HirType::Index,
        sym_loc,
        sp,
    );
    vec![one_c, neg_c, big_c, m12_rm, m12_1arg, m12_udf]
}

/// Builds the [`HirProgram`] fixture for Phase 4 `fast_decimal` load/store/expr classification tests.
///
/// # Arguments
///
/// * `psym` - Program [`SymbolId`].
/// * `sp` - Source span.
pub(super) fn build_phase4_domain_prog(psym: SymbolId, sp: SourceSpan) -> HirProgram {
    use coblang_hir::{
        HirParamLengthMode, HirParamOptionality, HirParamSource, HirPassingMode, HirUsingParam,
    };

    let mut prog = empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        Vec::new(),
        sp,
    );
    prog.pic_l_depending
        .insert(DataItemId::new(90), (DataItemId::new(0), 1));
    prog.using_params.push(HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::AnyLength,
        item: DataItemId::new(91),
        span: sp,
    });
    prog.using_params.push(HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::Fixed,
        item: DataItemId::new(92),
        span: sp,
    });
    prog
}

/// Builds a binary [`HirExpr::Binary`] node.
///
/// # Arguments
///
/// * `op` - [`HirBinOp`] operator.
/// * `lhs` - Left operand expression.
/// * `rhs` - Right operand expression.
/// * `sp` - Source span.
pub(super) fn mk_bin_expr(op: HirBinOp, lhs: HirExpr, rhs: HirExpr, sp: SourceSpan) -> HirExpr {
    HirExpr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        span: sp,
    }
}

/// Builds a `StandardComp3` `PackedDecimal` [`HirPlace`].
///
/// # Arguments
///
/// * `id_num` - Target item numeric ID.
/// * `digits` - `PIC` digit count.
/// * `scale` - Decimal scale factor.
/// * `sign` - [`Signedness`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
pub(super) fn mk_c3_place(
    id_num: u32,
    digits: u8,
    scale: i16,
    sign: Signedness,
    sp: SourceSpan,
) -> Result<HirPlace> {
    Ok(mk_place(
        id_num,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(digits)?,
            scale: ScaleFactor::try_new(scale)?,
            sign,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        sp,
    ))
}

/// Builds an unsigned `RetainZero` `ZonedDecimal` [`HirPlace`].
///
/// # Arguments
///
/// * `id_num` - Target item numeric ID.
/// * `digits` - `PIC` digit count.
/// * `scale` - Decimal scale factor.
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
pub(super) fn mk_unsigned_zoned_place(
    id_num: u32,
    digits: u8,
    scale: i16,
    sp: SourceSpan,
) -> Result<HirPlace> {
    Ok(mk_place(
        id_num,
        0,
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(digits)?,
            scale: ScaleFactor::try_new(scale)?,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    ))
}

/// Injects synthetic `NumericEdited` fallback `MOVE` targets (`expected_byte_len != byte_len` and empty `edit_ops`).
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Scratch working-storage item numeric ID.
/// * `z_expr` - Constant `0` source expression.
pub(super) fn inject_phase5_numeric_edited_edge_stmts(
    p0: &mut HirProgram,
    ws_idx_u32: u32,
    z_expr: &HirExpr,
) {
    let sp = p0.span;
    let bad_ne_pl = mk_place(
        ws_idx_u32,
        0,
        HirType::NumericEdited {
            byte_len: 99,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            edit_ops: vec![coblang_hir::PicEditOp::DigitSlot],
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    let unsup_ne_pl = mk_place(
        ws_idx_u32,
        0,
        HirType::NumericEdited {
            byte_len: 1,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            edit_ops: Vec::new(),
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    for ne_dst in [bad_ne_pl, unsup_ne_pl] {
        p0.entry_statements.insert(
            0,
            HirStmt::Move {
                src: z_expr.clone(),
                dst: ne_dst,
                span: sp,
            },
        );
    }
}

/// Injects `pic_l_depending` (`WS-C6`) and 18-byte constant `RefMod` (`WS-C20`) alpha comparison edges.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Depending-on item numeric ID.
/// * `one_expr` - Constant `1` expression.
/// * `sym_18` - Interned `"18"` [`SymbolId`].
pub(super) fn inject_phase5_picl_and_c20_refmod_stmts(
    p0: &mut HirProgram,
    ws_idx_u32: u32,
    one_expr: &HirExpr,
    sym_18: SymbolId,
) {
    let sp = p0.span;
    if let Some(c6_it) = p0
        .data_items
        .iter()
        .find(|it| {
            it.section == HirStorageSection::WorkingStorage
                && matches!(it.ty, HirType::Alphanumeric { byte_len: 6, .. })
        })
        .cloned()
    {
        let c6_id = c6_it.id;
        p0.pic_l_depending
            .insert(c6_id, (DataItemId::new(ws_idx_u32), 6));
        let mut r_picl = mk_place(c6_id.as_u32(), 0, c6_it.ty, sp);
        r_picl.refmod = Some(HirRefMod {
            offset: Box::new(one_expr.clone()),
            length: Some(Box::new(one_expr.clone())),
        });
        p0.entry_statements.insert(
            0,
            HirStmt::If {
                cond: coblang_hir::HirCondition::Compare {
                    op: coblang_hir::HirRelOp::Eq,
                    lhs: HirExpr::Place(r_picl),
                    rhs: HirExpr::Const {
                        value: HirConstValue::Bytes(vec![b'A']),
                        span: sp,
                    },
                },
                then_body: Vec::new(),
                else_body: Vec::new(),
                span: sp,
            },
        );
    }
    if let Some(c20_it) = p0
        .data_items
        .iter()
        .find(|it| {
            it.section == HirStorageSection::WorkingStorage
                && matches!(it.ty, HirType::Alphanumeric { byte_len: 20, .. })
        })
        .cloned()
    {
        let mut r20 = mk_place(c20_it.id.as_u32(), 0, c20_it.ty, sp);
        r20.refmod = Some(HirRefMod {
            offset: Box::new(one_expr.clone()),
            length: Some(Box::new(mk_dec_const(
                sym_18,
                ScaleFactor::ZERO,
                HirDecimalSign::UnsignedOrEmbedded,
                sp,
            ))),
        });
        p0.entry_statements.insert(
            0,
            HirStmt::If {
                cond: coblang_hir::HirCondition::Compare {
                    op: coblang_hir::HirRelOp::Eq,
                    lhs: HirExpr::Place(r20),
                    rhs: HirExpr::Const {
                        value: HirConstValue::Bytes(vec![b'X']),
                        span: sp,
                    },
                },
                then_body: Vec::new(),
                else_body: Vec::new(),
                span: sp,
            },
        );
    }
}

/// Prepends an empty-body `IF lhs_pl = '<byte>'` statement onto `p0.entry_statements`.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `lhs_pl` - Left-hand [`HirPlace`] operand.
/// * `byte` - Single-byte RHS literal value.
pub(super) fn prepend_eq_byte_if(p0: &mut HirProgram, lhs_pl: HirPlace, byte: u8) {
    let sp = p0.span;
    p0.entry_statements.insert(
        0,
        HirStmt::If {
            cond: coblang_hir::HirCondition::Compare {
                op: coblang_hir::HirRelOp::Eq,
                lhs: HirExpr::Place(lhs_pl),
                rhs: HirExpr::Const {
                    value: HirConstValue::Bytes(vec![byte]),
                    span: sp,
                },
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    );
}

/// Injects out-of-bounds, fractional, dynamic-length, non-decimal, and `BOUND_REF_MOD` `RefMod` comparisons on `WS-C8`.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Scratch index place item ID.
/// * `exprs` - `&[z_expr, one_expr, frac_expr, n99_expr]`.
pub(super) fn inject_phase5_c8_refmod_edge_stmts(
    p0: &mut HirProgram,
    ws_idx_u32: u32,
    exprs: &[HirExpr; 4],
) {
    let [z_expr, one_expr, frac_expr, n99_expr] = exprs;
    let sp = p0.span;
    if let Some(c8_it) = p0
        .data_items
        .iter()
        .find(|it| {
            it.section == HirStorageSection::WorkingStorage
                && matches!(it.ty, HirType::Alphanumeric { byte_len: 8, .. })
        })
        .cloned()
    {
        let idx_e = HirExpr::Place(mk_place(ws_idx_u32, 0, HirType::Index, sp));
        for (o_e, l_e, mask) in [
            (
                z_expr.clone(),
                Some(n99_expr.clone()),
                ExceptionCheckMask::NONE,
            ),
            (n99_expr.clone(), None, ExceptionCheckMask::NONE),
            (
                one_expr.clone(),
                Some(z_expr.clone()),
                ExceptionCheckMask::NONE,
            ),
            (
                one_expr.clone(),
                Some(n99_expr.clone()),
                ExceptionCheckMask::NONE,
            ),
            (frac_expr.clone(), None, ExceptionCheckMask::NONE),
            (
                one_expr.clone(),
                Some(idx_e.clone()),
                ExceptionCheckMask::NONE,
            ),
            (
                HirExpr::Const {
                    value: HirConstValue::Bytes(vec![b'A']),
                    span: sp,
                },
                None,
                ExceptionCheckMask::NONE,
            ),
            (idx_e, None, ExceptionCheckMask::BOUND_REF_MOD),
        ] {
            let mut rpl = mk_place(c8_it.id.as_u32(), 0, c8_it.ty.clone(), sp);
            rpl.check_mask = mask;
            rpl.refmod = Some(HirRefMod {
                offset: Box::new(o_e),
                length: l_e.map(Box::new),
            });
            prepend_eq_byte_if(p0, rpl, b'X');
        }
    }
}

/// Mutates `p0` to `HirInternalCharset::Ebcdic` and adds `__COBLANG_NO_FAST_COMPARE` to test fallback lowering.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Scratch working-storage item numeric ID.
/// * `no_fast_sym` - Interned `"__COBLANG_NO_FAST_COMPARE"` [`SymbolId`].
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
pub(super) fn inject_phase5_ebcdic_no_fast_cmp_variant(
    p0: &mut HirProgram,
    ws_idx_u32: u32,
    no_fast_sym: SymbolId,
) -> Result<()> {
    p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
    let next_id = u32::try_from(p0.data_items.len()).unwrap_or(0);
    p0.data_items.push(mk_ws_item(
        next_id,
        Some(no_fast_sym),
        0,
        1,
        HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        },
        p0.span,
    ));
    let lhs_pl = mk_c3_place(ws_idx_u32, 5, 2, Signedness::Signed, p0.span)?;
    p0.entry_statements.insert(
        0,
        HirStmt::If {
            cond: coblang_hir::HirCondition::Compare {
                op: coblang_hir::HirRelOp::Eq,
                lhs: HirExpr::Place(lhs_pl),
                rhs: HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Zero),
                    span: p0.span,
                },
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: p0.span,
        },
    );
    Ok(())
}
