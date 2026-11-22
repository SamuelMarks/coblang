//! Semantic validation for files, `MOVE` categories, arithmetic operands, subscripts, refmods, `SET`, and intrinsics.

use coblang_common::{DataItemId, Dialect, ProgramUnitId, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{
    ConstantFoldingMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirConstValue, HirDataItem, HirDecimalSign, HirExpr, HirFigurative,
    HirFileConnector, HirPlace, HirType, JustifiedSpec,
};
use coblang_syntax::ast::{
    BinaryOp, Condition, CorrespondingMode, DataDivision, DataRef, DataRefModifier,
    EnvironmentDivision, Expr, FigurativeValue, NegationMode, RelOp, SetAction, SubscriptItem,
    ValueAtom,
};

use crate::layout::SolvedDataLayout;
use crate::m14_fileio::{FileResolveEnv, resolve_unit_file_connectors};
use crate::symbols::{ResolvedSymbol, SymbolTable};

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

/// Policy governing whether a table item (`OCCURS`) may be referenced with zero subscripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptArityPolicy {
    /// Require all `OCCURS` dimensions to be subscripted.
    RequireAllSubscripts,
    /// Allow zero subscripts when referencing the whole table item (e.g. `LENGTH`, `BYTE-LENGTH`, `XML/JSON`).
    AllowUnsubscriptedTable,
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

/// Whether computational elementary items (`BINARY`, `PACKED-DECIMAL`, `FLOAT`) permit reference modification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElementaryRefModPolicy {
    /// Strict display/character/group items only (`validate_subscripts_and_refmod`).
    StrictDisplayOnly,
    /// ISO 2002+ / `GnuCOBOL` elementary storage items (`resolve_place_with_policy`).
    AllowComputational,
}

/// Whether a data item has a fixed compile-time length or dynamic (`ANY LENGTH` / `DYNAMIC LENGTH`) length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ItemLengthBounds {
    /// Fixed compile-time upper bound (`1..=max_units`).
    Static,
    /// Dynamic runtime length (`ANY LENGTH` / `DYNAMIC LENGTH`).
    DynamicAnyLength,
}

/// Contextual options for subscript and reference-modification validation.
pub(crate) struct RefModCheckOptions<'a> {
    /// Policy governing reference modification on computational items.
    pub elem_policy: ElementaryRefModPolicy,
    /// Whether the target item has fixed or dynamic length.
    pub length_bounds: ItemLengthBounds,
    /// Active compile-time constant folding policy.
    pub folding: ConstantFoldingMode,
    /// Optional `(scope, symtab)` pair for resolving level-`78` constants.
    pub const_env: Option<(ScopeId, &'a SymbolTable)>,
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

/// Validates subscripts and reference modification with full scope/folding/any-length options.
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `item` - Resolved [`HirDataItem`].
/// * `arity_policy` - Policy governing unsubscripted table references.
/// * `relaxed_syntax` - Active `-frelax-syntax-checks` mode.
/// * `opts` - Contextual [`RefModCheckOptions`].
/// * `interner` - Symbol interner for literal parsing.
/// * `sink` - Diagnostic sink.
#[must_use]
pub(crate) fn validate_place_subscripts_and_refmod(
    dref: &DataRef,
    item: &HirDataItem,
    arity_policy: SubscriptArityPolicy,
    relaxed_syntax: RelaxedSyntaxMode,
    opts: &RefModCheckOptions<'_>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> HirType {
    let expected_dims = item.dimensions.len();
    let given_dims = dref.subscripts.len();
    let allow_zero =
        arity_policy == SubscriptArityPolicy::AllowUnsubscriptedTable && given_dims == 0;

    if expected_dims == 0 && given_dims > 0 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            String::from("cannot subscript a non-table data item"),
        ));
    } else if expected_dims > 0 && !allow_zero && given_dims != expected_dims {
        let msg = format!("table item requires {expected_dims} subscript(s), found {given_dims}");
        if relaxed_syntax == RelaxedSyntaxMode::Relaxed && given_dims < expected_dims {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(dref.span),
                msg,
            ));
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                msg,
            ));
        }
    }

    for (sub, dim) in dref.subscripts.iter().zip(&item.dimensions) {
        if let SubscriptItem::Expr(expr) = sub
            && let Some(const_idx) =
                extract_static_int_in_scope(expr, opts.const_env, interner, opts.folding)
            && (const_idx < 1 || (dim.max != u32::MAX && const_idx > i128::from(dim.max)))
        {
            let msg = format!(
                "subscript `{const_idx}` is out of static bounds `1..={}`",
                dim.max
            );
            if relaxed_syntax == RelaxedSyntaxMode::Relaxed {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(expr.span()),
                    msg,
                ));
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(expr.span()),
                    msg,
                ));
            }
        }
    }

    if let Some(rm) = &dref.refmod {
        return validate_refmod_slice(rm, item, opts, interner, sink);
    }

    item.ty.clone()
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
fn validate_refmod_slice(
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

    let max_units = match &item.ty {
        HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. } => {
            i128::from(*char_len)
        }
        _ => i128::from(item.ty.static_byte_size()),
    };

    let off_opt = extract_static_int_in_scope(&rm.offset, opts.const_env, interner, opts.folding);
    let len_opt = rm
        .length
        .as_ref()
        .and_then(|le| extract_static_int_in_scope(le, opts.const_env, interner, opts.folding));

    let check_upper = opts.length_bounds == ItemLengthBounds::Static;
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
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(rm.span),
            format!("reference-modification offset `{off}` out of bounds `1..={max_units}`"),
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

