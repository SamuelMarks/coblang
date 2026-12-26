//! Unit test slice `part3` for `typecheck`.

use super::*;

/// Exercises subscript bounds checking across bounded and unbounded `OCCURS` items.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn subscript_bounds_bounded_and_unbounded() {
    let mut interner = SymbolInterner::new();
    let [s_nm, s0, s1, s99] = ["TBL", "0", "1", "99"].map(|t| sym(&mut interner, t));
    let lit = |s: SymbolId| Expr::Literal {
        atom: ValueAtom::Integer(s),
        span: sp(),
    };
    let dyn_e = Expr::Data(mk_dref_full(s_nm, Vec::new(), Vec::new(), None));
    let mut sink = all_warn_sink();
    let dim = |mx: u32| HirOccursDim {
        min: 1,
        max: mx,
        depending_on: None,
        element_byte_stride: 4,
        indexed_by: Vec::new(),
        keys: Vec::new(),
    };
    let tbl = mk_hir_item(
        0,
        Some(s_nm),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        20,
        vec![dim(5)],
    );
    let unb = mk_hir_item(
        1,
        Some(s_nm),
        HirType::Utf8 { byte_len: 4 },
        4,
        vec![dim(u32::MAX)],
    );
    for sub in [
        SubscriptItem::AllWildcard(sp()),
        SubscriptItem::Expr(dyn_e),
        SubscriptItem::Expr(lit(s1)),
        SubscriptItem::Expr(lit(s0)),
        SubscriptItem::Expr(lit(s99)),
    ] {
        for relax in [RelaxedSyntaxMode::Strict, RelaxedSyntaxMode::Relaxed] {
            let d = mk_dref_full(s_nm, Vec::new(), vec![sub.clone()], None);
            let _ignored = validate_subscripts_and_refmod_with_policy(
                &d,
                &tbl,
                SubscriptArityPolicy::RequireAllSubscripts,
                relax,
                &interner,
                &mut sink,
            );
            let _ignored = validate_subscripts_and_refmod(&d, &unb, &interner, &mut sink);
        }
    }
    assert!(sink.has_errors());
}

/// Exercises `validate_refmod_slice` and `make_slice_type` across static and dynamic items.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn refmod_slice_and_make_slice_type_branches() {
    let mut interner = SymbolInterner::new();
    let [s_nm, s0, s1, s3, s4, s99] =
        ["TBL", "0", "1", "3", "4", "99"].map(|t| sym(&mut interner, t));
    let lit = |s: SymbolId| Expr::Literal {
        atom: ValueAtom::Integer(s),
        span: sp(),
    };
    let dyn_e = Expr::Data(mk_dref_full(s_nm, Vec::new(), Vec::new(), None));
    let mut sink = all_warn_sink();
    let nat_it = mk_hir_item(
        2,
        Some(s_nm),
        HirType::National {
            char_len: 4,
            justified: JustifiedSpec::Left,
        },
        8,
        Vec::new(),
    );
    let ptr_it = mk_hir_item(3, Some(s_nm), HirType::Pointer, 8, Vec::new());
    let bin_it = mk_hir_item(
        4,
        Some(s_nm),
        HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: coblang_hir::BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        4,
        Vec::new(),
    );
    let utf_it = mk_hir_item(5, Some(s_nm), HirType::Utf8 { byte_len: 4 }, 4, Vec::new());
    for (off_e, len_e) in [
        (lit(s1), Some(lit(s3))),
        (lit(s1), Some(lit(s0))),
        (lit(s0), Some(lit(s1))),
        (lit(s99), Some(lit(s1))),
        (dyn_e.clone(), Some(lit(s99))),
        (lit(s3), Some(lit(s3))),
        (dyn_e.clone(), Some(lit(s4))),
        (lit(s4), Some(dyn_e)),
        (lit(s4), Some(lit(s1))),
        (lit(s4), None),
    ] {
        let d = mk_dref_full(s_nm, Vec::new(), Vec::new(), Some(mk_rm(off_e, len_e)));
        for (ep, lb) in [
            (
                ElementaryRefModPolicy::StrictDisplayOnly,
                ItemLengthBounds::Static,
            ),
            (
                ElementaryRefModPolicy::AllowComputational,
                ItemLengthBounds::DynamicAnyLength,
            ),
        ] {
            let opts = RefModCheckOptions {
                elem_policy: ep,
                length_bounds: lb,
                folding: ConstantFoldingMode::Enabled,
                const_env: None,
            };
            for it in [&nat_it, &ptr_it, &bin_it, &utf_it] {
                let _ignored = validate_place_subscripts_and_refmod(
                    &d,
                    it,
                    SubscriptArityPolicy::AllowUnsubscriptedTable,
                    RelaxedSyntaxMode::Strict,
                    &opts,
                    &interner,
                    &mut sink,
                );
            }
        }
    }
    assert!(sink.has_errors());
}

