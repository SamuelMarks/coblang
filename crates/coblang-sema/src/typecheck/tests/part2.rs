//! Unit test slice `part2` for `typecheck`.

use super::*;

/// Exercises `validate_dialect_move_semantics` across figurative, fractional, and `INDEX`/`POINTER` moves.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dialect_move_semantics_figurative_fractional_and_index() {
    let mut interner = SymbolInterner::new();
    let int_sym = sym(&mut interner, "42");
    let lit_int = Expr::Literal {
        atom: ValueAtom::Integer(int_sym),
        span: sp(),
    };
    let lit_zero = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Zero),
        span: sp(),
    };
    let hir_frac = HirExpr::Const {
        value: HirConstValue::Decimal {
            sign: HirDecimalSign::Positive,
            text: int_sym,
            scale: ScaleFactor::try_new(2).unwrap_or(ScaleFactor::ZERO),
        },
        span: sp(),
    };
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
    let mut relaxed_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    relaxed_gnu.screen_conflict_policy = coblang_diag::ScreenConflictPolicy::RelaxedWarning;

    let mut sink = all_warn_sink();
    for (expr, dst, dcfg) in [
        (&lit_int, DataCategory::Alphanumeric, &gnu),
        (&lit_int, DataCategory::Alphanumeric, &relaxed_gnu),
        (&lit_zero, DataCategory::Index, &gnu),
        (&lit_zero, DataCategory::Index, &iso),
        (&lit_zero, DataCategory::Pointer, &gnu),
    ] {
        validate_dialect_move_semantics(
            expr,
            &hir_frac,
            DataCategory::Numeric,
            dst,
            dcfg,
            sp(),
            &mut sink,
        );
    }
    assert!(
        sink.diagnostics()
            .iter()
            .any(|d| d.message.contains("non-integer numeric source"))
    );
}

/// Exercises `MOVE SPACE`/`ZERO`/`NULL`/`QUOTE`/`ALL` and group/index/fractional source branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dialect_move_semantics_space_null_and_index_extensions() {
    let mut interner = SymbolInterner::new();
    let int_sym = sym(&mut interner, "42");
    let lit_int = Expr::Literal {
        atom: ValueAtom::Integer(int_sym),
        span: sp(),
    };
    let hir_int = HirExpr::Const {
        value: HirConstValue::Decimal {
            sign: HirDecimalSign::Positive,
            text: int_sym,
            scale: ScaleFactor::ZERO,
        },
        span: sp(),
    };
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
    let mut rm_cfg = DialectConfig::for_dialect(Dialect::Cobol2014);
    rm_cfg.profile_name = String::from("rm-strict");
    let mut rel_cfg = DialectConfig::for_dialect(Dialect::Cobol2014);
    rel_cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let mut sink = all_warn_sink();

    for fig in [
        FigurativeValue::Space,
        FigurativeValue::Zero,
        FigurativeValue::Null,
        FigurativeValue::LowValue,
        FigurativeValue::Quote,
    ] {
        let e = Expr::Literal {
            atom: ValueAtom::Figurative(fig),
            span: sp(),
        };
        for (dst, cfg) in [
            (DataCategory::Numeric, &gnu),
            (DataCategory::Numeric, &mf),
            (DataCategory::Numeric, &iso),
            (DataCategory::Alphabetic, &gnu),
            (DataCategory::Index, &mf),
        ] {
            validate_dialect_move_semantics(
                &e,
                &hir_int,
                DataCategory::Alphanumeric,
                dst,
                cfg,
                sp(),
                &mut sink,
            );
        }
    }
    let lit_all = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::All(b"12".to_vec())),
        span: sp(),
    };
    for h in [
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::All(b"AB".to_vec())),
            span: sp(),
        },
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::All(b"12".to_vec())),
            span: sp(),
        },
        hir_int.clone(),
    ] {
        validate_dialect_move_semantics(
            &lit_all,
            &h,
            DataCategory::Alphanumeric,
            DataCategory::Numeric,
            &gnu,
            sp(),
            &mut sink,
        );
    }
    for (sc, dc, cfg) in [
        (DataCategory::Group, DataCategory::Alphanumeric, &gnu),
        (DataCategory::Alphanumeric, DataCategory::Group, &gnu),
        (DataCategory::Numeric, DataCategory::Index, &rm_cfg),
        (DataCategory::Index, DataCategory::Numeric, &rel_cfg),
        (DataCategory::Index, DataCategory::Pointer, &gnu),
        (DataCategory::Pointer, DataCategory::Index, &gnu),
        (DataCategory::Numeric, DataCategory::Numeric, &iso),
    ] {
        validate_dialect_move_semantics(&lit_int, &hir_int, sc, dc, cfg, sp(), &mut sink);
    }
    assert!(sink.has_errors());
}