/// Builds an `Alphanumeric` or `National` slice type of `units` length.
///
/// # Arguments
///
/// * `cat` - Base item category.
/// * `units` - Slice length in bytes or UTF-16 code units.
#[must_use]
const fn make_slice_type(cat: DataCategory, units: u32) -> HirType {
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

/// Validates dialect-aware `MOVE` legality, non-integer numeric restrictions, and figurative-to-numeric diagnostics.
///
/// # Arguments
///
/// * `src_expr` - AST source expression.
/// * `src_hir` - Lowered [`HirExpr`] source.
/// * `src_cat` - Source [`DataCategory`].
/// * `dst_cat` - Destination [`DataCategory`].
/// * `dialect` - Active [`DialectConfig`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(crate) fn validate_dialect_move_semantics(
    src_expr: &Expr,
    src_hir: &HirExpr,
    src_cat: DataCategory,
    dst_cat: DataCategory,
    dialect: &DialectConfig,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if src_cat == DataCategory::Group || dst_cat == DataCategory::Group {
        return;
    }
    if let Expr::Literal {
        atom: ValueAtom::Figurative(fig),
        ..
    } = src_expr
    {
        validate_figurative_move(fig, src_hir, dst_cat, dialect.base_dialect, span, sink);
        return;
    }
    if src_cat == DataCategory::Numeric
        && matches!(
            dst_cat,
            DataCategory::Alphabetic
                | DataCategory::Alphanumeric
                | DataCategory::AlphanumericEdited
                | DataCategory::National
        )
        && has_fractional_or_float_source(src_hir)
    {
        let msg = String::from(
            "invalid MOVE statement: non-integer numeric source cannot move to character item",
        );
        if dialect.screen_conflict_policy == coblang_diag::ScreenConflictPolicy::RelaxedWarning {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                msg,
            ));
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                msg,
            ));
        }
        return;
    }
    validate_move_compatibility(
        CorrespondingMode::Standard,
        src_expr,
        src_cat,
        dst_cat,
        span,
        sink,
    );
}

