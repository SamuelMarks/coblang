//! Cohesive `moves_and_sets` submodule for `typecheck`.

use super::{
    EditedTargetPolicy, ElementaryRefModPolicy, IndexMovePolicy, ItemLengthBounds, OverlapInterval,
    RefModCheckOptions, SubscriptArityPolicy, extract_static_int_in_scope,
    validate_place_subscripts_and_refmod,
};
use crate::layout::SolvedDataLayout;
use crate::m14_fileio::{FileResolveEnv, resolve_unit_file_connectors};
use crate::symbols::SymbolTable;
use coblang_common::{DataItemId, Dialect, ProgramUnitId, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{
    ConstantFoldingMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirConstValue, HirDataItem, HirExpr, HirFigurative, HirFileConnector, HirType,
    JustifiedSpec,
};
use coblang_syntax::ast::{
    CorrespondingMode, DataDivision, DataRef, EnvironmentDivision, Expr, FigurativeValue,
    SubscriptItem, ValueAtom,
};

/// Validates `FILE-CONTROL` (`SELECT`) <-> `FILE SECTION` (`FD`/`SD`) pairing and resolves [`HirFileConnector`]s.
///
/// # Arguments
///
/// * `env` - Parsed `ENVIRONMENT DIVISION`.
/// * `data` - Parsed `DATA DIVISION`.
/// * `layout` - Solved data layout with `FD`/`SD` bindings.
/// * `scope` - Owning lexical scope.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
#[must_use]
pub fn check_and_resolve_files(
    env: &EnvironmentDivision,
    data: &DataDivision,
    layout: &SolvedDataLayout,
    scope: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Vec<HirFileConnector> {
    let default_dialect = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut items_scratch = layout.items.clone();
    let fenv = FileResolveEnv {
        unit_id: ProgramUnitId::new(0),
        scope,
        layout,
        dialect: &default_dialect,
        alphabets: &[],
        prog_collating_seq: None,
        symtab,
        interner,
    };
    resolve_unit_file_connectors(env, data, &fenv, &mut items_scratch, sink)
}

/// Validates subscript arity, static literal subscript bounds, and refmod bounds on a [`DataRef`].
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `item` - Resolved [`HirDataItem`].
/// * `interner` - Symbol interner for literal parsing.
/// * `sink` - Diagnostic sink.
#[must_use]
pub fn validate_subscripts_and_refmod(
    dref: &DataRef,
    item: &HirDataItem,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> HirType {
    validate_subscripts_and_refmod_with_policy(
        dref,
        item,
        SubscriptArityPolicy::AllowUnsubscriptedTable,
        RelaxedSyntaxMode::Strict,
        interner,
        sink,
    )
}

/// Validates subscripts and reference modification under default strict display-only rules.
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `item` - Resolved [`HirDataItem`].
/// * `arity_policy` - Policy governing unsubscripted table references.
/// * `relaxed_syntax` - Active `-frelax-syntax-checks` mode.
/// * `interner` - Symbol interner for literal parsing.
/// * `sink` - Diagnostic sink.
#[must_use]
pub fn validate_subscripts_and_refmod_with_policy(
    dref: &DataRef,
    item: &HirDataItem,
    arity_policy: SubscriptArityPolicy,
    relaxed_syntax: RelaxedSyntaxMode,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> HirType {
    let opts = RefModCheckOptions {
        elem_policy: ElementaryRefModPolicy::StrictDisplayOnly,
        length_bounds: ItemLengthBounds::Static,
        folding: ConstantFoldingMode::Enabled,
        const_env: None,
    };
    validate_place_subscripts_and_refmod(
        dref,
        item,
        arity_policy,
        relaxed_syntax,
        &opts,
        interner,
        sink,
    )
}

/// Validates a `(offset : [length])` reference modification slice and computes its slice [`HirType`].
///
/// # Arguments
///
/// * `rm` - AST reference modification spec.
/// * `item` - Resolved [`HirDataItem`].
/// * `opts` - Contextual [`RefModCheckOptions`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_refmod_slice(
    rm: &coblang_syntax::ast::RefModSpec,
    item: &HirDataItem,
    opts: &RefModCheckOptions<'_>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> HirType {
    let cat = item.ty.category();
    let bad_handle = matches!(
        cat,
        DataCategory::Pointer
            | DataCategory::Index
            | DataCategory::ObjectReference
            | DataCategory::BooleanBit
    );
    let bad_comp = opts.elem_policy == ElementaryRefModPolicy::StrictDisplayOnly
        && matches!(
            item.ty,
            HirType::FloatBinary { .. }
                | HirType::FloatDecimal { .. }
                | HirType::BinaryInt { .. }
                | HirType::PackedDecimal { .. }
        );
    if bad_handle || bad_comp {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(rm.span),
            String::from("reference modification is only valid on display/character/group items"),
        ));
    }

    let max_units = compute_static_refmod_max_units(item, opts);

    let off_opt = extract_static_int_in_scope(&rm.offset, opts.const_env, interner, opts.folding);
    let len_opt = rm
        .length
        .as_ref()
        .and_then(|le| extract_static_int_in_scope(le, opts.const_env, interner, opts.folding));

    let check_upper = matches!(
        opts.length_bounds,
        ItemLengthBounds::Static | ItemLengthBounds::StaticGroupRemaining(_)
    );
    if let Some(len_val) = len_opt
        && len_val < 1
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(rm.span),
            format!("reference-modification length `{len_val}` must be >= 1"),
        ));
    } else if let Some(off) = off_opt
        && (off < 1 || (check_upper && off > max_units))
    {
        let orig = item
            .name
            .and_then(|s| interner.resolve_original(s).ok())
            .unwrap_or("item");
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(rm.span),
            format!("offset of '{orig}' out of bounds: {off}"),
        ));
    } else if check_upper
        && let Some(len_val) = len_opt
        && len_val > max_units
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(rm.span),
            format!("reference-modification length `{len_val}` exceeds item size `{max_units}`"),
        ));
    } else if check_upper
        && let (Some(off), Some(len_val)) = (off_opt, len_opt)
        && off.saturating_add(len_val).saturating_sub(1) > max_units
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(rm.span),
            format!(
                "reference-modification slice `({off}:{len_val})` exceeds item size `{max_units}`"
            ),
        ));
    } else if check_upper {
        if off_opt.is_none() && len_opt == Some(max_units) {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(rm.span),
                String::from("suspicious reference-modification: always using max. length"),
            ));
        } else if off_opt == Some(max_units) && rm.length.is_some() && len_opt.is_none() {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(rm.span),
                String::from("suspicious reference-modification: always using max. position"),
            ));
        }
    }

    if let Some(len_val) = len_opt {
        return make_slice_type(cat, u32::try_from(len_val.max(1)).unwrap_or(1));
    }

    make_slice_type(cat, u32::try_from(max_units.max(1)).unwrap_or(1))
}