/// Exercises unsubscripted `check_move_storage_overlap`, `ultimate_storage_owner`, and `compute_slice_interval`.
#[test]
fn move_storage_overlap_unsubscripted_slices() {
    let mut interner = SymbolInterner::new();
    let [s_a, s_b, s0, s1, s2, s3, s9] =
        ["A", "B", "0", "1", "2", "3", "9"].map(|t| sym(&mut interner, t));
    let lit = |s: SymbolId| Expr::Literal {
        atom: ValueAtom::Integer(s),
        span: sp(),
    };
    let dyn_a = Expr::Data(mk_dref_full(s_a, Vec::new(), Vec::new(), None));
    let ty4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let mut child_redef = mk_hir_item(1, Some(s_b), ty4.clone(), 4, Vec::new());
    child_redef.parent = Some(DataItemId::new(99));
    let mut redef_it = mk_hir_item(2, Some(s_b), ty4.clone(), 4, Vec::new());
    redef_it.redefines = Some(DataItemId::new(0));
    let mut layout = SolvedDataLayout::default();
    layout.items = vec![
        mk_hir_item(0, Some(s_a), ty4.clone(), 4, Vec::new()),
        child_redef,
        redef_it,
        mk_hir_item(3, Some(s_b), ty4.clone(), 4, Vec::new()),
    ];
    let mk_pl = |id: u32| HirPlace {
        item: DataItemId::new(id),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty4.clone(),
        check_mask: ExceptionCheckMask::from_bits(0),
        span: sp(),
    };
    let mut sink = all_warn_sink();
    let mut run_overlap = |se: &Expr, sh: &HirExpr, dr: &DataRef, dp: &HirPlace| {
        check_move_storage_overlap(
            &MoveOverlapOperands {
                src_expr: se,
                src_hir: sh,
                dst_ref: dr,
                dst_place: dp,
            },
            &layout,
            None,
            &interner,
            ConstantFoldingMode::Enabled,
            sp(),
            &mut sink,
        );
    };
    run_overlap(
        &lit(s1),
        &HirExpr::Const {
            value: HirConstValue::Bytes(vec![b'1']),
            span: sp(),
        },
        &mk_dref_full(s_a, Vec::new(), Vec::new(), None),
        &mk_pl(0),
    );
    for (src_id, dst_id) in [(99_u32, 0_u32), (0, 1), (0, 2), (0, 3)] {
        run_overlap(
            &dyn_a,
            &HirExpr::Place(mk_pl(src_id)),
            &mk_dref_full(s_b, Vec::new(), Vec::new(), None),
            &mk_pl(dst_id),
        );
    }
    for (s_rm, d_rm) in [
        (mk_rm(lit(s2), None), mk_rm(lit(s3), None)),
        (mk_rm(lit(s0), None), mk_rm(lit(s9), None)),
        (mk_rm(lit(s1), Some(lit(s2))), mk_rm(lit(s2), Some(lit(s2)))),
        (mk_rm(lit(s1), Some(lit(s1))), mk_rm(lit(s3), Some(lit(s1)))),
        (mk_rm(lit(s3), Some(lit(s1))), mk_rm(lit(s1), Some(lit(s1)))),
        (mk_rm(lit(s0), Some(lit(s1))), mk_rm(lit(s1), Some(lit(s0)))),
        (
            mk_rm(lit(s2), Some(lit(s9))),
            mk_rm(lit(s1), Some(dyn_a.clone())),
        ),
        (
            mk_rm(lit(s0), Some(dyn_a.clone())),
            mk_rm(lit(s9), Some(dyn_a.clone())),
        ),
        (
            mk_rm(dyn_a.clone(), Some(lit(s2))),
            mk_rm(lit(s1), Some(lit(s2))),
        ),
        (mk_rm(lit(s1), Some(lit(s2))), mk_rm(dyn_a, Some(lit(s2)))),
    ] {
        run_overlap(
            &Expr::Data(mk_dref_full(s_a, Vec::new(), Vec::new(), Some(s_rm))),
            &HirExpr::Place(mk_pl(0)),
            &mk_dref_full(s_a, Vec::new(), Vec::new(), Some(d_rm)),
            &mk_pl(0),
        );
    }
}