/// Emits dialect-specific errors or archaic/obsolete warnings for figurative `MOVE` operands.
///
/// # Arguments
///
/// * `fig` - AST [`FigurativeValue`].
/// * `src_hir` - Lowered [`HirExpr`].
/// * `dst_cat` - Destination [`DataCategory`].
/// * `dialect` - Active base [`Dialect`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
fn validate_figurative_move(
    fig: &FigurativeValue,
    src_hir: &HirExpr,
    dst_cat: DataCategory,
    dialect: Dialect,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    match (fig, dst_cat) {
        (FigurativeValue::Space, DataCategory::Numeric | DataCategory::NumericEdited) => {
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
        (FigurativeValue::LowValue | FigurativeValue::HighValue, DataCategory::Numeric) => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                String::from("`MOVE` of figurative constant to numeric item is archaic"),
            ));
        }
        (FigurativeValue::Quote, DataCategory::Numeric) => {
            if dialect == Dialect::Gnu {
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

/// Returns `true` if `src_hir` is a place or literal whose numeric representation is floating-point or has `scale > 0`.
///
/// # Arguments
///
/// * `src_hir` - Lowered source [`HirExpr`].
#[must_use]
fn has_fractional_or_float_source(src_hir: &HirExpr) -> bool {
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

/// Guaranteed and maximum byte intervals `[start, end)` within a shared storage unit.
struct OverlapInterval {
    /// Guaranteed touched half-open interval (`guar_start < guar_end` when non-empty).
    guar: (i128, i128),
    /// Maximum possible touched half-open interval.
    max: (i128, i128),
}

/// Checks a standard `MOVE` source/destination pair for definite (`-Woverlap`) or possible (`-Wpossible-overlap`) storage overlap.
///
/// # Arguments
///
/// * `src_expr` - AST source expression.
/// * `src_hir` - Lowered [`HirExpr`] source.
/// * `dst_ref` - AST destination [`DataRef`].
/// * `dst_place` - Lowered destination [`HirPlace`].
/// * `layout` - Solved Data Division layout.
/// * `const_env` - Optional `(scope, symtab)` pair for resolving level-`78` constants.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
#[expect(
    clippy::too_many_arguments,
    reason = "overlap check inspects paired AST + HIR places under layout and dialect context"
)]
pub(crate) fn check_move_storage_overlap(
    src_expr: &Expr,
    src_hir: &HirExpr,
    dst_ref: &DataRef,
    dst_place: &HirPlace,
    layout: &SolvedDataLayout,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let (Expr::Data(src_ref), HirExpr::Place(src_place)) = (src_expr, src_hir) else {
        return;
    };
    let (Some(src_item), Some(dst_item)) = (
        layout.items.get(src_place.item.as_u32() as usize),
        layout.items.get(dst_place.item.as_u32() as usize),
    ) else {
        return;
    };

    let iv_pair = if !src_ref.subscripts.is_empty() || !dst_ref.subscripts.is_empty() {
        if src_place.item != dst_place.item
            || !subscripts_provably_equal(
                &src_ref.subscripts,
                &dst_ref.subscripts,
                const_env,
                interner,
                folding,
            )
        {
            return;
        }
        let elem_sz = i128::from(src_item.ty.static_byte_size());
        (
            compute_slice_interval(
                0,
                elem_sz,
                src_ref.refmod.as_ref(),
                const_env,
                interner,
                folding,
            ),
            compute_slice_interval(
                0,
                elem_sz,
                dst_ref.refmod.as_ref(),
                const_env,
                interner,
                folding,
            ),
        )
    } else {
        if ultimate_storage_owner(src_place.item, layout)
            != ultimate_storage_owner(dst_place.item, layout)
        {
            return;
        }
        (
            compute_slice_interval(
                i128::from(src_item.byte_offset.as_u32()),
                i128::from(src_item.total_byte_size),
                src_ref.refmod.as_ref(),
                const_env,
                interner,
                folding,
            ),
            compute_slice_interval(
                i128::from(dst_item.byte_offset.as_u32()),
                i128::from(dst_item.total_byte_size),
                dst_ref.refmod.as_ref(),
                const_env,
                interner,
                folding,
            ),
        )
    };

    let (a, b) = iv_pair;
    if ranges_overlap(a.guar, b.guar) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Overlap,
            Some(span),
            String::from("overlapping `MOVE` may produce unpredictable results"),
        ));
    } else if ranges_overlap(a.max, b.max) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::PossibleOverlap,
            Some(span),
            String::from("overlapping `MOVE` may occur depending on runtime slice bounds"),
        ));
    }
}