/// Computes the static upper-bound character or byte length of `item` for reference-modification validation.
///
/// # Arguments
///
/// * `item` - Resolved [`HirDataItem`].
/// * `opts` - Active [`RefModCheckOptions`].
#[must_use]
pub(super) fn compute_static_refmod_max_units(
    item: &HirDataItem,
    opts: &RefModCheckOptions<'_>,
) -> i128 {
    match (&item.ty, opts.length_bounds) {
        (_, ItemLengthBounds::StaticGroupRemaining(rem)) => i128::from(rem),
        (HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. }, _) => {
            i128::from(*char_len)
        }
        (HirType::Utf8Chars { max_chars, .. }, _) => i128::from(*max_chars),
        _ => i128::from(item.ty.static_byte_size()),
    }
}

/// Builds an `Alphanumeric` or `National` slice type of `units` length.
///
/// # Arguments
///
/// * `cat` - Base item category.
/// * `units` - Slice length in bytes or UTF-16 code units.
#[must_use]
pub(super) const fn make_slice_type(cat: DataCategory, units: u32) -> HirType {
    if matches!(cat, DataCategory::National | DataCategory::NationalEdited) {
        HirType::National {
            char_len: units,
            justified: JustifiedSpec::Left,
        }
    } else if matches!(cat, DataCategory::Utf8) {
        HirType::Utf8 { byte_len: units }
    } else {
        HirType::Alphanumeric {
            byte_len: units,
            justified: JustifiedSpec::Left,
        }
    }
}

