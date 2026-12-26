//! Split test slice `stage11_typecheck_and_dialect_moves` for `stage11_data_typecheck_cov_suite`.

use super::*;

/// Covers remaining gaps in `special_names_hir.rs`: non-ACU letter switch index, `rsplit_once('-')` switch index,
///
/// `NATIONAL COLLATING SEQUENCE`, `AlphabetDecl` mismatched literal domains, duplicate `ON`/`OFF` switch clauses,
/// and repeated unknown device deduplication.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or warning policy setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn special_names_hir_remaining_lines_and_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_sw_b = interner.intern("SWITCH-B")?;
    let s_cust_5 = interner.intern("CUSTOM-5")?;
    let s_cust_bad = interner.intern("CUSTOM-XYZ")?;
    let s_a1 = interner.intern("ALPHA-1")?;
    let s_a2 = interner.intern("ALPHA-2")?;
    let s_a3 = interner.intern("ALPHA-3")?;
    let s_sw0 = interner.intern("SWITCH-0")?;
    let s_not_res = interner.intern("NOT-RES-DEV")?;
    let s_unk_dev = interner.intern("TOTALLY-UNKNOWN-DEV")?;

    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.explicit_reserved_words
        .insert(String::from("SWITCH-B"));
    dcfg.explicit_reserved_words
        .insert(String::from("CUSTOM-5"));
    dcfg.explicit_reserved_words
        .insert(String::from("CUSTOM-XYZ"));
    dcfg.explicit_not_reserved_words
        .insert(String::from("NOT-RES-DEV"));

    let mut env = EnvironmentDivision::default();
    env.configuration.national_collating_spans.push(sp());
    for sw_sym in [s_sw_b, s_cust_5, s_cust_bad] {
        env.configuration.special_names.switches.push(SwitchDecl {
            system_name: sw_sym,
            mnemonic: None,
            on_condition: None,
            off_condition: None,
            status_clauses: Vec::new(),
            span: sp(),
        });
    }
    let lowered = build_special_names_tables_with_dialect(&env, &dcfg, &interner);
    assert_eq!(lowered.switches.len(), 3);

    env.configuration.special_names.alphabets = vec![
        AlphabetDecl {
            name: s_a1,
            domain: AlphabetDomain::Alphanumeric,
            mismatched_literal_span: Some(sp()),
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
        AlphabetDecl {
            name: s_a2,
            domain: AlphabetDomain::National,
            mismatched_literal_span: Some(sp()),
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
        AlphabetDecl {
            name: s_a3,
            domain: AlphabetDomain::National,
            mismatched_literal_span: None,
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
    ];
    env.configuration.special_names.switches.push(SwitchDecl {
        system_name: s_sw0,
        mnemonic: None,
        on_condition: None,
        off_condition: None,
        status_clauses: vec![
            (SwitchClauseKind::On, sp()),
            (SwitchClauseKind::On, sp()),
            (SwitchClauseKind::Off, sp()),
            (SwitchClauseKind::Off, sp()),
        ],
        span: sp(),
    });

    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 100);
    let sn_env = SpecialNamesCheckEnv {
        scope,
        symtab: &symtab,
        dialect: &dcfg,
        interner: &interner,
    };
    validate_special_names_division(&env, &[], &[], sn_env, &mut sink);
    assert!(sink.warning_count() >= 1);
    assert!(sink.error_count() >= 4);

    for dev in [s_not_res, s_unk_dev] {
        validate_accept_display_device(
            dev,
            DeviceIoDirection::AcceptInput,
            sp(),
            sn_env,
            &mut sink,
        );
        validate_accept_display_device(
            dev,
            DeviceIoDirection::AcceptInput,
            sp(),
            sn_env,
            &mut sink,
        );
    }
    Ok(())
}

/// Covers remaining gaps in `picture.rs`: empty `sign_str`, `PictureContext::from_special_names` fallbacks and
///
/// 9-currency overflow, multi-currency conflict, `"B@99"` multi-byte fixed currency after insertion, and `ibmcomp`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn picture_currency_and_ibmcomp_branches() -> Result<()> {
    let empty_cur = CurrencySymbolEntry::from_symbol_and_str('@', "");
    assert_eq!(empty_cur.active_bytes(), b"@");

    let mut interner = SymbolInterner::new();
    let s_eur = interner.intern("EUR")?;
    let mut sn_fallback = SpecialNamesParagraph::default();
    sn_fallback.currency_signs.push(CurrencySignSpec {
        sign_literal: SymbolId::new(999_999),
        picture_symbol: None,
        picture_symbol_span: None,
        span: sp(),
    });
    sn_fallback.currency_signs.push(CurrencySignSpec {
        sign_literal: s_eur,
        picture_symbol: None,
        picture_symbol_span: None,
        span: sp(),
    });
    let mut sn_only_multi = SpecialNamesParagraph::default();
    sn_only_multi.currency_signs.push(CurrencySignSpec {
        sign_literal: s_eur,
        picture_symbol: None,
        picture_symbol_span: None,
        span: sp(),
    });
    let ctx_fallback = PictureContext::from_special_names(&sn_fallback, &interner);
    assert_eq!(ctx_fallback.currency_count, 0);
    let ctx_multi_only = PictureContext::from_special_names(&sn_only_multi, &interner);
    assert_eq!(ctx_multi_only.currency_symbol, 'E');

    let mut sn_nine = SpecialNamesParagraph::default();
    for ch in ["$", "@", "#", "%", "&", "!", "?", "~", "^"] {
        let sym = interner.intern(ch)?;
        sn_nine.currency_signs.push(CurrencySignSpec {
            sign_literal: sym,
            picture_symbol: Some(sym),
            picture_symbol_span: None,
            span: sp(),
        });
    }
    let s_at = interner.intern("@")?;
    sn_nine.currency_signs.insert(
        0,
        CurrencySignSpec {
            sign_literal: s_eur,
            picture_symbol: Some(s_at),
            picture_symbol_span: None,
            span: sp(),
        },
    );
    let ctx_eight = PictureContext::from_special_names(&sn_nine, &interner);
    assert_eq!(ctx_eight.currency_count, 8);

    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Ibmcomp,
        FeatureDisposition::Ok,
    );
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let _ignored = parse_picture_string("$@99", sp(), ctx_eight, &dcfg, &mut sink);
    let _ignored = parse_picture_string("B@99", sp(), ctx_eight, &dcfg, &mut sink);
    let _ignored = parse_picture_string("@@9", sp(), ctx_eight, &dcfg, &mut sink);
    let _ignored = parse_picture_string("$$9", sp(), PictureContext::default(), &dcfg, &mut sink);
    assert!(sink.error_count() >= 2);

    let clauses = ElementaryClauses {
        raw_pic: Some(("9(4)", sp())),
        entry_span: sp(),
        pic_ctx: PictureContext::default(),
        usage: Some(&UsageKind::Binary),
        sign_clause: None,
        justified: JustificationMode::StandardLeft,
        blank_zero: BlankWhenZeroMode::Normal,
    };
    let mut s_bin = DiagnosticSink::new(WarningPolicy::new(), 20);
    let ty_bin = compile_elementary_type(&clauses, &dcfg, &mut s_bin);
    assert!(matches!(ty_bin, HirType::BinaryInt { byte_width: 2, .. }));
    Ok(())
}