/// Exercises subscripted `check_move_storage_overlap` on literal, wildcard, and call subscripts.
#[test]
fn move_storage_overlap_subscripted_literals() {
    let mut interner = SymbolInterner::new();
    let [s_a, s_b, s1, s2, s3] = ["A", "B", "1", "2", "3"].map(|t| sym(&mut interner, t));
    let lit = |s: SymbolId| Expr::Literal {
        atom: ValueAtom::Integer(s),
        span: sp(),
    };
    let fn_e = Expr::FunctionCall {
        name: s_a,
        syntax: FunctionCallSyntax::ExplicitKeyword,
        args: Vec::new(),
        refmod: None,
        span: sp(),
    };
    let ty4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let mut layout = SolvedDataLayout::default();
    layout.items = vec![
        mk_hir_item(0, Some(s_a), ty4.clone(), 4, Vec::new()),
        mk_hir_item(1, Some(s_b), ty4.clone(), 4, Vec::new()),
    ];
    let mk_pl = |id: u32| HirPlace {
        item: DataItemId::new(id),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty4.clone(),
        check_mask: ExceptionCheckMask::from_bits(0),
        span: sp(),
    };
    let mut sink = all_warn_sink();
    let wc = SubscriptItem::AllWildcard(sp());
    for (ss, ds, sp_id) in [
        (
            vec![SubscriptItem::Expr(lit(s1))],
            vec![SubscriptItem::Expr(lit(s1))],
            0_u32,
        ),
        (
            vec![SubscriptItem::Expr(lit(s1))],
            vec![SubscriptItem::Expr(lit(s2))],
            0,
        ),
        (
            vec![SubscriptItem::Expr(lit(s1))],
            vec![SubscriptItem::Expr(lit(s1)), wc.clone()],
            0,
        ),
        (
            vec![SubscriptItem::Expr(lit(s1))],
            vec![SubscriptItem::Expr(lit(s1))],
            1,
        ),
        (Vec::new(), vec![SubscriptItem::Expr(lit(s1))], 0),
        (vec![wc.clone()], vec![wc], 0),
        (
            vec![SubscriptItem::Expr(fn_e.clone())],
            vec![SubscriptItem::Expr(fn_e)],
            0,
        ),
    ] {
        check_move_storage_overlap(
            &MoveOverlapOperands {
                src_expr: &Expr::Data(mk_dref_full(
                    s_a,
                    Vec::new(),
                    ss,
                    Some(mk_rm(lit(s1), Some(lit(s1)))),
                )),
                src_hir: &HirExpr::Place(mk_pl(0)),
                dst_ref: &mk_dref_full(s_a, Vec::new(), ds, Some(mk_rm(lit(s3), Some(lit(s1))))),
                dst_place: &mk_pl(sp_id),
            },
            &layout,
            None,
            &interner,
            ConstantFoldingMode::Enabled,
            sp(),
            &mut sink,
        );
    }
}