/// Validates ISO COBOL `MOVE` category compatibility (`syn_move.bundle`).
///
/// # Arguments
///
/// * `mode` - `Standard` vs `Corresponding`.
/// * `src_expr` - AST source expression (for figurative constant rules).
/// * `src_cat` - Resolved source [`DataCategory`].
/// * `dst_cat` - Resolved destination [`DataCategory`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub fn validate_move_compatibility(
    mode: CorrespondingMode,
    src_expr: &Expr,
    src_cat: DataCategory,
    dst_cat: DataCategory,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if mode == CorrespondingMode::Corresponding {
        if src_cat != DataCategory::Group || dst_cat != DataCategory::Group {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("`MOVE CORRESPONDING` requires group operands"),
            ));
        }
        return;
    }

    if matches!(
        src_cat,
        DataCategory::Pointer | DataCategory::Index | DataCategory::ObjectReference
    ) || matches!(
        dst_cat,
        DataCategory::Pointer | DataCategory::Index | DataCategory::ObjectReference
    ) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("pointer, index, and object-reference items require `SET`, not `MOVE`"),
        ));
        return;
    }

    // Group moves treat the group as alphanumeric bytes and allow any non-pointer partner!
    if src_cat == DataCategory::Group || dst_cat == DataCategory::Group {
        return;
    }

    // Check figurative constant restrictions!
    if let Expr::Literal {
        atom: ValueAtom::Figurative(fig),
        ..
    } = src_expr
    {
        match (fig, dst_cat) {
            (FigurativeValue::Space, DataCategory::Numeric | DataCategory::NumericEdited) => {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("cannot `MOVE SPACE` to a numeric or numeric-edited item"),
                ));
            }
            (FigurativeValue::Zero, DataCategory::Alphabetic) => {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("cannot `MOVE ZERO` to an alphabetic `PIC A` item"),
                ));
            }
            (FigurativeValue::Null, _) => {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("`NULL` cannot be used in `MOVE` (use `SET ... TO NULL`)"),
                ));
            }
            _ => {}
        }
        return;
    }

    if crate::m17_charset::validate_m17_move_categories(src_cat, dst_cat, span, sink) {
        return;
    }

    let invalid = matches!(
        (src_cat, dst_cat),
        (
            DataCategory::Numeric | DataCategory::NumericEdited,
            DataCategory::Alphabetic
        ) | (
            DataCategory::Alphabetic | DataCategory::AlphanumericEdited,
            DataCategory::Numeric | DataCategory::NumericEdited
        )
    );
    if invalid {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "invalid MOVE statement: incompatible `MOVE` from `{src_cat:?}` to `{dst_cat:?}`"
            ),
        ));
    }
}

/// Emits `-Wtyping` (for `0`) or `-Wstrict-typing` (for non-zero integer literals) when moving an integer literal to a character/group destination.
///
/// # Arguments
///
/// * `int_sym` - Integer literal [`SymbolId`].
/// * `dst_cat` - Destination [`DataCategory`].
/// * `dst_def` - Optional `(def_span, dst_name, byte_size)` for `-Wtyping` definition notes.
/// * `interner` - Optional [`SymbolInterner`] for classifying `0` vs non-zero integer literals.
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(super) fn emit_integer_to_alpha_move_warning(
    int_sym: SymbolId,
    dst_cat: DataCategory,
    dst_def: Option<(SourceSpan, &str, u32)>,
    interner: Option<&SymbolInterner>,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if !matches!(
        dst_cat,
        DataCategory::Group
            | DataCategory::Alphanumeric
            | DataCategory::AlphanumericEdited
            | DataCategory::National
            | DataCategory::NationalEdited
    ) {
        return;
    }
    let is_zero_int = interner
        .and_then(|int| int.resolve_original(int_sym).ok())
        .is_some_and(|s| {
            let t = s.trim();
            !t.is_empty() && t.bytes().all(|b| b == b'0')
        });
    if is_zero_int {
        let mut diag = Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Typing,
            Some(span),
            String::from("alphanumeric value is expected"),
        );
        if let Some((def_sp, dname, bsz)) = dst_def {
            diag = diag.with_note(
                Some(def_sp),
                format!("'{dname}' defined here as PIC X({bsz:02})"),
            );
        }
        sink.emit(diag);
    } else {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::StrictTyping,
            Some(span),
            String::from("alphanumeric value is expected"),
        ));
    }
}