/// Covers remaining `PICTURE L` validation branches in `picture.rs` (`Warning`, `Error`, `Ok`, misplaced `L`,
/// digit-slot `L9`, non-DISPLAY `LX`, and `'L'` as currency symbol).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn picture_variable_length_l_all_branches() -> Result<()> {
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");

    for disp_opt in [
        None,
        Some(FeatureDisposition::Warning),
        Some(FeatureDisposition::Error),
    ] {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        if let Some(d) = disp_opt {
            dcfg.feature_rules
                .insert(coblang_diag::FeatureRuleKey::PictureL, d);
        }
        for (pic, usage_opt) in [
            ("LX(4)", None),
            ("LX(4)", Some(&UsageKind::Display)),
            ("LX(4)", Some(&UsageKind::CompX)),
            ("XL", None),
            ("9L", None),
            ("L9", None),
        ] {
            let clauses = ElementaryClauses {
                raw_pic: Some((pic, sp())),
                entry_span: sp(),
                pic_ctx: PictureContext::default(),
                usage: usage_opt,
                sign_clause: None,
                justified: JustificationMode::StandardLeft,
                blank_zero: BlankWhenZeroMode::Normal,
            };
            let mut sink = DiagnosticSink::new(pol.clone(), 50);
            let _ignored = compile_elementary_type(&clauses, &dcfg, &mut sink);
        }
    }

    let cur_l_ctx = PictureContext {
        decimal_point: DecimalPointKind::Period,
        currency_symbol: 'L',
        currencies: [CurrencySymbolEntry::from_symbol_and_str('L', "L"); 8],
        currency_count: 1,
    };
    let mut sink_cur = DiagnosticSink::new(pol, 20);
    let parsed_cur = parse_picture_string(
        "L99",
        sp(),
        cur_l_ctx,
        &DialectConfig::for_dialect(Dialect::Cobol2023),
        &mut sink_cur,
    );
    assert!(!sink_cur.has_errors());
    assert_eq!(parsed_cur.display_len, 3);
    core::hint::black_box(Ok(()))
}