/// Exercises `subscripts_provably_equal` on `Expr::Data` subscript comparisons.
#[test]
fn move_storage_overlap_subscripted_data_refs() {
    let mut interner = SymbolInterner::new();
    let [s_a, s_b, s1, s3] = ["A", "B", "1", "3"].map(|t| sym(&mut interner, t));
    let lit = |s: SymbolId| Expr::Literal {
        atom: ValueAtom::Integer(s),
        span: sp(),
    };
    let dyn_a = Expr::Data(mk_dref_full(s_a, Vec::new(), Vec::new(), None));
    let ty4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let mut layout = SolvedDataLayout::default();
    layout.items = vec![mk_hir_item(0, Some(s_a), ty4.clone(), 4, Vec::new())];
    let pl0 = HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty4,
        check_mask: ExceptionCheckMask::from_bits(0),
        span: sp(),
    };
    let mut sink = all_warn_sink();
    let wc = SubscriptItem::AllWildcard(sp());
    let d_sub = Expr::Data(mk_dref_full(s_a, Vec::new(), vec![wc], None));
    let d_rm = Expr::Data(mk_dref_full(
        s_a,
        Vec::new(),
        Vec::new(),
        Some(mk_rm(lit(s1), None)),
    ));
    for (se, de) in [
        (dyn_a.clone(), dyn_a.clone()),
        (
            dyn_a.clone(),
            Expr::Data(mk_dref_full(s_b, Vec::new(), Vec::new(), None)),
        ),
        (
            dyn_a.clone(),
            Expr::Data(mk_dref_full(s_a, vec![s_b], Vec::new(), None)),
        ),
        (d_sub.clone(), dyn_a.clone()),
        (dyn_a.clone(), d_sub),
        (d_rm.clone(), dyn_a.clone()),
        (dyn_a, d_rm),
    ] {
        check_move_storage_overlap(
            &MoveOverlapOperands {
                src_expr: &Expr::Data(mk_dref_full(
                    s_a,
                    Vec::new(),
                    vec![SubscriptItem::Expr(se)],
                    Some(mk_rm(lit(s1), Some(lit(s1)))),
                )),
                src_hir: &HirExpr::Place(pl0.clone()),
                dst_ref: &mk_dref_full(
                    s_a,
                    Vec::new(),
                    vec![SubscriptItem::Expr(de)],
                    Some(mk_rm(lit(s3), Some(lit(s1)))),
                ),
                dst_place: &pl0,
            },
            &layout,
            None,
            &interner,
            ConstantFoldingMode::Enabled,
            sp(),
            &mut sink,
        );
    }
}

