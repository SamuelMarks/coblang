//! Modularized unit tests for `typecheck`.

use super::*;
use crate::layout::solve_data_division;
use crate::picture::PictureContext;
use crate::symbols::SymbolCandidate;
use coblang_common::{
    ByteLength, ByteOffset, DigitCount, ExpansionId, FileId, ScaleFactor, SourceFormat,
};
use coblang_diag::{SourceMap, WarningPolicy};
use coblang_hir::{
    BlankZeroSpec, DynamicOdoPresence, ExceptionCheckMask, FloatBinaryWidth, HirOccursDim,
    JustifiedSpec,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::StringPrefix;
use coblang_syntax::ast::{
    CompilationUnit, FunctionCallSyntax, GlobalVisibility, QualifiedName, RefModSpec,
    StepDirection, Stmt, TruthValue, UnaryOp,
};
use coblang_syntax::parse_preprocessed_unit;
use std::path::Path;

/// Unit test slice `part2`.
mod part2;
/// Unit test slice `part3`.
mod part3;

/// Creates a synthetic [`SourceSpan`].
fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(1),
        ByteLength::new(4),
        ExpansionId::ROOT,
    )
}

/// Interns `text` without `?` branch expansion in unit tests.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `text` - Source text to intern.
fn sym(interner: &mut SymbolInterner, text: &str) -> SymbolId {
    interner.intern(text).unwrap_or(SymbolId::new(0))
}

/// Creates a [`DiagnosticSink`] with all warning groups enabled.
fn all_warn_sink() -> DiagnosticSink {
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let _ignored = pol.apply_cli_flag("-Wdialect");
    let _ignored = pol.apply_cli_flag("-Wstrict-typing");
    let _ignored = pol.apply_cli_flag("-Wcall-params");
    DiagnosticSink::new(pol, 300)
}

/// Builds a plain [`DataRef`] for `base` with optional `qualifiers`, `subscripts`, and `refmod`.
///
/// # Arguments
///
/// * `base` - Base [`SymbolId`].
/// * `qualifiers` - Qualifier [`SymbolId`]s.
/// * `subscripts` - Subscript items.
/// * `refmod` - Optional [`RefModSpec`].
fn mk_dref_full(
    base: SymbolId,
    qualifiers: Vec<SymbolId>,
    subscripts: Vec<SubscriptItem>,
    refmod: Option<RefModSpec>,
) -> DataRef {
    DataRef {
        modifier: DataRefModifier::Plain,
        name: QualifiedName {
            base,
            qualifiers,
            span: sp(),
        },
        subscripts,
        refmod,
        span: sp(),
    }
}

/// Builds a [`RefModSpec`] from `offset` and optional `length`.
///
/// # Arguments
///
/// * `offset` - 1-based offset expression.
/// * `length` - Optional length expression.
fn mk_rm(offset: Expr, length: Option<Expr>) -> RefModSpec {
    RefModSpec {
        offset: Box::new(offset),
        length: length.map(Box::new),
        span: sp(),
    }
}

/// Builds a simple [`HirDataItem`] for `typecheck` unit tests.
///
/// # Arguments
///
/// * `id` - Raw item ID.
/// * `name` - Optional item symbol.
/// * `ty` - Item [`HirType`].
/// * `size` - Total byte size.
/// * `dims` - `OCCURS` dimensions.
fn mk_hir_item(
    id: u32,
    name: Option<SymbolId>,
    ty: HirType,
    size: u32,
    dims: Vec<HirOccursDim>,
) -> HirDataItem {
    HirDataItem {
        id: DataItemId::new(id),
        scope: ScopeId::new(0),
        name,
        level: LevelNumber::Hierarchy(1),
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: size,
        dimensions: dims,
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: sp(),
    }
}

/// Builds a single-dimension [`HirOccursDim`] vector bound to `idx_id` for `SET` tests.
///
/// # Arguments
///
/// * `mx` - Upper bound (`u32::MAX` for unbounded).
/// * `idx_id` - Associated index `DataItemId` ordinal.
fn mk_set_idx_dim(mx: u32, idx_id: u32) -> Vec<HirOccursDim> {
    vec![HirOccursDim {
        min: 1,
        max: mx,
        depending_on: None,
        element_byte_stride: 4,
        indexed_by: vec![DataItemId::new(idx_id)],
        keys: Vec::new(),
    }]
}