/// Checks whether `src_hir` is a non-integer/float numeric source moved to a character destination and emits the dialect diagnostic, returning `true` if handled.
///
/// # Arguments
///
/// * `src_hir` - Lowered [`HirExpr`] source.
/// * `cats` - `(src_cat, dst_cat)` [`DataCategory`] pair.
/// * `dialect` - Active [`DialectConfig`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(super) fn try_diagnose_fractional_to_alpha_move(
    src_hir: &HirExpr,
    cats: (DataCategory, DataCategory),
    dialect: &DialectConfig,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    let (src_cat, dst_cat) = cats;
    if src_cat != DataCategory::Numeric
        || !matches!(
            dst_cat,
            DataCategory::Alphabetic
                | DataCategory::Alphanumeric
                | DataCategory::AlphanumericEdited
                | DataCategory::National
        )
        || !has_fractional_or_float_source(src_hir)
    {
        return false;
    }
    let msg = String::from(
        "invalid MOVE statement: non-integer numeric source cannot move to character item",
    );
    let disp = dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::MoveNonintegerToAlphanumeric)
        .copied()
        .unwrap_or(
            if dialect.screen_conflict_policy == coblang_diag::ScreenConflictPolicy::RelaxedWarning
            {
                coblang_diag::FeatureDisposition::Warning
            } else {
                coblang_diag::FeatureDisposition::Error
            },
        );
    match disp {
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
        coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(span),
                String::from("MOVE of non-integer to alphanumeric"),
            ));
        }
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                msg,
            ));
        }
    }
    true
}

/// Validates figurative `MOVE` sources targeting `Pointer`, `ObjectReference`, or `Index` items,
/// returning `true` when handled.
///
/// # Arguments
///
/// * `fig` - AST [`FigurativeValue`].
/// * `dst_cat` - Destination [`DataCategory`].
/// * `index_policy` - Active [`IndexMovePolicy`] for `MOVE ZERO` to `INDEX` items.
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_figurative_special_target(
    fig: &FigurativeValue,
    dst_cat: DataCategory,
    index_policy: IndexMovePolicy,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    let forbid_idx = matches!(index_policy, IndexMovePolicy::Forbid);
    if matches!(
        dst_cat,
        DataCategory::Pointer | DataCategory::ObjectReference
    ) || (dst_cat == DataCategory::Index && (forbid_idx || *fig != FigurativeValue::Zero))
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("pointer, index, and object-reference items require `SET`, not `MOVE`"),
        ));
        return true;
    }
    if dst_cat == DataCategory::Index {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::DialectExtension,
            Some(span),
            String::from("`MOVE` with `INDEX` item is a dialect extension; prefer `SET`"),
        ));
        return true;
    }
    false
}