/// Exercises `validate_set_action` across literal, refmod, and condition-state operands.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn set_index_literal_and_condition_operands() {
    let (mut interner, mut symtab, scope, items, targets, syms) = build_set_action_fixture();
    let [_, _, s_num, _, _, _, _, s9] = syms;
    let s3 = sym(&mut interner, "3");
    let lit3 = Expr::Literal {
        atom: ValueAtom::Integer(s3),
        span: sp(),
    };
    let str_a = Expr::Literal {
        atom: ValueAtom::String {
            prefix: StringPrefix::Plain,
            bytes: b"A".to_vec(),
        },
        span: sp(),
    };
    let mut sink = all_warn_sink();
    exercise_set_rhs_exprs(
        vec![
            lit3.clone(),
            Expr::Literal {
                atom: ValueAtom::Integer(s9),
                span: sp(),
            },
            Expr::Literal {
                atom: ValueAtom::Figurative(FigurativeValue::Zero),
                span: sp(),
            },
            Expr::Literal {
                atom: ValueAtom::Figurative(FigurativeValue::Null),
                span: sp(),
            },
            str_a,
            Expr::Data(mk_dref_full(
                s_num,
                Vec::new(),
                Vec::new(),
                Some(mk_rm(lit3, None)),
            )),
        ],
        &targets,
        scope,
        &items,
        &symtab,
        &interner,
        &mut sink,
    );
    let s_c88 = sym(&mut interner, "COND-88");
    symtab.insert_symbol(
        scope,
        s_c88,
        SymbolCandidate {
            target: ResolvedSymbol::Condition88(0),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let mut cond_targets = targets;
    cond_targets.push(mk_dref_full(s_c88, Vec::new(), Vec::new(), None));
    let cond_act = SetAction::ConditionState {
        targets: cond_targets,
        state: TruthValue::True,
    };
    validate_set_action(&cond_act, scope, &items, &symtab, &interner, &mut sink);
    validate_set_action(
        &SetAction::LastExceptionOff,
        scope,
        &items,
        &symtab,
        &interner,
        &mut sink,
    );
    assert!(sink.has_errors());
}

/// Exercises `validate_set_action` across unary, binary, `FunctionCall`, and `InlineInvoke` operands.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn set_index_compound_and_call_operands() {
    let (mut interner, symtab, scope, items, targets, syms) = build_set_action_fixture();
    let [s_idx, _, _, _, _, _, _, _] = syms;
    let s3 = sym(&mut interner, "3");
    let lit3 = Expr::Literal {
        atom: ValueAtom::Integer(s3),
        span: sp(),
    };
    let str_a = Expr::Literal {
        atom: ValueAtom::String {
            prefix: StringPrefix::Plain,
            bytes: b"A".to_vec(),
        },
        span: sp(),
    };
    let mut sink = all_warn_sink();
    exercise_set_rhs_exprs(
        vec![
            Expr::Unary {
                op: UnaryOp::Plus,
                operand: Box::new(lit3.clone()),
                span: sp(),
            },
            Expr::Binary {
                op: BinaryOp::Add,
                lhs: Box::new(lit3.clone()),
                rhs: Box::new(lit3.clone()),
                span: sp(),
            },
            Expr::Binary {
                op: BinaryOp::Add,
                lhs: Box::new(lit3.clone()),
                rhs: Box::new(str_a.clone()),
                span: sp(),
            },
            Expr::Binary {
                op: BinaryOp::Add,
                lhs: Box::new(str_a.clone()),
                rhs: Box::new(lit3.clone()),
                span: sp(),
            },
            Expr::Binary {
                op: BinaryOp::Concat,
                lhs: Box::new(lit3.clone()),
                rhs: Box::new(lit3.clone()),
                span: sp(),
            },
            Expr::FunctionCall {
                name: s_idx,
                syntax: FunctionCallSyntax::ExplicitKeyword,
                args: Vec::new(),
                refmod: None,
                span: sp(),
            },
            Expr::FunctionCall {
                name: s_idx,
                syntax: FunctionCallSyntax::ExplicitKeyword,
                args: Vec::new(),
                refmod: Some(mk_rm(lit3, None)),
                span: sp(),
            },
            Expr::InlineInvoke {
                receiver: Box::new(str_a),
                method: s_idx,
                args: Vec::new(),
                span: sp(),
            },
        ],
        &targets,
        scope,
        &items,
        &symtab,
        &interner,
        &mut sink,
    );
    assert!(sink.has_errors());
}

/// Exercises `validate_set_action` across data-item and constant symbol `DataRef` operands.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn set_index_data_and_constant_symbol_operands() {
    let (interner, symtab, scope, items, targets, syms) = build_set_action_fixture();
    let mut sink = all_warn_sink();
    for s in syms {
        let rhs = Expr::Data(mk_dref_full(s, Vec::new(), Vec::new(), None));
        validate_set_action(
            &SetAction::StepIndex {
                targets: targets.clone(),
                direction: StepDirection::Up,
                amount: rhs.clone(),
            },
            scope,
            &items,
            &symtab,
            &interner,
            &mut sink,
        );
        validate_set_action(
            &SetAction::ToValue {
                targets: targets.clone(),
                value: rhs,
            },
            scope,
            &items,
            &symtab,
            &interner,
            &mut sink,
        );
    }
    assert!(sink.has_errors());
}