/// Builds [`HirDataItem`] fixtures for `SET` index/pointer/data-item validation tests.
///
/// # Arguments
///
/// * `syms` - `[s_idx, s_idx_u, s_ptr, s_al, s_num]` symbol array.
fn build_set_fixture_items(syms: [SymbolId; 5]) -> Vec<HirDataItem> {
    let [s_idx, s_idx_u, s_ptr, s_al, s_num] = syms;
    let al_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let z_ty = HirType::ZonedDecimal {
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    vec![
        mk_hir_item(0, Some(s_idx), HirType::Index, 4, Vec::new()),
        mk_hir_item(1, Some(s_idx_u), HirType::Index, 4, Vec::new()),
        mk_hir_item(2, Some(s_ptr), HirType::Pointer, 8, Vec::new()),
        mk_hir_item(3, Some(s_al), al_ty, 4, mk_set_idx_dim(5, 0)),
        mk_hir_item(4, Some(s_num), z_ty, 1, mk_set_idx_dim(u32::MAX, 1)),
    ]
}

/// Builds `(SymbolInterner, SymbolTable, ScopeId, Vec<HirDataItem>, Vec<DataRef>, [SymbolId; 8])` for `SET` tests.
fn build_set_action_fixture() -> (
    SymbolInterner,
    SymbolTable,
    ScopeId,
    Vec<HirDataItem>,
    Vec<DataRef>,
    [SymbolId; 8],
) {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let [
        s_idx,
        s_idx_u,
        s_ptr,
        s_al,
        s_num,
        s_oob,
        c_int,
        c_frac,
        c_zero,
        c_bytes,
        s3,
        s9,
    ] = [
        "IDX", "IDX-UNB", "PTR", "ALPHA", "NUM", "OOB", "C-INT", "C-FRAC", "C-ZERO", "C-BYTES",
        "3", "9",
    ]
    .map(|t| sym(&mut interner, t));
    let sc1 = ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO);
    let dec_int = HirConstValue::Decimal {
        sign: HirDecimalSign::Positive,
        text: s3,
        scale: ScaleFactor::ZERO,
    };
    let dec_frac = HirConstValue::Decimal {
        sign: HirDecimalSign::Positive,
        text: s3,
        scale: sc1,
    };
    let fig_zero = HirConstValue::Figurative(HirFigurative::Zero);
    for (nm, cand) in [
        (s_idx, ResolvedSymbol::DataItem(DataItemId::new(0))),
        (s_idx_u, ResolvedSymbol::DataItem(DataItemId::new(1))),
        (s_ptr, ResolvedSymbol::DataItem(DataItemId::new(2))),
        (s_al, ResolvedSymbol::DataItem(DataItemId::new(3))),
        (s_num, ResolvedSymbol::DataItem(DataItemId::new(4))),
        (s_oob, ResolvedSymbol::DataItem(DataItemId::new(99))),
        (c_int, ResolvedSymbol::Constant(dec_int)),
        (c_frac, ResolvedSymbol::Constant(dec_frac)),
        (c_zero, ResolvedSymbol::Constant(fig_zero)),
        (
            c_bytes,
            ResolvedSymbol::Constant(HirConstValue::Bytes(vec![b'A'])),
        ),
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
    let items = build_set_fixture_items([s_idx, s_idx_u, s_ptr, s_al, s_num]);
    let mut addr_ref = mk_dref_full(s_ptr, Vec::new(), Vec::new(), None);
    addr_ref.modifier = DataRefModifier::AddressOf;
    let targets = vec![addr_ref]
        .into_iter()
        .chain(
            [s_idx, s_idx_u, s_ptr, s_al, s_oob, s3]
                .map(|s| mk_dref_full(s, Vec::new(), Vec::new(), None)),
        )
        .collect();
    let out_syms = [s_idx, s_al, s_num, c_int, c_frac, c_zero, c_bytes, s9];
    (interner, symtab, scope, items, targets, out_syms)
}

/// Runs `StepIndex`, `ToValue`, and `ToEntry` `validate_set_action` checks across `exprs`.
///
/// # Arguments
///
/// * `exprs` - Candidate RHS operand expressions.
/// * `targets` - Target `DataRef` list.
/// * `scope` - Active [`ScopeId`].
/// * `items` - Solved [`HirDataItem`] slice.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn exercise_set_rhs_exprs(
    exprs: Vec<Expr>,
    targets: &[DataRef],
    scope: ScopeId,
    items: &[HirDataItem],
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for rhs in exprs {
        for act in [
            SetAction::StepIndex {
                targets: targets.to_vec(),
                direction: StepDirection::Up,
                amount: rhs.clone(),
            },
            SetAction::ToValue {
                targets: targets.to_vec(),
                value: rhs.clone(),
            },
            SetAction::ToEntry {
                targets: targets.to_vec(),
                entry: rhs,
            },
        ] {
            validate_set_action(&act, scope, items, symtab, interner, sink);
        }
    }
}