/// Walks `parent` and `redefines` links to locate the ultimate `01`/`77` storage owner of `id`.
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `layout` - Solved Data Division layout.
#[must_use]
fn ultimate_storage_owner(mut id: DataItemId, layout: &SolvedDataLayout) -> DataItemId {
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
fn subscripts_provably_equal(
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
fn compute_slice_interval(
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
const fn ranges_overlap(a: (i128, i128), b: (i128, i128)) -> bool {
    a.0 < a.1 && b.0 < b.1 && a.0 < b.1 && b.0 < a.1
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
    let ok = matches!(cat, DataCategory::Numeric | DataCategory::BooleanBit)
        || (allow_edited_giving == EditedTargetPolicy::AllowNumericEdited
            && cat == DataCategory::NumericEdited);
    if !ok {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("arithmetic operand/target must be numeric, found `{cat:?}`"),
        ));
    }
}

/// Whether `NumericEdited` is permitted on an arithmetic destination (`GIVING` / `COMPUTE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditedTargetPolicy {
    /// Strict numeric operand/in-place target (`ADD A TO B`).
    StrictNumeric,
    /// `GIVING` / `COMPUTE` target (`Numeric` or `NumericEdited`).
    AllowNumericEdited,
}

/// Validates a `SET` sub-operation (`syn_set.bundle`).
///
/// # Arguments
///
/// * `action` - Parsed [`SetAction`].
/// * `scope` - Active scope.
/// * `items` - Program data items.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_set_action(
    action: &SetAction,
    scope: ScopeId,
    items: &[HirDataItem],
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    match action {
        SetAction::ConditionState { targets, .. } => {
            for t in targets {
                let res = symtab.resolve_symbol(
                    scope,
                    t.name.base,
                    &t.name.qualifiers,
                    t.span,
                    interner,
                    sink,
                );
                if let Some(sym_res) = res
                    && !matches!(
                        sym_res,
                        ResolvedSymbol::Condition88(_) | ResolvedSymbol::SwitchCondition { .. }
                    )
                {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(t.span),
                        String::from(
                            "`SET ... TO TRUE/FALSE` requires a level-`88` condition-name",
                        ),
                    ));
                }
            }
        }
        SetAction::StepIndex { targets, .. } => {
            for t in targets {
                if t.modifier == DataRefModifier::AddressOf {
                    continue;
                }
                if let Some(ResolvedSymbol::DataItem(id)) = symtab.resolve_symbol(
                    scope,
                    t.name.base,
                    &t.name.qualifiers,
                    t.span,
                    interner,
                    sink,
                ) && let Some(it) = items.get(id.as_u32() as usize)
                    && !matches!(
                        it.ty.category(),
                        DataCategory::Index | DataCategory::Pointer | DataCategory::Numeric
                    )
                {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(t.span),
                        String::from("`SET ... UP/DOWN BY` requires an index or pointer target"),
                    ));
                }
            }
        }
        SetAction::ToValue { targets, value } => {
            resolve_set_targets_and_rhs(
                targets,
                value,
                AddressOfTargetMode::DeferToPointerPass,
                scope,
                symtab,
                interner,
                sink,
            );
        }
        SetAction::ToEntry { targets, entry } => {
            resolve_set_targets_and_rhs(
                targets,
                entry,
                AddressOfTargetMode::ResolveImmediately,
                scope,
                symtab,
                interner,
                sink,
            );
        }
        SetAction::SwitchState { .. }
        | SetAction::LastExceptionOff
        | SetAction::Environment { .. }
        | SetAction::ScreenAttributes { .. }
        | SetAction::SetLocale { .. }
        | SetAction::FromLocale { .. } => {}
    }
}