/// Exercises `check_and_resolve_files`, `validate_move_compatibility`, and `validate_arith_category`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_compat_and_arith_category_matrix() {
    let mut interner = SymbolInterner::new();
    let symtab = SymbolTable::default();
    let layout = SolvedDataLayout::default();
    let mut sink = all_warn_sink();
    let _ignored = check_and_resolve_files(
        &EnvironmentDivision::default(),
        &DataDivision::default(),
        &layout,
        ScopeId::new(0),
        &symtab,
        &interner,
        &mut sink,
    );
    let lit7 = Expr::Literal {
        atom: ValueAtom::Integer(sym(&mut interner, "7")),
        span: sp(),
    };
    assert_eq!(extract_static_int(&lit7, &interner), Some(7));
    let cats = [
        DataCategory::Group,
        DataCategory::Pointer,
        DataCategory::Numeric,
        DataCategory::NumericEdited,
        DataCategory::Alphabetic,
        DataCategory::Alphanumeric,
        DataCategory::AlphanumericEdited,
        DataCategory::National,
    ];
    for sc in cats {
        for dc in cats {
            for mode in [
                CorrespondingMode::Standard,
                CorrespondingMode::Corresponding,
            ] {
                validate_move_compatibility(mode, &lit7, sc, dc, sp(), &mut sink);
            }
        }
        for pol in [
            EditedTargetPolicy::StrictNumeric,
            EditedTargetPolicy::AllowNumericEdited,
        ] {
            validate_arith_category(sc, pol, sp(), &mut sink);
        }
    }
    for fig in [
        FigurativeValue::Space,
        FigurativeValue::Zero,
        FigurativeValue::Null,
        FigurativeValue::LowValue,
    ] {
        let fe = Expr::Literal {
            atom: ValueAtom::Figurative(fig),
            span: sp(),
        };
        for dc in [
            DataCategory::Numeric,
            DataCategory::Alphabetic,
            DataCategory::Alphanumeric,
        ] {
            validate_move_compatibility(
                CorrespondingMode::Standard,
                &fe,
                DataCategory::Alphanumeric,
                dc,
                sp(),
                &mut sink,
            );
        }
    }
    assert!(sink.has_errors());
}

/// Exercises `rightmost_explicit_rel_op` fallback across nested `AbbrevRhs::Binary` trees.
#[test]
fn nested_abbrev_rhs_binary_operator_inheritance() {
    let mut interner = SymbolInterner::new();
    let symtab = SymbolTable::default();
    let mut sink = all_warn_sink();
    let lit7 = Expr::Literal {
        atom: ValueAtom::Integer(sym(&mut interner, "7")),
        span: sp(),
    };
    let leaf = |op: Option<RelOp>| {
        Box::new(AbbrevRhs::Leaf {
            negated: NegationMode::Positive,
            op,
            object: lit7.clone(),
            span: sp(),
        })
    };
    let nested_abbrev = Condition::Relation {
        subject: lit7.clone(),
        op: RelOp::Eq,
        rhs: AbbrevRhs::Binary {
            logic: coblang_syntax::ast::AbbrevLogicOp::Or,
            lhs: Box::new(AbbrevRhs::Binary {
                logic: coblang_syntax::ast::AbbrevLogicOp::And,
                lhs: leaf(Some(RelOp::Gt)),
                rhs: leaf(None),
            }),
            rhs: leaf(None),
        },
        span: sp(),
    };
    validate_condition_diagnostics(
        &nested_abbrev,
        ScopeId::new(0),
        &symtab,
        &[],
        &[],
        &interner,
        &mut sink,
    );
}