/// Exercises `validate_dialect_move_semantics_with_dst` and `Dialect::Acu` figurative move helpers.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
fn exercise_dialect_move_and_acu_figurative_helpers(
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let s_zero = sym(interner, "0");
    let s_blank = sym(interner, "   ");
    let s_42 = sym(interner, "42");
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut gnu_ok = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = gnu_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MoveNonintegerToAlphanumeric,
        coblang_diag::FeatureDisposition::Ok,
    );
    let z_hir = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp(),
    };
    for int_sym in [s_zero, s_blank, s_42] {
        let e_int = Expr::Literal {
            atom: ValueAtom::Integer(int_sym),
            span: sp(),
        };
        for dst_def in [Some((sp(), "WS-X", 4_u32)), None] {
            validate_dialect_move_semantics_with_dst(
                &DialectMoveCheckReq {
                    src_expr: &e_int,
                    src_hir: &z_hir,
                    cats: (DataCategory::Numeric, DataCategory::Alphanumeric),
                    dst_def,
                },
                Some(interner),
                &gnu,
                sp(),
                sink,
            );
        }
    }
    let dec_e = Expr::Literal {
        atom: ValueAtom::Decimal {
            digits: s_42,
            scale: ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO),
            sign: coblang_syntax::LiteralSign::Positive,
        },
        span: sp(),
    };
    validate_dialect_move_semantics_with_dst(
        &DialectMoveCheckReq {
            src_expr: &dec_e,
            src_hir: &z_hir,
            cats: (DataCategory::Numeric, DataCategory::Alphanumeric),
            dst_def: None,
        },
        Some(interner),
        &gnu_ok,
        sp(),
        sink,
    );
    validate_figurative_move(
        &FigurativeValue::Space,
        &z_hir,
        DataCategory::Numeric,
        &DialectConfig::for_dialect(Dialect::Acu),
        sp(),
        sink,
    );
    validate_figurative_move(
        &FigurativeValue::LowValue,
        &z_hir,
        DataCategory::Numeric,
        &DialectConfig::for_dialect(Dialect::Acu),
        sp(),
        sink,
    );
    emit_archaic_or_obsolete_fig_to_numeric(
        &FigurativeValue::Quote,
        DataCategory::Numeric,
        Dialect::Acu,
        sp(),
        sink,
    );
    emit_archaic_or_obsolete_fig_to_numeric(
        &FigurativeValue::HighValue,
        DataCategory::NumericEdited,
        Dialect::Gnu,
        sp(),
        sink,
    );
}

/// Exercises `SET` `FH--FCD` subscript/refmod, `validate_set_88_truncation`, `validate_pow_zero_constant`,
/// and `validate_move_numeric_size_and_sign` branches.
///
/// # Arguments
///
/// * `syms` - `(s_arr, s_one, s_neg2, s_two, s_fh)` symbols.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn exercise_set_pow_and_move_size_helpers(
    syms: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (s_arr, s_one, s_neg2, s_two, s_fh) = syms;
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let sub1 = SubscriptItem::Expr(Expr::Literal {
        atom: ValueAtom::Integer(s_one),
        span: sp(),
    });
    let rm = mk_rm(
        Expr::Literal {
            atom: ValueAtom::Integer(s_one),
            span: sp(),
        },
        None,
    );
    for (subs, r_opt) in [(vec![sub1], None), (Vec::new(), Some(rm))] {
        let mut rhs = mk_dref_full(s_fh, Vec::new(), subs, r_opt);
        rhs.modifier = DataRefModifier::AddressOf;
        validate_set_action(
            &SetAction::ToValue {
                targets: vec![mk_dref_full(s_arr, Vec::new(), Vec::new(), None)],
                value: Expr::Data(rhs),
            },
            sc,
            &[],
            &symtab,
            interner,
            sink,
        );
    }

    let al2 = HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    };
    validate_set_88_truncation(
        &HirConstValue::Bytes(b"ABCD".to_vec()),
        &al2,
        interner,
        sp(),
        sink,
    );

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
        Expr::Data(mk_dref_full(s_arr, Vec::new(), Vec::new(), None)),
    ] {
        validate_pow_zero_constant(&z_expr, &exp, sc, &symtab, sp(), interner, sink);
    }

    let z2 = HirType::ZonedDecimal {
        digits: DigitCount::try_new(2).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let z4 = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    for (src_ty, dst_ty) in [
        (z4.clone(), z2.clone()),
        (z2.clone(), z4),
        (HirType::Pointer, z2),
    ] {
        let pl = HirExpr::Place(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: src_ty,
            check_mask: ExceptionCheckMask::NONE,
            span: sp(),
        });
        validate_move_numeric_size_and_sign(&pl, &dst_ty, interner, sp(), sink);
    }
    for bytes in [b"ABCD".to_vec(), b"AB  ".to_vec(), b"A".to_vec()] {
        validate_move_numeric_size_and_sign(
            &HirExpr::Const {
                value: HirConstValue::Bytes(bytes),
                span: sp(),
            },
            &al2,
            interner,
            sp(),
            sink,
        );
    }
}