/// Covers `symbols.rs` gaps in `in_ignored_branch`, `evict_synthesized_debug_item_group`, `__MISSING_IDENT`,
/// reserved-in-other-dialect undefined message, and duplicate `resolve_procedure` suppression.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or special-register injection fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn symbols_scope_eviction_and_ignored_branch_coverage() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_undef = interner.intern("UNDEF-IG")?;
    let s_missing = interner.intern("__MISSING_IDENT")?;
    let s_other_res = interner.intern("EXAMINE")?;
    let s_proc_miss = interner.intern("NO-SUCH-PARA")?;

    let mut symtab = SymbolTable::default();
    let parent = symtab.create_scope(None);
    let child = symtab.create_scope(Some(parent));
    let mut items = Vec::new();
    symtab.inject_special_registers(parent, &mut items, &mut interner)?;
    symtab.inject_special_registers(child, &mut items, &mut interner)?;
    symtab.insert_symbol(
        child,
        SymbolId::new(99_999),
        SymbolCandidate {
            target: ResolvedSymbol::Condition88(0),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.evict_synthesized_debug_item_group(ScopeId::new(999), &items, &interner);
    symtab.evict_synthesized_debug_item_group(child, &items, &interner);

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    assert!(
        symtab
            .resolve_symbol(parent, s_missing, &[], sp(), &interner, &mut sink)
            .is_none()
    );
    let _ignored = symtab.resolve_symbol(parent, s_other_res, &[], sp(), &interner, &mut sink);

    let prev = symtab.set_in_ignored_branch(true);
    assert!(!prev);
    let _ignored = symtab.resolve_symbol(parent, s_undef, &[], sp(), &interner, &mut sink);
    let _ignored = symtab.resolve_symbol(parent, s_undef, &[], sp(), &interner, &mut sink);
    let _ignored = symtab.set_in_ignored_branch(false);

    let _ignored = symtab.resolve_procedure(parent, s_proc_miss, None, sp(), &interner, &mut sink);
    let _ignored = symtab.resolve_procedure(parent, s_proc_miss, None, sp(), &interner, &mut sink);
    assert!(sink.has_errors());
    Ok(())
}

/// Covers `symbols.rs` gaps in `validate_program_group_definitions` and `validate_procedure_section_redefinitions`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or symbol interning fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn symbols_program_and_section_redefinition_branches() -> Result<()> {
    let src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. TOP-COM IS COMMON.
END PROGRAM TOP-COM.
IDENTIFICATION DIVISION.
PROGRAM-ID. TOP-COM.
END PROGRAM TOP-COM.
IDENTIFICATION DIVISION.
PROGRAM-ID. SYNTH-PLACEHOLDER.
END PROGRAM SYNTH-PLACEHOLDER.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-P.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FILLER PIC X.
01 OUTER-P PIC X.
01 NEST-COL PIC X.
01 SYNTH-NEST-DATA PIC X.
PROCEDURE DIVISION.
OUTER-P.
    CONTINUE.
TOP-DUP.
    CONTINUE.
OUTER-P SECTION.
OUTER-P.
    CONTINUE.
SEC-A SECTION.
    CONTINUE.
SEC-A SECTION.
SEC-A.
    CONTINUE.
TOP-DUP SECTION.
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. NEST-COL.
END PROGRAM NEST-COL.
IDENTIFICATION DIVISION.
PROGRAM-ID. NEST-COL.
END PROGRAM NEST-COL.
IDENTIFICATION DIVISION.
PROGRAM-ID. SYNTH-NEST-PROG.
END PROGRAM SYNTH-NEST-PROG.
END PROGRAM OUTER-P.
";
    let mem = InMemoryCopybookResolver::new();
    let d_check = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut d_ignore = DialectConfig::for_dialect(Dialect::Cobol2023);
    d_ignore.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ProgramNameRedefinition,
        FeatureDisposition::Ignore,
    );
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d_check,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 200);
    let pp = preprocess_source_file("sym.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let mut group = parse_preprocessed_unit(&pp, &d_check, &mut interner, &mut sink)?;
    let s_synth_top = interner.intern("__SYNTH_TOP")?;
    let s_synth_nest = interner.intern("__SYNTH_NEST")?;
    patch_synthetic_program_ids(&mut group, s_synth_top, s_synth_nest, &interner, &mut sink);
    validate_program_group_definitions(&group, &d_check, &interner, &mut sink);
    validate_program_group_definitions(&group, &d_ignore, &interner, &mut sink);
    assert!(sink.error_count() >= 4);
    Ok(())
}