/// Emits dialect-specific errors or archaic/obsolete warnings for figurative `MOVE` operands.
///
/// # Arguments
///
/// * `fig` - AST [`FigurativeValue`].
/// * `src_hir` - Lowered [`HirExpr`].
/// * `dst_cat` - Destination [`DataCategory`].
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_figurative_move(
    fig: &FigurativeValue,
    src_hir: &HirExpr,
    dst_cat: DataCategory,
    dialect_cfg: &DialectConfig,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let dialect = dialect_cfg.base_dialect;
    let raw_fig_fill = dialect == Dialect::Acu
        || (dialect == Dialect::MicroFocus
            && dialect_cfg
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::MoveNonNumericLitToNumericIsZero)
                == Some(&coblang_diag::FeatureDisposition::Error));
    match (fig, dst_cat) {
        (FigurativeValue::Space, DataCategory::Numeric | DataCategory::NumericEdited) => {
            if raw_fig_fill {
                return;
            }
            if dialect == Dialect::MicroFocus {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(span),
                    String::from("source is non-numeric - substituting zero"),
                ));
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("cannot `MOVE SPACE` to a numeric or numeric-edited item"),
                ));
            }
        }
        (FigurativeValue::Zero, DataCategory::Alphabetic) => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("cannot `MOVE ZERO` to an alphabetic `PIC A` item"),
            ));
        }
        (FigurativeValue::Null, _) => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("`NULL` cannot be used in `MOVE` (use `SET ... TO NULL`)"),
            ));
        }
        (
            FigurativeValue::LowValue | FigurativeValue::HighValue | FigurativeValue::Quote,
            DataCategory::Numeric | DataCategory::NumericEdited,
        ) => {
            if !raw_fig_fill {
                emit_archaic_or_obsolete_fig_to_numeric(fig, dst_cat, dialect, span, sink);
            }
        }
        (FigurativeValue::All(_), DataCategory::Numeric) => {
            if let HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::All(bytes)),
                ..
            } = src_hir
                && bytes.iter().any(|b| !b.is_ascii_digit())
            {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(span),
                    String::from("numeric value is expected in `MOVE ALL` to numeric item"),
                ));
            }
        }
        _ => {}
    }
}

/// Emits dialect-specific archaic/obsolete diagnostics for `LOW-VALUE`/`HIGH-VALUE`/`QUOTE` moved to numeric items.
///
/// # Arguments
///
/// * `fig` - Source [`FigurativeValue`].
/// * `dst_cat` - Destination [`DataCategory`].
/// * `dialect` - Active base [`Dialect`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(super) fn emit_archaic_or_obsolete_fig_to_numeric(
    fig: &FigurativeValue,
    dst_cat: DataCategory,
    dialect: Dialect,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if dialect == Dialect::MicroFocus {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            Some(span),
            String::from("source is non-numeric - substituting zero"),
        ));
    } else if dst_cat == DataCategory::Numeric {
        if *fig == FigurativeValue::Quote && dialect == Dialect::Gnu {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                String::from("`MOVE QUOTE` to numeric item is obsolete"),
            ));
        }
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0002Obsolete,
            WarningGroup::Obsolete,
            Some(span),
            String::from("`MOVE` of figurative constant to numeric item is archaic"),
        ));
    }
}

/// Returns `true` if `src_hir` is a place or literal whose numeric representation is floating-point or has `scale > 0`.
///
/// # Arguments
///
/// * `src_hir` - Lowered source [`HirExpr`].
#[must_use]
pub(super) const fn has_fractional_or_float_source(src_hir: &HirExpr) -> bool {
    match src_hir {
        HirExpr::Place(pl) => match &pl.effective_ty {
            HirType::ZonedDecimal { scale, .. }
            | HirType::PackedDecimal { scale, .. }
            | HirType::BinaryInt { scale, .. } => scale.get() > 0,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. } => true,
            _ => false,
        },
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } => scale.get() > 0,
        HirExpr::Const {
            value: HirConstValue::Float(_),
            ..
        } => true,
        _ => false,
    }
}

/// Walks `parent` and `redefines` links to locate the ultimate `01`/`77` storage owner of `id`.
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `layout` - Solved Data Division layout.
#[must_use]
pub(super) fn ultimate_storage_owner(mut id: DataItemId, layout: &SolvedDataLayout) -> DataItemId {
    for _ in 0..64 {
        let Some(it) = layout.items.get(id.as_u32() as usize) else {
            break;
        };
        if let Some(p) = it.parent {
            id = p;
        } else if let Some(r) = it.redefines {
            id = r;
        } else {
            break;
        }
    }
    id
}

