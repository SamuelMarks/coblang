//! Split test slice `part2` for `hir_cov_suite`.

use super::*;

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