/// Builds [`HirDataItem`]s and symbol bindings for condition diagnostic unit tests.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `symtab` - Mutable [`SymbolTable`].
/// * `sc` - Target [`ScopeId`].
fn setup_unit_cond_items(
    interner: &mut SymbolInterner,
    symtab: &mut SymbolTable,
    sc: ScopeId,
) -> Vec<HirDataItem> {
    let d = |n: u8| DigitCount::try_new(n).unwrap_or(DigitCount::ONE);
    let s = |n: i16| ScaleFactor::try_new(n).unwrap_or(ScaleFactor::ZERO);
    let z_uns = |dig: u8, sc_n: i16| HirType::ZonedDecimal {
        digits: d(dig),
        scale: s(sc_n),
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let defs: [(&str, HirType); 9] = [
        ("U-99", z_uns(2, 0)),
        (
            "S-99V9",
            HirType::PackedDecimal {
                digits: d(3),
                scale: s(1),
                sign: Signedness::Signed,
                unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            },
        ),
        ("P-SCALED", z_uns(2, -2)),
        ("BIG-20", z_uns(20, 0)),
        ("FRAC-10", z_uns(12, 10)),
        (
            "FLT-UNS",
            HirType::BinaryInt {
                byte_width: 4,
                digits: d(9),
                scale: s(0),
                sign: Signedness::Unsigned,
                endian: coblang_hir::BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
        ),
        (
            "AL-4",
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Left,
            },
        ),
        (
            "NAT-3",
            HirType::National {
                char_len: 3,
                justified: JustifiedSpec::Left,
            },
        ),
        (
            "ODO-G",
            HirType::Group {
                static_byte_len: 8,
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
            },
        ),
    ];
    let mut out = Vec::new();
    for (idx, (nm, ty)) in defs.into_iter().enumerate() {
        let id = u32::try_from(idx).unwrap_or(0);
        let sym_id = sym(interner, nm);
        let sz = ty.static_byte_size();
        out.push(mk_hir_item(id, Some(sym_id), ty, sz, Vec::new()));
        symtab.insert_symbol(
            sc,
            sym_id,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(id)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    bind_unit_cond_table_and_dangling(&mut out, interner, symtab, sc);
    out
}

/// Appends the `ARR-1` table item and dangling/uninterned bindings onto `out` and `symtab`.
///
/// # Arguments
///
/// * `out` - Output [`HirDataItem`] vector.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `symtab` - Mutable [`SymbolTable`].
/// * `sc` - Target [`ScopeId`].
fn bind_unit_cond_table_and_dangling(
    out: &mut Vec<HirDataItem>,
    interner: &mut SymbolInterner,
    symtab: &mut SymbolTable,
    sc: ScopeId,
) {
    let arr_sym = sym(interner, "ARR-1");
    out.push(mk_hir_item(
        9,
        Some(arr_sym),
        HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        },
        4,
        vec![HirOccursDim {
            min: 1,
            max: 2,
            element_byte_stride: 2,
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
        }],
    ));
    let dang_sym = sym(interner, "DANG-IT");
    for (sid, raw_id) in [
        (arr_sym, 9_u32),
        (dang_sym, 999),
        (SymbolId::new(777_777), 0),
    ] {
        symtab.insert_symbol(
            sc,
            sid,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(raw_id)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
}

/// Exercises `extract_static_int_with_items`, `BitNot`, `validate_abbrev_rhs_diagnostics` spans, and `SignCheck`.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `interner` - Mutable [`SymbolInterner`].
fn exercise_unit_static_fn_and_abbrev(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &mut SymbolInterner,
) {
    let mut sink = all_warn_sink();
    let s_five = sym(interner, "5");
    let s_al = sym(interner, "AL-4");
    let int5 = Expr::Literal {
        atom: ValueAtom::Integer(s_five),
        span: sp(),
    };
    let rm1 = mk_rm(int5.clone(), None);
    let bitnot5 = Expr::Unary {
        op: UnaryOp::BitNot,
        operand: Box::new(int5.clone()),
        span: sp(),
    };
    let bin_obj = Expr::Binary {
        op: BinaryOp::Add,
        lhs: Box::new(bitnot5),
        rhs: Box::new(int5.clone()),
        span: sp(),
    };

    let other_file_sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(50),
        ByteLength::new(10),
        ExpansionId::ROOT,
    );
    let wider_sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(0),
        ByteLength::new(40),
        ExpansionId::ROOT,
    );
    for r_sp in [other_file_sp, sp(), wider_sp] {
        let cond = Condition::Relation {
            subject: int5.clone(),
            op: RelOp::Eq,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Positive,
                op: None,
                object: bin_obj.clone(),
                span: sp(),
            },
            span: r_sp,
        };
        validate_condition_diagnostics(&cond, sc, symtab, items, &[], interner, &mut sink);
        validate_condition_diagnostics_with_folding(
            &cond,
            (sc, symtab),
            items,
            &[],
            ConstantFoldingMode::Disabled,
            interner,
            &mut sink,
        );
    }

    for dref_v in [
        mk_dref_full(s_al, Vec::new(), vec![SubscriptItem::Expr(int5)], None),
        mk_dref_full(s_al, Vec::new(), Vec::new(), Some(rm1.clone())),
    ] {
        let _ignored = extract_static_int_with_items(
            &Expr::Data(dref_v.clone()),
            (sc, symtab),
            items,
            interner,
            ConstantFoldingMode::Enabled,
        );
        let _ignored = extract_string_const_bytes(&Expr::Data(dref_v.clone()), Some((sc, symtab)));
        let _ignored = eval_static_dec_const(
            &Expr::Data(dref_v),
            Some((sc, symtab)),
            interner,
            ConstantFoldingMode::Enabled,
        );
    }
    let _ignored = eval_static_dec_const(
        &bin_obj,
        Some((sc, symtab)),
        interner,
        ConstantFoldingMode::Disabled,
    );
    exercise_unit_fn_length_matrix(sc, symtab, items, (s_five, s_al), rm1, interner, &mut sink);
}

/// Exercises `extract_static_int_with_items` across `LENGTH` / `BYTE-LENGTH` call shapes and `SignCheck` literals.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `base_syms` - `(s_five, s_al)` symbols.
/// * `rm1` - Reference modification fixture.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
fn exercise_unit_fn_length_matrix(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    base_syms: (SymbolId, SymbolId),
    rm1: RefModSpec,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (s_five, s_al) = base_syms;
    let fn_char_len = sym(interner, "LENGTH");
    let fn_byte_len = sym(interner, "BYTE-LENGTH");
    let s_nat = sym(interner, "NAT-3");
    let s_odo = sym(interner, "ODO-G");
    let s_arr = sym(interner, "ARR-1");
    let s_dang = sym(interner, "DANG-IT");
    let int5 = Expr::Literal {
        atom: ValueAtom::Integer(s_five),
        span: sp(),
    };
    let plain = |sid: SymbolId| Expr::Data(mk_dref_full(sid, Vec::new(), Vec::new(), None));
    for (fn_s, arg_e) in [
        (fn_char_len, plain(s_al)),
        (fn_char_len, plain(s_nat)),
        (fn_byte_len, plain(s_nat)),
        (fn_char_len, plain(s_odo)),
        (fn_char_len, plain(s_arr)),
        (fn_char_len, plain(s_dang)),
        (fn_char_len, plain(SymbolId::new(777_999))),
        (SymbolId::new(777_998), plain(s_al)),
        (s_five, plain(s_al)),
        (
            fn_char_len,
            Expr::Data(mk_dref_full(
                s_al,
                Vec::new(),
                vec![SubscriptItem::Expr(int5.clone())],
                None,
            )),
        ),
        (
            fn_char_len,
            Expr::Data(mk_dref_full(s_al, Vec::new(), Vec::new(), Some(rm1))),
        ),
        (fn_char_len, int5.clone()),
    ] {
        let fc = Expr::FunctionCall {
            name: fn_s,
            syntax: FunctionCallSyntax::ExplicitKeyword,
            args: vec![SubscriptItem::Expr(arg_e)],
            refmod: None,
            span: sp(),
        };
        let _ignored = extract_static_int_with_items(
            &fc,
            (sc, symtab),
            items,
            interner,
            ConstantFoldingMode::Enabled,
        );
    }
    let sign_lit = Condition::SignCheck {
        subject: int5,
        polarity: NegationMode::Positive,
        sign: SignCheckKind::Negative,
        span: sp(),
    };
    validate_condition_diagnostics(&sign_lit, sc, symtab, items, &[], interner, sink);
}

/// Exercises `eval_static_dec_const`, `check_numeric_item_constant_relation`, `check_unsigned_zero_relation`,
/// `extract_alpha_cmp_lit_bytes`, and `check_relation_literal_length`.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `interner` - Mutable [`SymbolInterner`].
fn exercise_unit_numeric_and_alpha_relations(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &mut SymbolInterner,
) {
    let mut sink = all_warn_sink();
    let mut local_st = SymbolTable::default();
    let psc = local_st.create_scope(None);
    for nm in [
        "U-99",
        "S-99V9",
        "P-SCALED",
        "BIG-20",
        "FRAC-10",
        "FLT-UNS",
        "AL-4",
        "DANG-IT",
        "NOT-BOUND",
    ] {
        let sid = sym(interner, nm);
        if let Some(target) = symtab.resolve_symbol_silent(sc, sid, &[]) {
            local_st.insert_symbol(
                psc,
                sid,
                SymbolCandidate {
                    target,
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Global,
                },
            );
        }
    }
    let lsc = local_st.create_scope(Some(psc));
    exercise_unit_string_const_relations(lsc, &mut local_st, items, interner, &mut sink);

    let const_exprs = build_unit_dec_const_exprs(&mut local_st, lsc, interner);
    let s_one = sym(interner, "1");
    let one_e = Expr::Literal {
        atom: ValueAtom::Integer(s_one),
        span: sp(),
    };
    let u99_rm = Expr::Data(mk_dref_full(
        sym(interner, "U-99"),
        Vec::new(),
        Vec::new(),
        Some(mk_rm(one_e.clone(), None)),
    ));
    let _ignored = check_numeric_item_constant_relation(
        &u99_rm,
        &one_e,
        RelOp::Eq,
        sp(),
        RelationDiagEnv {
            scope: lsc,
            symtab: &local_st,
            folding: ConstantFoldingMode::Enabled,
            items,
            interner,
        },
        &mut sink,
    );
    for lhs_nm in ["U-99", "S-99V9", "P-SCALED", "BIG-20", "FRAC-10", "DANG-IT"] {
        let lhs = Expr::Data(mk_dref_full(
            sym(interner, lhs_nm),
            Vec::new(),
            Vec::new(),
            None,
        ));
        for rhs_e in &const_exprs {
            for op in [
                RelOp::Eq,
                RelOp::Ne,
                RelOp::Lt,
                RelOp::Le,
                RelOp::Gt,
                RelOp::Ge,
            ] {
                let rel = Condition::Relation {
                    subject: lhs.clone(),
                    op,
                    rhs: AbbrevRhs::Leaf {
                        negated: NegationMode::Positive,
                        op: None,
                        object: rhs_e.clone(),
                        span: sp(),
                    },
                    span: sp(),
                };
                validate_condition_diagnostics(
                    &rel,
                    lsc,
                    &local_st,
                    items,
                    &[],
                    interner,
                    &mut sink,
                );
            }
        }
    }
    exercise_unit_unsigned_zero_and_alpha_refmod(lsc, &local_st, items, interner, &mut sink);
}

/// Exercises constant string relation folding and negated relational operators in `local_st`.
///
/// # Arguments
///
/// * `lsc` - Active [`ScopeId`].
/// * `local_st` - Mutable [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
fn exercise_unit_string_const_relations(
    lsc: ScopeId,
    local_st: &mut SymbolTable,
    items: &[HirDataItem],
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let k_str = sym(interner, "K-STR-C");
    local_st.insert_symbol(
        lsc,
        k_str,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Bytes(b"ABCDE".to_vec())),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let k_str_e = Expr::Data(mk_dref_full(k_str, Vec::new(), Vec::new(), None));
    let eq_c = Condition::Relation {
        subject: k_str_e.clone(),
        op: RelOp::Eq,
        rhs: AbbrevRhs::Leaf {
            negated: NegationMode::Positive,
            op: None,
            object: k_str_e,
            span: sp(),
        },
        span: sp(),
    };
    validate_condition_diagnostics(&eq_c, lsc, local_st, items, &[], interner, sink);
    let al_e = Expr::Data(mk_dref_full(
        sym(interner, "AL-4"),
        Vec::new(),
        Vec::new(),
        None,
    ));
    for op in [
        RelOp::Eq,
        RelOp::Ne,
        RelOp::Lt,
        RelOp::Le,
        RelOp::Gt,
        RelOp::Ge,
    ] {
        let cond = Condition::Relation {
            subject: Expr::Literal {
                atom: ValueAtom::String {
                    bytes: b"ABCDE".to_vec(),
                    prefix: StringPrefix::Plain,
                },
                span: sp(),
            },
            op,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Negated,
                op: None,
                object: al_e.clone(),
                span: sp(),
            },
            span: sp(),
        };
        validate_condition_diagnostics(&cond, lsc, local_st, items, &[], interner, sink);
        validate_condition_diagnostics_with_folding(
            &cond,
            (lsc, local_st),
            items,
            &[],
            ConstantFoldingMode::Disabled,
            interner,
            sink,
        );
    }
}