/// Controls whether `ADDRESS OF` targets on `SET` are deferred to `m11_pointers` or resolved immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddressOfTargetMode {
    /// Defer `ADDRESS OF` targets to `m11_pointers` (`SET ADDRESS OF item TO ...`).
    DeferToPointerPass,
    /// Resolve all targets immediately (`SET prog-ptr TO ENTRY ...`).
    ResolveImmediately,
}

/// Resolves target and right-hand symbol references for `SetAction::ToValue` and `SetAction::ToEntry`.
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `rhs` - Right-hand [`Expr`].
/// * `addr_mode` - [`AddressOfTargetMode`] governing `ADDRESS OF` target resolution.
/// * `scope` - Current lexical scope.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn resolve_set_targets_and_rhs(
    targets: &[DataRef],
    rhs: &Expr,
    addr_mode: AddressOfTargetMode,
    scope: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for t in targets {
        if addr_mode == AddressOfTargetMode::DeferToPointerPass
            && t.modifier == DataRefModifier::AddressOf
        {
            continue;
        }
        let _ = symtab.resolve_symbol(
            scope,
            t.name.base,
            &t.name.qualifiers,
            t.span,
            interner,
            sink,
        );
    }
    if let Expr::Data(vref) = rhs {
        let _ = symtab.resolve_symbol(
            scope,
            vref.name.base,
            &vref.name.qualifiers,
            vref.span,
            interner,
            sink,
        );
    }
}

/// Validates known ISO / `GnuCOBOL` / `gcobol` intrinsic function name and argument count (`syn_functions.bundle`).
///
/// # Arguments
///
/// * `fn_sym` - Function name symbol.
/// * `arg_count` - Number of supplied arguments.
/// * `span` - Call span.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_intrinsic_arity(
    fn_sym: SymbolId,
    arg_count: usize,
    span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let name = interner.resolve_canonical(fn_sym).unwrap_or("");
    let Some((min_args, max_args)) = intrinsic_arity_bounds(name) else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            format!("unknown intrinsic function `{name}`"),
        ));
        return;
    };
    if arg_count < min_args || arg_count > max_args {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "`FUNCTION {name}` expects {min_args}..={max_args} argument(s), found {arg_count}"
            ),
        ));
    }
}

/// Returns `(min_args, max_args)` for all ~105 ISO / `GnuCOBOL` / `gcobol` intrinsics.
///
/// # Arguments
///
/// * `name` - Canonical uppercase intrinsic name.
#[must_use]
pub fn intrinsic_arity_bounds(name: &str) -> Option<(usize, usize)> {
    if is_nullary_intrinsic(name) {
        return Some((0, 0));
    }
    if is_unary_intrinsic(name) {
        return Some((1, 1));
    }
    match name {
        "RANDOM" => Some((0, 1)),
        "MOD"
        | "REM"
        | "ANNUITY"
        | "COMBINED-DATETIME"
        | "FORMATTED-DATE"
        | "INTEGER-OF-FORMATTED-DATE"
        | "SECONDS-FROM-FORMATTED-TIME"
        | "TEST-FORMATTED-DATETIME"
        | "BOOLEAN-OF-INTEGER"
        | "INTEGER-OF-BOOLEAN"
        | "UPOS"
        | "UWIDTH" => Some((2, 2)),
        "TRIM"
        | "DISPLAY-OF"
        | "NATIONAL-OF"
        | "LOCALE-DATE"
        | "LOCALE-TIME"
        | "LOCALE-TIME-FROM-SECONDS" => Some((1, 2)),
        "DATE-TO-YYYYMMDD" | "DAY-TO-YYYYDDD" | "YEAR-TO-YYYY" | "NUMVAL-C" | "TEST-NUMVAL-C" => {
            Some((1, 3))
        }
        "CONVERT" | "BASECONVERT" | "USUBSTR" => Some((3, 3)),
        "LOCALE-COMPARE" => Some((2, 3)),
        "STANDARD-COMPARE" | "FORMATTED-TIME" => Some((2, 4)),
        "FORMATTED-DATETIME" => Some((4, 5)),
        "FIND-STRING" => Some((2, 5)),
        "PRESENT-VALUE" => Some((2, usize::MAX)),
        "MAX" | "MIN" | "ORD-MAX" | "ORD-MIN" | "SUM" | "MEAN" | "MEDIAN" | "MIDRANGE"
        | "RANGE" | "VARIANCE" | "STANDARD-DEVIATION" | "CONCAT" | "CONCATENATE" => {
            Some((1, usize::MAX))
        }
        "SUBSTITUTE" | "SUBSTITUTE-CASE" => Some((3, usize::MAX)),
        _ => None,
    }
}