/// Exercises `validate_intrinsic_arity` and `intrinsic_arity_bounds` across all arity classes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn intrinsics_arity_all_classes() {
    let mut interner = SymbolInterner::new();
    let mut sink = all_warn_sink();
    for name in [
        "PI",
        "ABS",
        "RANDOM",
        "MOD",
        "TRIM",
        "NUMVAL-C",
        "CONVERT",
        "LOCALE-COMPARE",
        "STANDARD-COMPARE",
        "FORMATTED-DATETIME",
        "FIND-STRING",
        "PRESENT-VALUE",
        "MAX",
        "SUBSTITUTE",
        "UNKNOWN-INTRINSIC",
    ] {
        let fn_sym = sym(&mut interner, name);
        for argc in [0_usize, 1, 2, 3, 4, 6] {
            validate_intrinsic_arity(fn_sym, argc, sp(), &interner, &mut sink);
        }
    }
    assert!(sink.has_errors());
}

/// Exercises `AllowPartialTableSlice`, 1D-with-2-subscripts, `validate_dialect_move_semantics_with_dst`,
///
/// `Dialect::Acu` figurative moves, `validate_set_88_truncation`, `validate_pow_zero_constant`,
/// and `validate_move_numeric_size_and_sign`.
#[test]
fn partial_slice_dialect_move_set88_pow_and_size_closure() {
    let mut interner = SymbolInterner::new();
    let s_arr = sym(&mut interner, "TBL");
    let s_one = sym(&mut interner, "1");
    let s_neg2 = sym(&mut interner, "-2");
    let s_two = sym(&mut interner, "2");
    let s_fh = sym(&mut interner, "FH--FCD");

    let dim = HirOccursDim {
        min: 1,
        max: 4,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let al4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let tbl2 = mk_hir_item(
        0,
        Some(s_arr),
        al4.clone(),
        16,
        vec![dim.clone(), dim.clone()],
    );
    let tbl1 = mk_hir_item(1, Some(s_arr), al4, 16, vec![dim]);
    let sub1 = SubscriptItem::Expr(Expr::Literal {
        atom: ValueAtom::Integer(s_one),
        span: sp(),
    });
    let mut sink = all_warn_sink();
    for subs in [
        vec![sub1.clone()],
        vec![sub1.clone(), sub1.clone(), sub1.clone()],
    ] {
        let _ignored = validate_subscripts_and_refmod_with_policy(
            &mk_dref_full(s_arr, Vec::new(), subs, None),
            &tbl2,
            SubscriptArityPolicy::AllowPartialTableSlice,
            RelaxedSyntaxMode::Strict,
            &interner,
            &mut sink,
        );
    }
    let _ignored = validate_subscripts_and_refmod_with_policy(
        &mk_dref_full(s_arr, Vec::new(), vec![sub1.clone(), sub1], None),
        &tbl1,
        SubscriptArityPolicy::RequireAllSubscripts,
        RelaxedSyntaxMode::Strict,
        &interner,
        &mut sink,
    );

    exercise_dialect_move_and_acu_figurative_helpers(&mut interner, &mut sink);
    exercise_set_pow_and_move_size_helpers(
        (s_arr, s_one, s_neg2, s_two, s_fh),
        &interner,
        &mut sink,
    );
}

/// Exercises private decimal/relation evaluators (`parse_dec_const_str`, `format_scaled_9_to_dec_const`,
///
/// `eval_static_dec_const`, `extract_static_int_with_items`, `check_numeric_item_constant_relation`,
/// `check_unsigned_zero_relation`, and `check_relation_literal_length`).
#[test]
fn condition_decimal_unsigned_and_refmod_relation_closure() {
    for raw in [
        "",
        "   ",
        ".",
        ".0",
        ".5",
        "0.0",
        "-0.0",
        "-1.5",
        "12A",
        "12.3B",
        "12345678901234567890",
        "1.1234567891",
    ] {
        let _ignored = parse_dec_const_str(raw);
    }
    for v9 in [0_i128, 1_500_000_000, -1_500_000_000, 2_000_000_000] {
        let _ignored = format_scaled_9_to_dec_const(v9);
    }

    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let items = setup_unit_cond_items(&mut interner, &mut symtab, sc);
    exercise_unit_static_fn_and_abbrev(sc, &symtab, &items, &mut interner);
    exercise_unit_numeric_and_alpha_relations(sc, &symtab, &items, &mut interner);
}