/// Builds decimal, unary, binary, string, and constant `DataRef` candidates for `eval_static_dec_const`.
///
/// # Arguments
///
/// * `st` - Mutable [`SymbolTable`].
/// * `lsc` - Target [`ScopeId`].
/// * `interner` - Mutable [`SymbolInterner`].
fn build_unit_dec_const_exprs(
    st: &mut SymbolTable,
    lsc: ScopeId,
    interner: &mut SymbolInterner,
) -> Vec<Expr> {
    let sc_fn = |n: i16| ScaleFactor::try_new(n).unwrap_or(ScaleFactor::ZERO);
    let mut out = Vec::new();
    for (knm, ktxt, ksc, ksgn) in [
        ("K-NEG-1", "15", 1_i16, HirDecimalSign::Negative),
        ("K-NEG-2", "-15", 0, HirDecimalSign::Negative),
        ("K-DOT", "1.25", 2, HirDecimalSign::UnsignedOrEmbedded),
        ("K-FRAC", "5", 3, HirDecimalSign::UnsignedOrEmbedded),
    ] {
        let ksym = sym(interner, knm);
        let tsym = sym(interner, ktxt);
        st.insert_symbol(
            lsc,
            ksym,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                    text: tsym,
                    scale: sc_fn(ksc),
                    sign: ksgn,
                }),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        out.push(Expr::Data(mk_dref_full(ksym, Vec::new(), Vec::new(), None)));
    }
    let kz = sym(interner, "K-ZERO-C");
    st.insert_symbol(
        lsc,
        kz,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Figurative(HirFigurative::Zero)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    out.push(Expr::Data(mk_dref_full(kz, Vec::new(), Vec::new(), None)));
    for raw in ["99", "-99", "99.9", "-99.9", "9999", "-9999"] {
        out.push(Expr::Literal {
            atom: ValueAtom::Integer(sym(interner, raw)),
            span: sp(),
        });
    }
    append_unit_dec_arith_exprs(&mut out, interner);
    out
}