/// Exercises `has_fractional_or_float_source` across `HirExpr::Place` and `HirExpr::Const` variants.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dialect_move_fractional_and_place_source_variants() {
    let mut interner = SymbolInterner::new();
    let s = sym(&mut interner, "X");
    let e = Expr::Data(mk_dref_full(s, Vec::new(), Vec::new(), None));
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sink = all_warn_sink();
    let mk_place = |effective_ty: HirType| {
        HirExpr::Place(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty,
            check_mask: ExceptionCheckMask::from_bits(0),
            span: sp(),
        })
    };
    for h in [
        mk_place(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO),
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        mk_place(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        mk_place(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        }),
        mk_place(HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        }),
        HirExpr::Const {
            value: HirConstValue::Float(s),
            span: sp(),
        },
        HirExpr::Const {
            value: HirConstValue::Bytes(vec![b'1']),
            span: sp(),
        },
    ] {
        validate_dialect_move_semantics(
            &e,
            &h,
            DataCategory::Numeric,
            DataCategory::Alphanumeric,
            &gnu,
            sp(),
            &mut sink,
        );
    }
    let lit_sp = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Space),
        span: sp(),
    };
    validate_dialect_move_semantics(
        &lit_sp,
        &HirExpr::Const {
            value: HirConstValue::Bytes(vec![b' ']),
            span: sp(),
        },
        DataCategory::Alphanumeric,
        DataCategory::Alphanumeric,
        &gnu,
        sp(),
        &mut sink,
    );
    assert_ne!(sink.diagnostics().len(), 0);
}

/// Exercises `validate_condition_diagnostics` and `validate_divide_by_zero_constant` on parsed COBOL `IF` trees.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn condition_diagnostics_and_divide_by_zero() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TCOND.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 U-NUM PIC 99.
   88 C-OVER VALUE 1234.
   88 C-THRU VALUE 1 THRU 999.
01 S-NUM PIC S99.
01 X-SHORT PIC XX.
   88 C-STR-OVER VALUE "ABCDE".
   88 C-STR-OK VALUE "AB".
PROCEDURE DIVISION.
IF 1 = 1 AND 1 = 2 AND 1 <> 2 AND 1 < 2 AND 1 <= 2 AND 2 > 1 AND 2 >= 1 THEN CONTINUE END-IF.
IF NOT ("AB" = "AB ") OR "AB" NOT = "AB" OR "AB" = "CD" OR "AB" <> "CD" OR "AB" < "CD" OR "AB" <= "CD" OR "CD" > "AB" OR "CD" >= "AB" THEN CONTINUE END-IF.
IF U-NUM < ZERO OR ZERO > U-NUM OR U-NUM IS NEGATIVE OR S-NUM IS NEGATIVE OR U-NUM IS POSITIVE THEN CONTINUE END-IF.
IF X-SHORT = "LONG-LIT" OR "LONG-LIT" = X-SHORT OR X-SHORT = "A" OR U-NUM = 5 THEN CONTINUE END-IF.
IF U-NUM = 1 OR 2 AND 3 THEN CONTINUE END-IF.
IF U-NUM = 1 OR > 2 AND 3 THEN CONTINUE END-IF.
IF C-OVER OR C-THRU OR C-STR-OVER OR C-STR-OK THEN CONTINUE END-IF.
STOP RUN.
END PROGRAM TCOND.
IDENTIFICATION DIVISION.
FUNCTION-ID. TFUNC.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9.
PROCEDURE DIVISION RETURNING R.
GOBACK.
END FUNCTION TFUNC.
"#;
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = all_warn_sink();
    let resolver = InMemoryCopybookResolver::new();
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let empty_grp = coblang_syntax::ast::CompilationGroup {
        units: Vec::new(),
        turn_directives: Vec::new(),
        dpc_in_data_directives: Vec::new(),
        span: sp(),
    };
    let grp = preprocess_source_file("tc.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
        .unwrap_or(empty_grp);
    for unit in &grp.units {
        if let CompilationUnit::Program(prog) = unit {
            let mut symtab = SymbolTable::default();
            let scope = symtab.create_scope(None);
            let items_and_88 = solve_data_division(
                &prog.data,
                scope,
                PictureContext::default(),
                &dcfg,
                &mut symtab,
                &mut interner,
                &mut sink,
            )
            .map_or((Vec::new(), Vec::new()), |l| (l.items, l.conditions_88));
            for sent in &prog.procedure.initial_sentences {
                for stmt in &sent.statements {
                    if let Stmt::If { condition, .. } = stmt {
                        validate_condition_diagnostics(
                            condition,
                            scope,
                            &symtab,
                            &items_and_88.0,
                            &items_and_88.1,
                            &interner,
                            &mut sink,
                        );
                    }
                }
            }
            let z = Expr::Literal {
                atom: ValueAtom::Figurative(FigurativeValue::Zero),
                span: sp(),
            };
            let nz = Expr::Literal {
                atom: ValueAtom::Integer(sym(&mut interner, "5")),
                span: sp(),
            };
            validate_divide_by_zero_constant(&z, scope, &symtab, sp(), &interner, &mut sink);
            validate_divide_by_zero_constant(&nz, scope, &symtab, sp(), &interner, &mut sink);
        }
    }
    assert_ne!(sink.diagnostics().len(), 0);
}