/// Returns `true` if `name` is a 0-argument intrinsic function.
///
/// # Arguments
///
/// * `name` - Canonical uppercase intrinsic name.
#[must_use]
fn is_nullary_intrinsic(name: &str) -> bool {
    matches!(
        name,
        "E" | "PI"
            | "CURRENT-DATE"
            | "WHEN-COMPILED"
            | "SECONDS-PAST-MIDNIGHT"
            | "MODULE-CALLER-ID"
            | "MODULE-DATE"
            | "MODULE-FORMATTED-DATE"
            | "MODULE-ID"
            | "MODULE-NAME"
            | "MODULE-PATH"
            | "MODULE-SOURCE"
            | "MODULE-TIME"
            | "EXCEPTION-FILE"
            | "EXCEPTION-FILE-N"
            | "EXCEPTION-LOCATION"
            | "EXCEPTION-LOCATION-N"
            | "EXCEPTION-STATEMENT"
            | "EXCEPTION-STATUS"
            | "CURRENCY-SYMBOL"
            | "UUID4"
    )
}

/// Returns `true` if `name` is a 1-argument intrinsic function.
///
/// # Arguments
///
/// * `name` - Canonical uppercase intrinsic name.
#[must_use]
fn is_unary_intrinsic(name: &str) -> bool {
    matches!(
        name,
        "ABS"
            | "ACOS"
            | "ASIN"
            | "ATAN"
            | "COS"
            | "EXP"
            | "EXP10"
            | "FACTORIAL"
            | "FRACTION-PART"
            | "HIGHEST-ALGEBRAIC"
            | "INTEGER"
            | "INTEGER-PART"
            | "LOG"
            | "LOG10"
            | "LOWEST-ALGEBRAIC"
            | "SIGN"
            | "SIN"
            | "SMALLEST-ALGEBRAIC"
            | "SQRT"
            | "TAN"
            | "INTEGER-OF-DATE"
            | "DATE-OF-INTEGER"
            | "INTEGER-OF-DAY"
            | "DAY-OF-INTEGER"
            | "BYTE-LENGTH"
            | "LENGTH"
            | "LENGTH-AN"
            | "CHAR"
            | "CHAR-NATIONAL"
            | "ORD"
            | "REVERSE"
            | "UPPER-CASE"
            | "LOWER-CASE"
            | "NUMVAL"
            | "NUMVAL-F"
            | "TEST-NUMVAL"
            | "TEST-NUMVAL-F"
            | "TEST-DATE-YYYYMMDD"
            | "TEST-DAY-YYYYDDD"
            | "BIT-OF"
            | "BIT-TO-CHAR"
            | "HEX-OF"
            | "HEX-TO-CHAR"
            | "STORED-CHAR-LENGTH"
            | "ULENGTH"
            | "USUPPLEMENTARY"
            | "UVALID"
            | "CONTENT-OF"
            | "FORMATTED-CURRENT-DATE"
    )
}

/// Evaluates simple compile-time integer literal or unary `+`/`-` integer expressions for static bounds checking.
///
/// # Arguments
///
/// * `expr` - Candidate AST expression.
/// * `interner` - Symbol interner.
#[must_use]
pub(crate) fn extract_static_int(expr: &Expr, interner: &SymbolInterner) -> Option<i128> {
    extract_static_int_in_scope(expr, None, interner, ConstantFoldingMode::Enabled)
}