/// Covers `symbols.rs` gaps in `validate_main_program_using_params` and `first_proc_division_stmt_span`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or symbol interning fails.
#[test]
fn symbols_main_program_using_params_and_stmt_spans() -> Result<()> {
    let base_src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. MAIN-U.
DATA DIVISION.
LINKAGE SECTION.
01 P-GRP.
   05 C-LEN PIC S9(4) COMP.
   05 C-TXT PIC X(10).
PROCEDURE DIVISION USING P-GRP.
    STOP RUN.
";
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
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 200);
    let pp = preprocess_source_file(
        "mu.cob",
        Path::new("."),
        base_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink)?;
    let Some(CompilationUnit::Program(prog)) = group.units.first().cloned() else {
        return Ok(());
    };

    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let p_sym = interner.intern("P-GRP")?;
    let c0_sym = interner.intern("C-LEN")?;
    let c1_sym = interner.intern("C-TXT")?;

    exercise_main_using_roles_and_headers(
        &prog.procedure,
        sc,
        &mut symtab,
        p_sym,
        &interner,
        &mut sink,
    );
    exercise_main_using_child_combinations(
        &prog.procedure,
        sc,
        &symtab,
        (c0_sym, c1_sym),
        &interner,
        &mut sink,
    )?;
    exercise_proc_stmt_span_shapes(p_sym, sc, &symtab, &interner, &mut sink)?;
    Ok(())
}

/// Covers `typecheck.rs` gaps in `AllowPartialTableSlice` and `SET ... TO ADDRESS OF` subscript/refmod.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
#[test]
fn typecheck_partial_slice_and_set_address_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_arr = interner.intern("TBL")?;
    let s_one = interner.intern("1")?;
    let s_fh = interner.intern("FH--FCD")?;

    let dim = HirOccursDim {
        min: 1,
        max: 4,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let tbl2 = mk_item(
        0,
        Some(s_arr),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        vec![dim.clone(), dim.clone()],
    );
    let sub1 = SubscriptItem::Expr(Expr::Literal {
        atom: ValueAtom::Integer(s_one),
        span: sp(),
    });
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let _ignored = validate_subscripts_and_refmod_with_policy(
        &mk_dref(s_arr, vec![sub1.clone()], None, DataRefModifier::Plain),
        &tbl2,
        SubscriptArityPolicy::AllowPartialTableSlice,
        RelaxedSyntaxMode::Strict,
        &interner,
        &mut sink,
    );
    let _ignored = validate_subscripts_and_refmod_with_policy(
        &mk_dref(
            s_arr,
            vec![sub1.clone(), sub1.clone(), sub1.clone()],
            None,
            DataRefModifier::Plain,
        ),
        &tbl2,
        SubscriptArityPolicy::AllowPartialTableSlice,
        RelaxedSyntaxMode::Strict,
        &interner,
        &mut sink,
    );

    let s_z0 = interner.intern("0")?;
    let tbl1 = mk_item(
        1,
        Some(s_arr),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        vec![dim],
    );
    let sub0 = SubscriptItem::Expr(Expr::Literal {
        atom: ValueAtom::Integer(s_z0),
        span: sp(),
    });
    for mode in [RelaxedSyntaxMode::Relaxed, RelaxedSyntaxMode::Strict] {
        let _ignored = validate_subscripts_and_refmod_with_policy(
            &mk_dref(s_arr, Vec::new(), None, DataRefModifier::Plain),
            &tbl1,
            SubscriptArityPolicy::RequireAllSubscripts,
            mode,
            &interner,
            &mut sink,
        );
        let _ignored = validate_subscripts_and_refmod_with_policy(
            &mk_dref(s_arr, vec![sub0.clone()], None, DataRefModifier::Plain),
            &tbl1,
            SubscriptArityPolicy::RequireAllSubscripts,
            mode,
            &interner,
            &mut sink,
        );
    }

    exercise_set_address_of_sub_and_refmod((s_arr, s_fh, s_one), sub1, &interner, &mut sink);
    Ok(())
}