/// Exercises `extract_static_int_in_scope` across constants and data-ref non-constant guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn static_int_constant_data_branches() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let c_neg = sym(&mut interner, "C-NEG");
    let c_frac = sym(&mut interner, "C-FRAC");
    let c_bad = sym(&mut interner, "C-BAD");
    let c_bytes = sym(&mut interner, "C-BYTES");
    let s_two = sym(&mut interner, "2");
    let s_nan = sym(&mut interner, "NOTINT");
    let sc1 = ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO);
    for (s, val) in [
        (
            c_neg,
            HirConstValue::Decimal {
                sign: HirDecimalSign::Negative,
                text: s_two,
                scale: ScaleFactor::ZERO,
            },
        ),
        (
            c_frac,
            HirConstValue::Decimal {
                sign: HirDecimalSign::Positive,
                text: s_two,
                scale: sc1,
            },
        ),
        (
            c_bad,
            HirConstValue::Decimal {
                sign: HirDecimalSign::Positive,
                text: s_nan,
                scale: ScaleFactor::ZERO,
            },
        ),
        (c_bytes, HirConstValue::Bytes(vec![b'A'])),
    ] {
        symtab.insert_symbol(
            scope,
            s,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(val),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    let lit2 = Expr::Literal {
        atom: ValueAtom::Integer(s_two),
        span: sp(),
    };
    let env = Some((scope, &symtab));
    assert_eq!(
        extract_static_int_in_scope(
            &Expr::Data(mk_dref_full(c_neg, Vec::new(), Vec::new(), None)),
            env,
            &interner,
            ConstantFoldingMode::Enabled
        ),
        Some(-2)
    );
    for d in [
        mk_dref_full(c_frac, Vec::new(), Vec::new(), None),
        mk_dref_full(c_bad, Vec::new(), Vec::new(), None),
        mk_dref_full(c_bytes, Vec::new(), Vec::new(), None),
        mk_dref_full(s_nan, Vec::new(), Vec::new(), None),
        mk_dref_full(
            c_neg,
            Vec::new(),
            vec![SubscriptItem::AllWildcard(sp())],
            None,
        ),
        mk_dref_full(c_neg, Vec::new(), Vec::new(), Some(mk_rm(lit2, None))),
    ] {
        let _ignored = extract_static_int_in_scope(
            &Expr::Data(d),
            env,
            &interner,
            ConstantFoldingMode::Enabled,
        );
    }
    let _ignored = extract_static_int_in_scope(
        &Expr::Data(mk_dref_full(c_neg, Vec::new(), Vec::new(), None)),
        None,
        &interner,
        ConstantFoldingMode::Enabled,
    );
}

/// Exercises `extract_static_int_in_scope` on positive constants and unresolved symbol IDs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn static_int_positive_and_unresolved_symbols() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let s_two = sym(&mut interner, "2");
    let c_pos = sym(&mut interner, "C-POS");
    let c_unres = sym(&mut interner, "C-UNRES");
    symtab.insert_symbol(
        scope,
        c_pos,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                sign: HirDecimalSign::Positive,
                text: s_two,
                scale: ScaleFactor::ZERO,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.insert_symbol(
        scope,
        c_unres,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                sign: HirDecimalSign::Positive,
                text: SymbolId::new(9999),
                scale: ScaleFactor::ZERO,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let env = Some((scope, &symtab));
    assert_eq!(
        extract_static_int_in_scope(
            &Expr::Data(mk_dref_full(c_pos, Vec::new(), Vec::new(), None)),
            env,
            &interner,
            ConstantFoldingMode::Enabled,
        ),
        Some(2)
    );
    let _ignored = extract_static_int_in_scope(
        &Expr::Data(mk_dref_full(c_unres, Vec::new(), Vec::new(), None)),
        env,
        &interner,
        ConstantFoldingMode::Enabled,
    );
    let _ignored = extract_static_int_in_scope(
        &Expr::Literal {
            atom: ValueAtom::Integer(SymbolId::new(9999)),
            span: sp(),
        },
        env,
        &interner,
        ConstantFoldingMode::Enabled,
    );
}

/// Exercises `extract_static_int_in_scope` across unary/binary operators and folding modes.
#[test]
fn static_int_unary_and_binary_folding() {
    let mut interner = SymbolInterner::new();
    let s_two = sym(&mut interner, "2");
    let s_zero = sym(&mut interner, "0");
    let s_nan = sym(&mut interner, "NOTINT");
    let lit2 = Expr::Literal {
        atom: ValueAtom::Integer(s_two),
        span: sp(),
    };
    let lit0 = Expr::Literal {
        atom: ValueAtom::Integer(s_zero),
        span: sp(),
    };
    let lit_bad = Expr::Literal {
        atom: ValueAtom::Integer(s_nan),
        span: sp(),
    };
    for op in [UnaryOp::Plus, UnaryOp::Minus] {
        let _ignored = extract_static_int_in_scope(
            &Expr::Unary {
                op,
                operand: Box::new(lit2.clone()),
                span: sp(),
            },
            None,
            &interner,
            ConstantFoldingMode::Enabled,
        );
    }
    let _ignored = extract_static_int_in_scope(
        &Expr::Unary {
            op: UnaryOp::Plus,
            operand: Box::new(lit_bad.clone()),
            span: sp(),
        },
        None,
        &interner,
        ConstantFoldingMode::Enabled,
    );
    for op in [
        BinaryOp::Add,
        BinaryOp::Sub,
        BinaryOp::Mul,
        BinaryOp::Div,
        BinaryOp::Pow,
    ] {
        let b = Expr::Binary {
            op,
            lhs: Box::new(lit2.clone()),
            rhs: Box::new(lit2.clone()),
            span: sp(),
        };
        let _ignored =
            extract_static_int_in_scope(&b, None, &interner, ConstantFoldingMode::Enabled);
        let _ignored =
            extract_static_int_in_scope(&b, None, &interner, ConstantFoldingMode::Disabled);
    }
    for (l, r) in [(&lit2, &lit0), (&lit_bad, &lit2), (&lit2, &lit_bad)] {
        let _ignored = extract_static_int_in_scope(
            &Expr::Binary {
                op: BinaryOp::Div,
                lhs: Box::new(l.clone()),
                rhs: Box::new(r.clone()),
                span: sp(),
            },
            None,
            &interner,
            ConstantFoldingMode::Enabled,
        );
    }
}

/// Exercises `eval_static_condition` across relational operators and negated/dynamic leaves.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn eval_static_condition_relations() {
    let mut interner = SymbolInterner::new();
    let symtab = SymbolTable::default();
    let [s1, s2] = ["1", "2"].map(|t| sym(&mut interner, t));
    let e1 = Expr::Literal {
        atom: ValueAtom::Integer(s1),
        span: sp(),
    };
    let e2 = Expr::Literal {
        atom: ValueAtom::Integer(s2),
        span: sp(),
    };
    let dyn_e = Expr::Data(mk_dref_full(s1, Vec::new(), Vec::new(), None));
    let env = Some((ScopeId::new(0), &symtab));
    for op in [
        RelOp::Eq,
        RelOp::Ne,
        RelOp::Lt,
        RelOp::Le,
        RelOp::Gt,
        RelOp::Ge,
    ] {
        for neg in [NegationMode::Positive, NegationMode::Negated] {
            let rel = Condition::Relation {
                subject: e1.clone(),
                op,
                rhs: AbbrevRhs::Leaf {
                    op: None,
                    negated: neg,
                    object: e2.clone(),
                    span: sp(),
                },
                span: sp(),
            };
            let _ignored =
                eval_static_condition(&rel, env, &interner, ConstantFoldingMode::Enabled);
            let _ignored =
                eval_static_condition(&rel, env, &interner, ConstantFoldingMode::Disabled);
        }
    }
    let rel_dyn_rhs = Condition::Relation {
        subject: e1,
        op: RelOp::Eq,
        rhs: AbbrevRhs::Leaf {
            op: None,
            negated: NegationMode::Positive,
            object: dyn_e,
            span: sp(),
        },
        span: sp(),
    };
    let _ignored =
        eval_static_condition(&rel_dyn_rhs, env, &interner, ConstantFoldingMode::Enabled);
    let str_a = Expr::Literal {
        atom: ValueAtom::String {
            prefix: StringPrefix::Plain,
            bytes: b"A".to_vec(),
        },
        span: sp(),
    };
    let str_b = Expr::Literal {
        atom: ValueAtom::String {
            prefix: StringPrefix::Plain,
            bytes: b"B".to_vec(),
        },
        span: sp(),
    };
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wextra");
    let mut sink = DiagnosticSink::new(pol, 32);
    check_single_relation_leaf(
        &str_a,
        RelOp::Eq,
        NegationMode::Negated,
        &str_b,
        sp(),
        RelationDiagEnv {
            scope: ScopeId::new(0),
            symtab: &symtab,
            folding: ConstantFoldingMode::Enabled,
            items: &[],
            interner: &interner,
        },
        &mut sink,
    );
    assert_eq!(sink.diagnostics().len(), 1);
    assert!(
        eval_static_dec_atom(
            &ValueAtom::String {
                prefix: StringPrefix::Plain,
                bytes: vec![0xFF],
            },
            &interner,
        )
        .is_none()
    );
    assert!(
        eval_static_dec_atom(&ValueAtom::Figurative(FigurativeValue::Space), &interner).is_none()
    );
}

/// Exercises `eval_static_condition` across `NOT`, `AND`, `OR`, and `BooleanConst` forms.
#[test]
fn eval_static_condition_boolean_combinators() {
    let mut interner = SymbolInterner::new();
    let symtab = SymbolTable::default();
    let s1 = sym(&mut interner, "1");
    let e1 = Expr::Literal {
        atom: ValueAtom::Integer(s1),
        span: sp(),
    };
    let dyn_e = Expr::Data(mk_dref_full(s1, Vec::new(), Vec::new(), None));
    let env = Some((ScopeId::new(0), &symtab));
    let ct = Condition::Relation {
        subject: e1.clone(),
        op: RelOp::Eq,
        rhs: AbbrevRhs::Leaf {
            op: Some(RelOp::Eq),
            negated: NegationMode::Positive,
            object: e1.clone(),
            span: sp(),
        },
        span: sp(),
    };
    let cf = Condition::Not {
        inner: Box::new(ct.clone()),
        span: sp(),
    };
    let cd = Condition::Relation {
        subject: dyn_e,
        op: RelOp::Eq,
        rhs: AbbrevRhs::Leaf {
            op: None,
            negated: NegationMode::Negated,
            object: e1,
            span: sp(),
        },
        span: sp(),
    };
    for (l, r) in [
        (&ct, &cf),
        (&cf, &cd),
        (&cd, &ct),
        (&ct, &cd),
        (&cf, &ct),
        (&cd, &cf),
    ] {
        let _ignored = eval_static_condition(
            &Condition::And {
                lhs: Box::new(l.clone()),
                rhs: Box::new(r.clone()),
                span: sp(),
            },
            env,
            &interner,
            ConstantFoldingMode::Enabled,
        );
        let _ignored = eval_static_condition(
            &Condition::Or {
                lhs: Box::new(l.clone()),
                rhs: Box::new(r.clone()),
                span: sp(),
            },
            env,
            &interner,
            ConstantFoldingMode::Enabled,
        );
        let _ignored = eval_static_condition(
            &Condition::Xor {
                lhs: Box::new(l.clone()),
                rhs: Box::new(r.clone()),
                span: sp(),
            },
            env,
            &interner,
            ConstantFoldingMode::Enabled,
        );
    }
    let _ignored = eval_static_condition(
        &Condition::Not {
            inner: Box::new(cd),
            span: sp(),
        },
        env,
        &interner,
        ConstantFoldingMode::Enabled,
    );
    let _ignored = eval_static_condition(
        &Condition::BooleanConst {
            value: TruthValue::True,
            span: sp(),
        },
        env,
        &interner,
        ConstantFoldingMode::Enabled,
    );
}

/// Exercises `is_unsigned_data_expr` and `check_relation_literal_length` guards.
#[test]
fn unsigned_data_and_relation_literal_guards() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let [s1, s_pk, s_al, s_oob] = ["1", "PK", "AL", "OOB-ITEM"].map(|t| sym(&mut interner, t));
    let e1 = Expr::Literal {
        atom: ValueAtom::Integer(s1),
        span: sp(),
    };
    for (nm, id) in [(s_pk, 0_u32), (s_al, 1), (s_oob, 99)] {
        symtab.insert_symbol(
            scope,
            nm,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(id)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    let pk_ty = HirType::PackedDecimal {
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
    };
    let items = vec![
        mk_hir_item(0, Some(s_pk), pk_ty, 1, Vec::new()),
        mk_hir_item(
            1,
            Some(s_al),
            HirType::Group {
                static_byte_len: 2,
                odo_presence: DynamicOdoPresence::StaticSize,
            },
            2,
            Vec::new(),
        ),
    ];
    let mut sink = all_warn_sink();
    let str_e = Expr::Literal {
        atom: ValueAtom::String {
            prefix: StringPrefix::Plain,
            bytes: b"ABC".to_vec(),
        },
        span: sp(),
    };
    for d in [
        mk_dref_full(s_pk, Vec::new(), Vec::new(), None),
        mk_dref_full(s_pk, Vec::new(), Vec::new(), Some(mk_rm(e1.clone(), None))),
        mk_dref_full(s_al, Vec::new(), Vec::new(), None),
        mk_dref_full(s_oob, Vec::new(), Vec::new(), None),
        mk_dref_full(s1, Vec::new(), Vec::new(), None),
    ] {
        let de = Expr::Data(d);
        let _ignored = is_unsigned_data_expr(&de, scope, &symtab, &items);
        check_relation_literal_length(
            &de,
            &str_e,
            RelOp::Eq,
            sp(),
            RelationDiagEnv {
                scope,
                symtab: &symtab,
                folding: ConstantFoldingMode::Enabled,
                items: &items,
                interner: &interner,
            },
            &mut sink,
        );
    }
    let _ignored = is_unsigned_data_expr(&e1, scope, &symtab, &items);
}

/// Exercises `validate_condition_88_ref_capacity` and `const_value_exceeds_item` guards.
#[test]
fn condition_88_capacity_guards() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let [s1, s_al, s_c88_oob, s_c88_bad_parent, s_c88_grp] =
        ["1", "AL", "C88-OOB", "C88-POOB", "C88-GRP"].map(|t| sym(&mut interner, t));
    for (nm, cand) in [
        (s_c88_oob, ResolvedSymbol::Condition88(99)),
        (s_c88_bad_parent, ResolvedSymbol::Condition88(0)),
        (s_c88_grp, ResolvedSymbol::Condition88(1)),
    ] {
        symtab.insert_symbol(
            scope,
            nm,
            SymbolCandidate {
                target: cand,
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    let pk_ty = HirType::PackedDecimal {
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
    };
    let items = vec![
        mk_hir_item(0, Some(s1), pk_ty.clone(), 1, Vec::new()),
        mk_hir_item(
            1,
            Some(s_al),
            HirType::Group {
                static_byte_len: 2,
                odo_presence: DynamicOdoPresence::StaticSize,
            },
            2,
            Vec::new(),
        ),
    ];
    let dec1 = HirConstValue::Decimal {
        sign: HirDecimalSign::Positive,
        text: s1,
        scale: ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO),
    };
    let conds_88 = vec![
        HirCondition88 {
            name: s_c88_bad_parent,
            parent_item: DataItemId::new(99),
            ranges: Vec::new(),
            false_value: None,
            span: sp(),
        },
        HirCondition88 {
            name: s_c88_grp,
            parent_item: DataItemId::new(1),
            ranges: vec![
                (dec1.clone(), None),
                (HirConstValue::Figurative(HirFigurative::Space), None),
            ],
            false_value: None,
            span: sp(),
        },
    ];
    let mut sink = all_warn_sink();
    let _ignored = const_value_overflow_message(&dec1, &pk_ty, "item", &interner);
    let _ignored = const_value_overflow_message(
        &HirConstValue::Figurative(HirFigurative::Zero),
        &pk_ty,
        "item",
        &interner,
    );
    for nm in [s1, s_c88_oob, s_c88_bad_parent, s_c88_grp] {
        validate_condition_diagnostics(
            &Condition::ConditionRef(mk_dref_full(nm, Vec::new(), Vec::new(), None)),
            scope,
            &symtab,
            &items,
            &conds_88,
            &interner,
            &mut sink,
        );
    }
}

/// Exercises `validate_call_by_value_alphanumeric`, `validate_dangling_linkage_items`, `validate_corresponding_match_count`, and `validate_inspect_converting_operands`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn call_by_value_linkage_corresponding_and_converting() {
    let mut interner = SymbolInterner::new();
    let mut sink = all_warn_sink();
    for ty in [
        HirType::Group {
            static_byte_len: 4,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
        HirType::Alphanumeric {
            byte_len: 12,
            justified: JustifiedSpec::Left,
        },
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        HirType::National {
            char_len: 2,
            justified: JustifiedSpec::Left,
        },
        HirType::Pointer,
    ] {
        validate_call_by_value_alphanumeric(&ty, sp(), &mut sink);
    }
    let s_unused = sym(&mut interner, "LK-UNUSED");
    let s_used = sym(&mut interner, "LK-USED");
    let s_based = sym(&mut interner, "LK-BASED");
    let mut ws_it = mk_hir_item(0, Some(s_unused), HirType::Pointer, 8, Vec::new());
    ws_it.section = HirStorageSection::WorkingStorage;
    let mut lk_unused = ws_it.clone();
    lk_unused.section = HirStorageSection::Linkage;
    let mut lk_used = lk_unused.clone();
    lk_used.name = Some(s_used);
    let mut lk_child = lk_unused.clone();
    lk_child.parent = Some(DataItemId::new(0));
    let mut lk_redef = lk_unused.clone();
    lk_redef.redefines = Some(DataItemId::new(0));
    let mut lk_lvl5 = lk_unused.clone();
    lk_lvl5.level = LevelNumber::Hierarchy(5);
    let mut lk_based = lk_unused.clone();
    lk_based.id = DataItemId::new(5);
    lk_based.name = Some(s_based);
    let mut lk_filler = lk_unused.clone();
    lk_filler.name = None;

    let mut bound = BTreeSet::new();
    let _ignored = bound.insert(s_used);
    let mut based = BTreeSet::new();
    let _ignored = based.insert(DataItemId::new(5));
    validate_dangling_linkage_items(
        &[
            ws_it, lk_unused, lk_used, lk_child, lk_redef, lk_lvl5, lk_based, lk_filler,
        ],
        &bound,
        &based,
        &interner,
        &mut sink,
    );
    validate_corresponding_match_count(0, sp(), &mut sink);
    validate_corresponding_match_count(2, sp(), &mut sink);
    let a2 = HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    };
    let a3 = HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    };
    validate_inspect_converting_operands(&HirType::Pointer, &a2, sp(), &mut sink);
    validate_inspect_converting_operands(&a2, &HirType::Pointer, sp(), &mut sink);
    validate_inspect_converting_operands(&a2, &a3, sp(), &mut sink);
    validate_inspect_converting_operands(&a3, &a3, sp(), &mut sink);
    assert!(sink.has_errors());
}

/// Exercises `validate_move_numeric_size_and_sign` and `check_negative_literal_to_unsigned` across all types and scales.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_numeric_size_and_sign_all_branches() {
    let mut interner = SymbolInterner::new();
    let s_neg5 = sym(&mut interner, "-5");
    let s_zero = sym(&mut interner, "0");
    let s_big = sym(&mut interner, "999999");
    let s_huge = sym(
        &mut interner,
        "999999999999999999999999999999999999999999999",
    );
    let mut sink = all_warn_sink();

    let mk_dec = |text: SymbolId, sc: i16, sign: HirDecimalSign| HirExpr::Const {
        value: HirConstValue::Decimal {
            sign,
            text,
            scale: ScaleFactor::try_new(sc).unwrap_or(ScaleFactor::ZERO),
        },
        span: sp(),
    };
    let z_u = HirType::ZonedDecimal {
        digits: DigitCount::try_new(2).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let z_s = HirType::ZonedDecimal {
        digits: DigitCount::try_new(2).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::SeparateLeading,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    for expr in [
        HirExpr::Const {
            value: HirConstValue::Bytes(vec![b'X']),
            span: sp(),
        },
        HirExpr::Neg(Box::new(HirExpr::Const {
            value: HirConstValue::Bytes(vec![b'X']),
            span: sp(),
        })),
        HirExpr::Neg(Box::new(mk_dec(s_neg5, 0, HirDecimalSign::Positive))),
        mk_dec(SymbolId::new(9999), 0, HirDecimalSign::Negative),
        mk_dec(s_neg5, 0, HirDecimalSign::Positive),
        mk_dec(s_zero, 0, HirDecimalSign::Negative),
        mk_dec(s_neg5, 2, HirDecimalSign::Negative),
        mk_dec(s_neg5, -2, HirDecimalSign::Positive),
        mk_dec(s_zero, -2, HirDecimalSign::Positive),
        mk_dec(s_big, 0, HirDecimalSign::Positive),
        mk_dec(s_huge, 0, HirDecimalSign::Positive),
    ] {
        validate_move_numeric_size_and_sign(&expr, &z_u, &interner, sp(), &mut sink);
        validate_move_numeric_size_and_sign(&expr, &z_s, &interner, sp(), &mut sink);
        validate_move_numeric_size_and_sign(&expr, &HirType::Pointer, &interner, sp(), &mut sink);
        for (bw, sign, trunc) in [
            (2_u8, Signedness::Unsigned, TruncationPolicy::TruncateToPic),
            (
                2_u8,
                Signedness::Unsigned,
                TruncationPolicy::FullBinaryRange,
            ),
            (
                16_u8,
                Signedness::Unsigned,
                TruncationPolicy::FullBinaryRange,
            ),
            (2_u8, Signedness::Signed, TruncationPolicy::FullBinaryRange),
            (0_u8, Signedness::Signed, TruncationPolicy::FullBinaryRange),
        ] {
            let bty = HirType::BinaryInt {
                byte_width: bw,
                digits: DigitCount::try_new(2).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign,
                endian: coblang_hir::BinaryEndianness::Native,
                trunc,
            };
            validate_move_numeric_size_and_sign(&expr, &bty, &interner, sp(), &mut sink);
        }
    }
    assert!(
        sink.diagnostics()
            .iter()
            .any(|d| d.message.contains("ignoring sign"))
    );
}

/// Exercises `AllowUnsubscriptedTable` on inherited table elements vs own-`OCCURS` tables (`run_misc/0196`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn allow_unsubscripted_table_inherited_element_branches() {
    let mut interner = SymbolInterner::new();
    let elem_sym = sym(&mut interner, "MY-ELEMENT-1");
    let s1 = sym(&mut interner, "1");
    let mk_item = |total_sz: u32, max_dim: u32| {
        let dims = if max_dim == 0 {
            Vec::new()
        } else {
            vec![HirOccursDim {
                min: 1,
                max: max_dim,
                depending_on: None,
                element_byte_stride: 10,
                indexed_by: Vec::new(),
                keys: Vec::new(),
            }]
        };
        mk_hir_item(
            0,
            Some(elem_sym),
            HirType::Alphanumeric {
                byte_len: 10,
                justified: JustifiedSpec::Left,
            },
            total_sz,
            dims,
        )
    };
    let mk_dref = |modifier: DataRefModifier, sub_cnt: usize| DataRef {
        modifier,
        name: QualifiedName {
            base: elem_sym,
            qualifiers: Vec::new(),
            span: sp(),
        },
        subscripts: vec![
            SubscriptItem::Expr(Expr::Literal {
                atom: ValueAtom::Integer(s1),
                span: sp()
            });
            sub_cnt
        ],
        refmod: None,
        span: sp(),
    };
    let opts = RefModCheckOptions {
        elem_policy: ElementaryRefModPolicy::StrictDisplayOnly,
        length_bounds: ItemLengthBounds::Static,
        folding: ConstantFoldingMode::Enabled,
        const_env: None,
    };
    let mut sink = all_warn_sink();
    let items = [
        mk_item(10, 20),
        mk_item(200, 20),
        mk_item(10, u32::MAX),
        mk_item(10, 1),
        mk_item(10, 0),
    ];
    for it in &items {
        for sub_cnt in [0_usize, 1, 2] {
            for mdf in [DataRefModifier::Plain, DataRefModifier::LengthOf] {
                for pol in [
                    SubscriptArityPolicy::AllowUnsubscriptedTable,
                    SubscriptArityPolicy::RequireAllSubscripts,
                ] {
                    for relax in [RelaxedSyntaxMode::Relaxed, RelaxedSyntaxMode::Strict] {
                        let _ignored = validate_place_subscripts_and_refmod(
                            &mk_dref(mdf, sub_cnt),
                            it,
                            pol,
                            relax,
                            &opts,
                            &interner,
                            &mut sink,
                        );
                    }
                }
            }
        }
    }
    assert!(sink.has_errors());
}