/// Appends decimal unary, binary, and string literal candidates onto `out`.
///
/// # Arguments
///
/// * `out` - Output [`Expr`] vector.
/// * `interner` - Mutable [`SymbolInterner`].
fn append_unit_dec_arith_exprs(out: &mut Vec<Expr>, interner: &mut SymbolInterner) {
    let sc_fn = |n: i16| ScaleFactor::try_new(n).unwrap_or(ScaleFactor::ZERO);
    let d_pos = sym(interner, "125");
    let d_neg = sym(interner, "-125");
    let d_tiny = sym(interner, "5");
    for (dig, sc_n, lsign) in [
        (d_pos, 0_i16, coblang_syntax::LiteralSign::Positive),
        (d_pos, 2, coblang_syntax::LiteralSign::Negative),
        (d_neg, 2, coblang_syntax::LiteralSign::Negative),
        (d_tiny, 3, coblang_syntax::LiteralSign::Negative),
    ] {
        let de = Expr::Literal {
            atom: ValueAtom::Decimal {
                digits: dig,
                scale: sc_fn(sc_n),
                sign: lsign,
            },
            span: sp(),
        };
        out.push(de.clone());
        out.push(Expr::Unary {
            op: UnaryOp::Plus,
            operand: Box::new(de.clone()),
            span: sp(),
        });
        out.push(Expr::Unary {
            op: UnaryOp::Minus,
            operand: Box::new(de),
            span: sp(),
        });
    }
    let d_zero = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Zero),
        span: sp(),
    };
    out.push(Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Space),
        span: sp(),
    });
    let d15 = Expr::Literal {
        atom: ValueAtom::Decimal {
            digits: d_pos,
            scale: sc_fn(1),
            sign: coblang_syntax::LiteralSign::Positive,
        },
        span: sp(),
    };
    out.push(Expr::Unary {
        op: UnaryOp::Minus,
        operand: Box::new(d_zero.clone()),
        span: sp(),
    });
    out.push(Expr::Unary {
        op: UnaryOp::BitNot,
        operand: Box::new(d15.clone()),
        span: sp(),
    });
    for bytes in [b"15".to_vec(), Vec::new(), b"AB".to_vec(), vec![0xFF]] {
        out.push(Expr::Literal {
            atom: ValueAtom::String {
                bytes,
                prefix: StringPrefix::Plain,
            },
            span: sp(),
        });
    }
    for bop in [
        BinaryOp::Add,
        BinaryOp::Sub,
        BinaryOp::Mul,
        BinaryOp::Div,
        BinaryOp::Pow,
    ] {
        out.push(Expr::Binary {
            op: bop,
            lhs: Box::new(d15.clone()),
            rhs: Box::new(d15.clone()),
            span: sp(),
        });
    }
    out.push(Expr::Binary {
        op: BinaryOp::Sub,
        lhs: Box::new(d_zero.clone()),
        rhs: Box::new(d15.clone()),
        span: sp(),
    });
    out.push(Expr::Binary {
        op: BinaryOp::Div,
        lhs: Box::new(d15),
        rhs: Box::new(d_zero),
        span: sp(),
    });
}