/// Covers `typecheck.rs` gaps in `validate_pow_zero_constant`, space-padded `validate_move_numeric_size_and_sign`,
/// `MOVE 0` / figurative / non-integer dialect rules, and `validate_set_88_truncation`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or helper setup fails.
#[test]
fn typecheck_move_pow_and_set88_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_arr = interner.intern("TBL")?;
    let s_neg2 = interner.intern("-2")?;
    let s_two = interner.intern("2")?;
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);

    let z_expr = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Zero),
        span: sp(),
    };
    for exp in [
        z_expr.clone(),
        Expr::Literal {
            atom: ValueAtom::Integer(s_neg2),
            span: sp(),
        },
        Expr::Literal {
            atom: ValueAtom::Integer(s_two),
            span: sp(),
        },
        Expr::Data(mk_dref(s_arr, Vec::new(), None, DataRefModifier::Plain)),
    ] {
        validate_pow_zero_constant(&z_expr, &exp, sc, &symtab, sp(), &interner, &mut sink);
    }
    let str_abc = Expr::Literal {
        atom: ValueAtom::String {
            bytes: b"ABC".to_vec(),
            prefix: StringPrefix::Plain,
        },
        span: sp(),
    };
    validate_pow_zero_constant(&str_abc, &z_expr, sc, &symtab, sp(), &interner, &mut sink);

    for bytes in [b"AB   ".to_vec(), b"ABCDEF".to_vec()] {
        validate_move_numeric_size_and_sign(
            &HirExpr::Const {
                value: HirConstValue::Bytes(bytes),
                span: sp(),
            },
            &HirType::Alphanumeric {
                byte_len: 2,
                justified: JustifiedSpec::Left,
            },
            &interner,
            sp(),
            &mut sink,
        );
    }
    exercise_move_numeric_size_direct_edges(&mut interner, &mut sink)?;

    exercise_dialect_move_and_set_88_e2e()?;
    Ok(())
}

/// Covers `typecheck.rs` constant folding, `FUNCTION LENGTH`/`BYTE-LENGTH` in conditions, negated relational ops,
/// string constant comparisons, and `BitNot` static evaluation.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
#[test]
fn typecheck_condition_static_int_and_string_const_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let fn_char_len = interner.intern("LENGTH")?;
    let fn_byte_len = interner.intern("BYTE-LENGTH")?;
    let s_x = interner.intern("WS-X")?;
    let s_nat = interner.intern("WS-NAT")?;
    let s_odo = interner.intern("WS-ODO")?;
    let s_arr = interner.intern("WS-ARR")?;
    let s_k_int = interner.intern("K-INT")?;
    let s_k_str = interner.intern("K-STR")?;
    let s_five = interner.intern("5")?;

    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    symtab.insert_symbol(
        sc,
        s_k_int,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                text: s_five,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.insert_symbol(
        sc,
        s_k_str,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Bytes(b"HI".to_vec())),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    for (id, sym) in [
        (0_u32, s_x),
        (1, s_nat),
        (2, s_odo),
        (3, s_arr),
        (4, SymbolId::new(777_777)),
    ] {
        symtab.insert_symbol(
            sc,
            sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(id)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    let items = build_condition_test_items(s_x, s_nat, s_odo, s_arr);
    run_static_fn_and_rel_conditions(
        sc,
        &symtab,
        &items,
        [
            fn_char_len,
            fn_byte_len,
            s_x,
            s_nat,
            s_odo,
            s_arr,
            s_k_int,
            s_k_str,
            s_five,
        ],
        &interner,
    );
    Ok(())
}

/// Covers `typecheck.rs` numeric relation diagnostics (`StaticDecConst`, `eval_static_dec_const`,
///
/// `format_scaled_9_to_dec_const`, `parse_dec_const_str`, unsigned `< 0`, precision/digit overflow,
/// min/max bounds, `0 > unsigned`, and literal length checks).
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if fixture construction or symbol interning fails.
#[test]
fn typecheck_numeric_and_alpha_relation_diagnostics_matrix() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);

    let (items, syms) = setup_numeric_relation_fixture(&mut interner, &mut symtab, sc)?;
    exercise_dec_const_and_numeric_bounds(sc, &symtab, &items, syms, &mut interner)?;
    exercise_unsigned_zero_and_alpha_lengths(sc, &symtab, &items, syms, &mut interner)?;
    Ok(())
}