/// Returns `true` if two subscript lists are identical length and provably refer to the same index in every dimension.
///
/// # Arguments
///
/// * `lhs` - Source subscript list.
/// * `rhs` - Destination subscript list.
/// * `const_env` - Optional `(scope, symtab)` pair for resolving level-`78` constants.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
#[must_use]
pub(super) fn subscripts_provably_equal(
    lhs: &[SubscriptItem],
    rhs: &[SubscriptItem],
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
) -> bool {
    lhs.len() == rhs.len()
        && lhs.iter().zip(rhs).all(|(l, r)| match (l, r) {
            (SubscriptItem::Expr(le), SubscriptItem::Expr(re)) => {
                if let (Some(lv), Some(rv)) = (
                    extract_static_int_in_scope(le, const_env, interner, folding),
                    extract_static_int_in_scope(re, const_env, interner, folding),
                ) {
                    lv == rv
                } else if let (Expr::Data(ld), Expr::Data(rd)) = (le, re) {
                    ld.name.base == rd.name.base
                        && ld.name.qualifiers == rd.name.qualifiers
                        && ld.subscripts.is_empty()
                        && rd.subscripts.is_empty()
                        && ld.refmod.is_none()
                        && rd.refmod.is_none()
                } else {
                    false
                }
            }
            _ => false,
        })
}

/// Computes guaranteed and maximum `[start, end)` intervals for `base..base+size` under optional `rm`.
///
/// # Arguments
///
/// * `base` - 0-based base byte offset.
/// * `size` - Static byte length of the item/element.
/// * `rm` - Optional AST [`coblang_syntax::ast::RefModSpec`].
/// * `const_env` - Optional `(scope, symtab)` pair for resolving level-`78` constants.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
#[must_use]
pub(super) fn compute_slice_interval(
    base: i128,
    size: i128,
    rm: Option<&coblang_syntax::ast::RefModSpec>,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
) -> OverlapInterval {
    let full = (base, base + size);
    let Some(spec) = rm else {
        return OverlapInterval {
            guar: full,
            max: full,
        };
    };
    let off_opt = extract_static_int_in_scope(&spec.offset, const_env, interner, folding);
    let len_opt = spec
        .length
        .as_ref()
        .and_then(|le| extract_static_int_in_scope(le, const_env, interner, folding));
    match (off_opt, &spec.length, len_opt) {
        (Some(off), None, _) if off >= 1 && off <= size => {
            let iv = (base + off - 1, base + size);
            OverlapInterval { guar: iv, max: iv }
        }
        (Some(off), Some(_), Some(len)) if off >= 1 && len >= 1 && off + len - 1 <= size => {
            let iv = (base + off - 1, base + off - 1 + len);
            OverlapInterval { guar: iv, max: iv }
        }
        (Some(off), Some(_), None) if off >= 1 && off <= size => OverlapInterval {
            guar: (base + off - 1, base + off),
            max: (base + off - 1, base + size),
        },
        _ => OverlapInterval {
            guar: (0, 0),
            max: full,
        },
    }
}

/// Returns `true` if two non-empty half-open intervals `[a0, a1)` and `[b0, b1)` intersect.
///
/// # Arguments
///
/// * `a` - First `(start, end)` interval.
/// * `b` - Second `(start, end)` interval.
#[must_use]
pub(super) const fn ranges_overlap(a: (i128, i128), b: (i128, i128)) -> bool {
    let (a_start, a_end) = a;
    let (b_start, b_end) = b;
    a_start < a_end && b_start < b_end && a_start < b_end && b_start < a_end
}

/// Validates arithmetic operand (`Numeric`) and destination (`Numeric` or `GIVING NumericEdited`) categories.
///
/// # Arguments
///
/// * `cat` - Operand or target [`DataCategory`].
/// * `allow_edited_giving` - Whether `NumericEdited` is permitted (`GIVING` / `COMPUTE` destination).
/// * `span` - Operand/target span.
/// * `sink` - Diagnostic sink.
pub fn validate_arith_category(
    cat: DataCategory,
    allow_edited_giving: EditedTargetPolicy,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let ok = matches!(
        cat,
        DataCategory::Numeric | DataCategory::Index | DataCategory::BooleanBit
    ) || (allow_edited_giving == EditedTargetPolicy::AllowNumericEdited
        && cat == DataCategory::NumericEdited);
    if !ok {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("arithmetic operand/target must be numeric, found `{cat:?}`"),
        ));
    }
}