/// Exercises `check_unsigned_zero_relation` on `FullBinaryRange` items and `check_relation_literal_length` refmods.
///
/// # Arguments
///
/// * `lsc` - Active [`ScopeId`].
/// * `local_st` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
fn exercise_unit_unsigned_zero_and_alpha_refmod(
    lsc: ScopeId,
    local_st: &SymbolTable,
    items: &[HirDataItem],
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let zero_e = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Zero),
        span: sp(),
    };
    let flt_uns = Expr::Data(mk_dref_full(
        sym(interner, "FLT-UNS"),
        Vec::new(),
        Vec::new(),
        None,
    ));
    for (l, r, op) in [
        (zero_e.clone(), flt_uns.clone(), RelOp::Gt),
        (zero_e.clone(), flt_uns.clone(), RelOp::Eq),
        (flt_uns, zero_e, RelOp::Lt),
    ] {
        let rel = Condition::Relation {
            subject: l,
            op,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Positive,
                op: None,
                object: r,
                span: sp(),
            },
            span: sp(),
        };
        validate_condition_diagnostics(&rel, lsc, local_st, items, &[], interner, sink);
    }

    let s_al = sym(interner, "AL-4");
    let mk_int = |s: &str, int: &mut SymbolInterner| Expr::Literal {
        atom: ValueAtom::Integer(sym(int, s)),
        span: sp(),
    };
    let e0 = mk_int("0", interner);
    let e2 = mk_int("2", interner);
    let e10 = mk_int("10", interner);
    let rm_dref = |rm_opt| Expr::Data(mk_dref_full(s_al, Vec::new(), Vec::new(), rm_opt));
    let lhs_list = [
        rm_dref(None),
        rm_dref(Some(mk_rm(e0.clone(), Some(e2.clone())))),
        rm_dref(Some(mk_rm(e10, Some(e2.clone())))),
        rm_dref(Some(mk_rm(e2.clone(), Some(e0)))),
        rm_dref(Some(mk_rm(e2.clone(), Some(e2)))),
    ];
    let dec_lit = |s: &str, sc_n: i16, sgn, int: &mut SymbolInterner| Expr::Literal {
        atom: ValueAtom::Decimal {
            digits: sym(int, s),
            scale: ScaleFactor::try_new(sc_n).unwrap_or(ScaleFactor::ZERO),
            sign: sgn,
        },
        span: sp(),
    };
    let lits = [
        dec_lit("12345", 0, coblang_syntax::LiteralSign::Negative, interner),
        dec_lit("-12345", 2, coblang_syntax::LiteralSign::Negative, interner),
        dec_lit("5", 5, coblang_syntax::LiteralSign::Positive, interner),
    ];
    for lhs in &lhs_list {
        for lit in &lits {
            for op in [RelOp::Eq, RelOp::Ne, RelOp::Lt] {
                let rel = Condition::Relation {
                    subject: lhs.clone(),
                    op,
                    rhs: AbbrevRhs::Leaf {
                        negated: NegationMode::Positive,
                        op: None,
                        object: lit.clone(),
                        span: sp(),
                    },
                    span: sp(),
                };
                validate_condition_diagnostics(&rel, lsc, local_st, items, &[], interner, sink);
            }
        }
    }
}