/// Evaluates compile-time integer expressions (including level-`78` constants), folding `+`/`-`/`*`/`/` when `folding` is [`ConstantFoldingMode::Enabled`].
///
/// # Arguments
///
/// * `expr` - Candidate AST expression.
/// * `const_env` - Optional `(scope, symtab)` pair for resolving level-`78` constants.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
#[must_use]
pub(crate) fn extract_static_int_in_scope(
    expr: &Expr,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
) -> Option<i128> {
    match expr {
        Expr::Literal {
            atom: ValueAtom::Integer(sym),
            ..
        } => interner.resolve_original(*sym).ok()?.parse::<i128>().ok(),
        Expr::Data(dref) if dref.subscripts.is_empty() && dref.refmod.is_none() => {
            let (scope, symtab) = const_env?;
            let ResolvedSymbol::Constant(HirConstValue::Decimal { text, scale, sign }) =
                symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)?
            else {
                return None;
            };
            if scale.get() != 0 {
                return None;
            }
            let mag = interner
                .resolve_original(text)
                .ok()?
                .trim_start_matches(['+', '-'])
                .parse::<i128>()
                .ok()?;
            Some(if sign == HirDecimalSign::Negative {
                -mag
            } else {
                mag
            })
        }
        Expr::Unary { op, operand, .. } => {
            let v = extract_static_int_in_scope(operand, const_env, interner, folding)?;
            match op {
                coblang_syntax::ast::UnaryOp::Plus => Some(v),
                coblang_syntax::ast::UnaryOp::Minus => Some(-v),
            }
        }
        Expr::Binary { op, lhs, rhs, .. } if folding == ConstantFoldingMode::Enabled => {
            let l = extract_static_int_in_scope(lhs, const_env, interner, folding)?;
            let r = extract_static_int_in_scope(rhs, const_env, interner, folding)?;
            match op {
                BinaryOp::Add => l.checked_add(r),
                BinaryOp::Sub => l.checked_sub(r),
                BinaryOp::Mul => l.checked_mul(r),
                BinaryOp::Div if r != 0 => l.checked_div(r),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Evaluates an AST [`Condition`] at compile time when `folding` is [`ConstantFoldingMode::Enabled`] and operands are static integers.
///
/// # Arguments
///
/// * `cond` - Candidate [`Condition`].
/// * `const_env` - Optional `(scope, symtab)` pair for resolving level-`78` constants.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
#[must_use]
pub(crate) fn eval_static_condition(
    cond: &Condition,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
) -> Option<bool> {
    if folding == ConstantFoldingMode::Disabled {
        return None;
    }
    match cond {
        Condition::Relation {
            subject,
            op,
            rhs:
                coblang_syntax::ast::AbbrevRhs::Leaf {
                    negated,
                    op: leaf_op,
                    object,
                    ..
                },
            ..
        } => {
            let l = extract_static_int_in_scope(subject, const_env, interner, folding)?;
            let r = extract_static_int_in_scope(object, const_env, interner, folding)?;
            let eff_op = leaf_op.unwrap_or(*op);
            let raw = match eff_op {
                RelOp::Eq => l == r,
                RelOp::Ne => l != r,
                RelOp::Lt => l < r,
                RelOp::Le => l <= r,
                RelOp::Gt => l > r,
                RelOp::Ge => l >= r,
            };
            Some(match negated {
                NegationMode::Positive => raw,
                NegationMode::Negated => !raw,
            })
        }
        Condition::Not { inner, .. } => {
            eval_static_condition(inner, const_env, interner, folding).map(|v| !v)
        }
        Condition::And { lhs, rhs, .. } => Some(
            eval_static_condition(lhs, const_env, interner, folding)?
                && eval_static_condition(rhs, const_env, interner, folding)?,
        ),
        Condition::Or { lhs, rhs, .. } => Some(
            eval_static_condition(lhs, const_env, interner, folding)?
                || eval_static_condition(rhs, const_env, interner, folding)?,
        ),
        _ => None,
    }
}
