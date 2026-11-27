//! Semantic validation for files, `MOVE` categories, arithmetic operands, subscripts, refmods, `SET`, and intrinsics.

use std::collections::BTreeSet;

use coblang_common::{
    DataItemId, Dialect, LevelNumber, ProgramUnitId, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    ConstantFoldingMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirCondition88, HirConstValue, HirDataItem, HirDecimalSign, HirExpr,
    HirFigurative, HirFileConnector, HirPlace, HirStorageSection, HirType, JustifiedSpec,
    NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    AbbrevRhs, BinaryOp, Condition, CorrespondingMode, DataDivision, DataRef, DataRefModifier,
    EnvironmentDivision, Expr, FigurativeValue, NegationMode, RelOp, SetAction, SignCheckKind,
    SubscriptItem, ValueAtom,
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
    let is_inherited_only_element = item.total_byte_size == item.ty.static_byte_size()
        && item
            .dimensions
            .last()
            .is_some_and(|d| d.max != u32::MAX && d.max > 1);
    let allow_zero = arity_policy == SubscriptArityPolicy::AllowUnsubscriptedTable
        && given_dims <= expected_dims
        && !(dref.modifier == DataRefModifier::Plain
            && relaxed_syntax == RelaxedSyntaxMode::Relaxed
            && given_dims < expected_dims
            && is_inherited_only_element);

    if expected_dims == 0 && given_dims > 0 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            String::from("cannot subscript a non-table data item"),
        ));
    } else if expected_dims > 0 && !allow_zero && given_dims != expected_dims {
        if relaxed_syntax == RelaxedSyntaxMode::Relaxed && given_dims < expected_dims {
            let lbl = interner.resolve_original(dref.name.base).unwrap_or("item");
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(dref.span),
                format!("subscript missing for '{lbl}' - defaulting to 1"),
            ));
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                format!("table item requires {expected_dims} subscript(s), found {given_dims}"),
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
    if matches!(
        src_expr,
        Expr::Literal {
            atom: ValueAtom::Integer(_),
            ..
        }
    ) && matches!(
        dst_cat,
        DataCategory::Group
            | DataCategory::Alphanumeric
            | DataCategory::AlphanumericEdited
            | DataCategory::National
            | DataCategory::NationalEdited
    ) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::StrictTyping,
            Some(span),
            String::from("alphanumeric value is expected"),
        ));
    }
    if src_cat == DataCategory::Group || dst_cat == DataCategory::Group {
        return;
    }
    let index_policy = if dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed
        || dialect.profile_name.starts_with("rm")
        || matches!(
            dialect.base_dialect,
            Dialect::Gnu | Dialect::MicroFocus | Dialect::Acu | Dialect::XOpen | Dialect::Bs2000
        ) {
        IndexMovePolicy::AllowExtension
    } else {
        IndexMovePolicy::Forbid
    };
    if let Expr::Literal {
        atom: ValueAtom::Figurative(fig),
        ..
    } = src_expr
    {
        if !validate_figurative_special_target(fig, dst_cat, index_policy, span, sink) {
            validate_figurative_move(fig, src_hir, dst_cat, dialect.base_dialect, span, sink);
        }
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
    if matches!(index_policy, IndexMovePolicy::AllowExtension)
        && (src_cat == DataCategory::Index || dst_cat == DataCategory::Index)
        && !matches!(
            src_cat,
            DataCategory::Pointer | DataCategory::ObjectReference
        )
        && !matches!(
            dst_cat,
            DataCategory::Pointer | DataCategory::ObjectReference
        )
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::DialectExtension,
            Some(span),
            String::from("`MOVE` with `INDEX` item is a dialect extension; prefer `SET`"),
        ));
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

/// Dialect policy governing `MOVE` statements involving `USAGE INDEX` operands.
#[derive(Clone, Copy)]
enum IndexMovePolicy {
    /// Reject `MOVE` to/from `INDEX` items per strict ISO COBOL.
    Forbid,
    /// Permit `MOVE` with `INDEX` items as a dialect extension warning.
    AllowExtension,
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
fn validate_figurative_special_target(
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
    validate_move_numeric_size_and_sign(src_hir, &dst_place.effective_ty, interner, span, sink);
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
        SetAction::StepIndex {
            targets, amount, ..
        } => {
            validate_set_step_index(targets, amount, scope, items, symtab, interner, sink);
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
            validate_set_index_to_value(targets, value, scope, items, symtab, interner, sink);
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

/// Validates target categories and step-amount integer rules on `SET ... UP/DOWN BY` (`syn_occurs/0016`).
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `amount` - Step amount [`Expr`].
/// * `scope` - Current lexical scope.
/// * `items` - Solved [`HirDataItem`] slice.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_set_step_index(
    targets: &[DataRef],
    amount: &Expr,
    scope: ScopeId,
    items: &[HirDataItem],
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if let Expr::Data(vref) = amount {
        let _ = symtab.resolve_symbol(
            scope,
            vref.name.base,
            &vref.name.qualifiers,
            vref.span,
            interner,
            sink,
        );
    }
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
        {
            let cat = it.ty.category();
            if !matches!(
                cat,
                DataCategory::Index | DataCategory::Pointer | DataCategory::Numeric
            ) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(t.span),
                    String::from("`SET ... UP/DOWN BY` requires an index or pointer target"),
                ));
            } else if cat == DataCategory::Index
                && !is_valid_set_index_operand(
                    amount,
                    SetHandleOperandPolicy::IntegerOnly,
                    scope,
                    symtab,
                    items,
                )
            {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(amount.span()),
                    String::from("an integer, INDEX, or a POINTER is expected here"),
                ));
            }
        }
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

/// Validates operand type compatibility and static `OCCURS` bounds on `SET <index> TO <value>` (`syn_occurs/0015..0016`).
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `value` - Right-hand [`Expr`].
/// * `scope` - Current lexical scope.
/// * `items` - Solved [`HirDataItem`] slice.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_set_index_to_value(
    targets: &[DataRef],
    value: &Expr,
    scope: ScopeId,
    items: &[HirDataItem],
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let static_val = extract_set_static_int(value, scope, symtab, interner);
    let mut emitted_rhs_err = false;
    for t in targets {
        if t.modifier == DataRefModifier::AddressOf {
            continue;
        }
        let Some(ResolvedSymbol::DataItem(tid)) =
            symtab.resolve_symbol_silent(scope, t.name.base, &t.name.qualifiers)
        else {
            continue;
        };
        let Some(it) = items.get(tid.as_u32() as usize) else {
            continue;
        };
        if it.ty.category() != DataCategory::Index {
            continue;
        }
        if !is_valid_set_index_operand(
            value,
            SetHandleOperandPolicy::AllowHandles,
            scope,
            symtab,
            items,
        ) {
            if !emitted_rhs_err {
                emitted_rhs_err = true;
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(value.span()),
                    String::from("an integer, INDEX, or a POINTER is expected here"),
                ));
            }
            continue;
        }
        if let (Some(max_bound), Some(v)) = (indexed_by_upper_bound(tid, items), static_val)
            && (v < 1 || v > i128::from(max_bound))
        {
            let lbl = interner.resolve_original(t.name.base).unwrap_or("index");
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(t.span),
                format!("SET {lbl} TO {v} is out of bounds"),
            ));
        }
    }
}

/// Policy governing whether `INDEX`, `POINTER`, or `NULL` operands are accepted in a `SET` expression.
#[derive(Clone, Copy)]
enum SetHandleOperandPolicy {
    /// Allow `INDEX`, `POINTER`, and `NULL` at the top level of `SET <index> TO <value>`.
    AllowHandles,
    /// Require pure integer operands inside arithmetic subexpressions or `SET ... UP/DOWN BY`.
    IntegerOnly,
}

/// Returns `true` when `expr` is a valid operand for `SET <index> TO` or `UP/DOWN BY`.
///
/// # Arguments
///
/// * `expr` - Candidate right-hand [`Expr`].
/// * `handle_policy` - Whether `INDEX` / `POINTER` / `NULL` operands are permitted.
/// * `scope` - Current lexical scope.
/// * `symtab` - Symbol table.
/// * `items` - Solved [`HirDataItem`] slice.
#[must_use]
fn is_valid_set_index_operand(
    expr: &Expr,
    handle_policy: SetHandleOperandPolicy,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
) -> bool {
    let allow_handle = matches!(handle_policy, SetHandleOperandPolicy::AllowHandles);
    match expr {
        Expr::Literal { atom, .. } => match atom {
            ValueAtom::Integer(_) | ValueAtom::Figurative(FigurativeValue::Zero) => true,
            ValueAtom::Figurative(FigurativeValue::Null) => allow_handle,
            ValueAtom::Decimal { .. }
            | ValueAtom::Float(_)
            | ValueAtom::String { .. }
            | ValueAtom::Figurative(_)
            | ValueAtom::Identifier(_) => false,
        },
        Expr::Data(dref) => {
            if dref.refmod.is_some() {
                return false;
            }
            match symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers) {
                Some(ResolvedSymbol::Constant(HirConstValue::Decimal { scale, .. })) => {
                    scale.get() == 0
                }
                Some(ResolvedSymbol::Constant(HirConstValue::Figurative(HirFigurative::Zero))) => {
                    true
                }
                Some(ResolvedSymbol::Constant(_)) => false,
                Some(ResolvedSymbol::DataItem(id)) => {
                    items
                        .get(id.as_u32() as usize)
                        .is_none_or(|it| match &it.ty {
                            HirType::Index | HirType::Pointer | HirType::ProgramPointer => {
                                allow_handle
                            }
                            HirType::ZonedDecimal { scale, .. }
                            | HirType::PackedDecimal { scale, .. }
                            | HirType::BinaryInt { scale, .. } => scale.get() == 0,
                            _ => false,
                        })
                }
                _ => true,
            }
        }
        Expr::Unary { operand, .. } => is_valid_set_index_operand(
            operand,
            SetHandleOperandPolicy::IntegerOnly,
            scope,
            symtab,
            items,
        ),
        Expr::Binary { op, lhs, rhs, .. } => {
            *op != BinaryOp::Concat
                && is_valid_set_index_operand(
                    lhs,
                    SetHandleOperandPolicy::IntegerOnly,
                    scope,
                    symtab,
                    items,
                )
                && is_valid_set_index_operand(
                    rhs,
                    SetHandleOperandPolicy::IntegerOnly,
                    scope,
                    symtab,
                    items,
                )
        }
        Expr::FunctionCall { refmod, .. } => refmod.is_none(),
        Expr::InlineInvoke { .. } => true,
    }
}

/// Returns the finite upper bound `max` of the `OCCURS` table dimension indexed by `index_id`, if any.
///
/// # Arguments
///
/// * `index_id` - Candidate `INDEXED BY` [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] slice.
#[must_use]
fn indexed_by_upper_bound(index_id: DataItemId, items: &[HirDataItem]) -> Option<u32> {
    items
        .iter()
        .flat_map(|it| &it.dimensions)
        .find(|dim| dim.indexed_by.contains(&index_id) && dim.max != u32::MAX)
        .map(|dim| dim.max)
}

/// Evaluates static integer expressions on `SET <index> TO`, treating `ZERO` as `0`.
///
/// # Arguments
///
/// * `expr` - Candidate right-hand [`Expr`].
/// * `scope` - Current lexical scope.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
#[must_use]
fn extract_set_static_int(
    expr: &Expr,
    scope: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
) -> Option<i128> {
    if matches!(
        expr,
        Expr::Literal {
            atom: ValueAtom::Figurative(FigurativeValue::Zero),
            ..
        }
    ) {
        return Some(0);
    }
    extract_static_int_in_scope(
        expr,
        Some((scope, symtab)),
        interner,
        ConstantFoldingMode::Enabled,
    )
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
                coblang_syntax::ast::UnaryOp::BitNot => {
                    let low32 = u32::try_from(v & 0xFFFF_FFFF).unwrap_or(0);
                    Some(i128::from(!low32))
                }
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
                AbbrevRhs::Leaf {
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

/// Validates constant-expression, literal-size, unsigned-relation, and level-`88` capacity warnings on `cond` (`syn_misc/0002..0004`, `run_fundamental/0117`, `run_misc/0092, 0162`).
///
/// # Arguments
///
/// * `cond` - AST [`Condition`] tree.
/// * `scope` - Active lexical [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `conditions_88` - Solved [`HirCondition88`] slice.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_condition_diagnostics(
    cond: &Condition,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    conditions_88: &[HirCondition88],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    match cond {
        Condition::Relation {
            subject, op, rhs, ..
        } => {
            validate_abbrev_rhs_diagnostics(
                subject, *op, rhs, scope, symtab, items, interner, sink,
            );
        }
        Condition::SignCheck {
            subject,
            sign: SignCheckKind::Negative,
            span,
            ..
        } => {
            if is_unsigned_data_expr(subject, scope, symtab, items) {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::StrictTyping,
                    Some(*span),
                    String::from("unsigned item is never `NEGATIVE`"),
                ));
            }
        }
        Condition::ConditionRef(dref) => {
            validate_condition_88_ref_capacity(
                dref,
                scope,
                symtab,
                items,
                conditions_88,
                interner,
                sink,
            );
        }
        Condition::Not { inner, .. } => {
            validate_condition_diagnostics(
                inner,
                scope,
                symtab,
                items,
                conditions_88,
                interner,
                sink,
            );
        }
        Condition::And { lhs, rhs, .. } | Condition::Or { lhs, rhs, .. } => {
            validate_condition_diagnostics(
                lhs,
                scope,
                symtab,
                items,
                conditions_88,
                interner,
                sink,
            );
            validate_condition_diagnostics(
                rhs,
                scope,
                symtab,
                items,
                conditions_88,
                interner,
                sink,
            );
        }
        Condition::SignCheck { .. }
        | Condition::ClassCheck { .. }
        | Condition::OmittedCheck { .. }
        | Condition::BooleanConst { .. } => {}
    }
}

/// Walks an [`AbbrevRhs`] relation tree to diagnose constant relations, unsigned `< 0`, and oversized literals.
///
/// # Arguments
///
/// * `subject` - Left-hand relation subject.
/// * `inherited_op` - Inherited [`RelOp`] from enclosing relation.
/// * `rhs` - Right-hand [`AbbrevRhs`] node.
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
#[expect(
    clippy::too_many_arguments,
    reason = "Recursive helper threading relation subject and symbol tables across AbbrevRhs."
)]
fn validate_abbrev_rhs_diagnostics(
    subject: &Expr,
    inherited_op: RelOp,
    rhs: &AbbrevRhs,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    match rhs {
        AbbrevRhs::Leaf {
            negated,
            op,
            object,
            span,
        } => {
            let eff_op = op.unwrap_or(inherited_op);
            check_single_relation_leaf(
                subject, eff_op, *negated, object, *span, scope, symtab, items, interner, sink,
            );
        }
        AbbrevRhs::Binary {
            lhs, rhs: right, ..
        } => {
            validate_abbrev_rhs_diagnostics(
                subject,
                inherited_op,
                lhs,
                scope,
                symtab,
                items,
                interner,
                sink,
            );
            let next_op = rightmost_explicit_rel_op(lhs).unwrap_or(inherited_op);
            validate_abbrev_rhs_diagnostics(
                subject, next_op, right, scope, symtab, items, interner, sink,
            );
        }
    }
}

/// Extracts the last explicit [`RelOp`] in `rhs` so abbreviated `AND`/`OR` chains inherit operator changes.
///
/// # Arguments
///
/// * `rhs` - Candidate [`AbbrevRhs`] subtree.
#[must_use]
fn rightmost_explicit_rel_op(rhs: &AbbrevRhs) -> Option<RelOp> {
    match rhs {
        AbbrevRhs::Leaf { op, .. } => *op,
        AbbrevRhs::Binary {
            lhs, rhs: right, ..
        } => rightmost_explicit_rel_op(right).or_else(|| rightmost_explicit_rel_op(lhs)),
    }
}

/// Checks one `(subject, op, negated, object)` leaf for constant truth, unsigned `< 0`, and string literal overflow.
///
/// # Arguments
///
/// * `subject` - Left-hand [`Expr`].
/// * `op` - Effective [`RelOp`].
/// * `negated` - `NOT` polarity on the leaf.
/// * `object` - Right-hand [`Expr`].
/// * `span` - Leaf [`SourceSpan`].
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
#[expect(
    clippy::too_many_arguments,
    reason = "Evaluates constant numeric/string relations, unsigned bounds, and literal length checks."
)]
fn check_single_relation_leaf(
    subject: &Expr,
    op: RelOp,
    negated: NegationMode,
    object: &Expr,
    span: SourceSpan,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let const_env = Some((scope, symtab));
    if let (Some(l), Some(r)) = (
        extract_static_int_in_scope(subject, const_env, interner, ConstantFoldingMode::Enabled),
        extract_static_int_in_scope(object, const_env, interner, ConstantFoldingMode::Enabled),
    ) {
        let raw = eval_ord_rel_op(l.cmp(&r), op, negated);
        let word = if raw { "TRUE" } else { "FALSE" };
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::StrictTyping,
            Some(span),
            format!("expression is always {word}"),
        ));
        return;
    }
    if let (Some(ls), Some(rs)) = (
        extract_string_lit_bytes(subject),
        extract_string_lit_bytes(object),
    ) {
        let raw = eval_ord_rel_op(cmp_cobol_space_padded(ls, rs), op, negated);
        let word = if raw { "TRUE" } else { "FALSE" };
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::StrictTyping,
            Some(span),
            format!("expression is always {word}"),
        ));
        return;
    }
    check_unsigned_zero_relation(
        subject, op, negated, object, span, scope, symtab, items, interner, sink,
    );
    check_relation_literal_length(subject, object, span, scope, symtab, items, sink);
    check_relation_literal_length(object, subject, span, scope, symtab, items, sink);
}

/// Evaluates [`RelOp`] and [`NegationMode`] on a `core::cmp::Ordering`.
///
/// # Arguments
///
/// * `ord` - Three-way ordering between left and right operands.
/// * `op` - Relational operator.
/// * `negated` - Polarity (`Positive` vs `Negated`).
#[must_use]
const fn eval_ord_rel_op(ord: core::cmp::Ordering, op: RelOp, negated: NegationMode) -> bool {
    let raw = match op {
        RelOp::Eq => ord.is_eq(),
        RelOp::Ne => ord.is_ne(),
        RelOp::Lt => ord.is_lt(),
        RelOp::Le => ord.is_le(),
        RelOp::Gt => ord.is_gt(),
        RelOp::Ge => ord.is_ge(),
    };
    match negated {
        NegationMode::Positive => raw,
        NegationMode::Negated => !raw,
    }
}

/// Compares two ASCII byte slices using COBOL right-space padding rules.
///
/// # Arguments
///
/// * `lhs` - Left literal bytes.
/// * `rhs` - Right literal bytes.
#[must_use]
fn cmp_cobol_space_padded(lhs: &[u8], rhs: &[u8]) -> core::cmp::Ordering {
    let len = lhs.len().max(rhs.len());
    for i in 0..len {
        let lb = lhs.get(i).copied().unwrap_or(b' ');
        let rb = rhs.get(i).copied().unwrap_or(b' ');
        let ord = lb.cmp(&rb);
        if ord.is_ne() {
            return ord;
        }
    }
    core::cmp::Ordering::Equal
}

/// Extracts raw alphanumeric literal bytes from `expr` when `expr` is `Expr::Literal { ValueAtom::String }`.
///
/// # Arguments
///
/// * `expr` - Candidate [`Expr`].
#[must_use]
const fn extract_string_lit_bytes(expr: &Expr) -> Option<&[u8]> {
    match expr {
        Expr::Literal {
            atom: ValueAtom::String { bytes, .. },
            ..
        } => Some(bytes.as_slice()),
        _ => None,
    }
}

/// Returns `true` when `expr` is a literal `ZERO` or static integer `0`.
///
/// # Arguments
///
/// * `expr` - Candidate [`Expr`].
/// * `const_env` - Optional `(scope, symtab)` pair.
/// * `interner` - Symbol interner.
#[must_use]
fn is_zero_constant_expr(
    expr: &Expr,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
) -> bool {
    if matches!(
        expr,
        Expr::Literal {
            atom: ValueAtom::Figurative(FigurativeValue::Zero),
            ..
        }
    ) {
        return true;
    }
    extract_static_int_in_scope(expr, const_env, interner, ConstantFoldingMode::Enabled) == Some(0)
}

/// Returns `true` when `expr` resolves to an unsubscripted/elementary unsigned numeric [`HirDataItem`].
///
/// # Arguments
///
/// * `expr` - Candidate [`Expr`].
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
#[must_use]
fn is_unsigned_data_expr(
    expr: &Expr,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
) -> bool {
    let Expr::Data(dref) = expr else {
        return false;
    };
    if dref.refmod.is_some() {
        return false;
    }
    let Some(ResolvedSymbol::DataItem(id)) =
        symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)
    else {
        return false;
    };
    items
        .get(id.as_u32() as usize)
        .is_some_and(|it| match &it.ty {
            HirType::ZonedDecimal { sign, .. } => *sign == NumericSignSpec::Unsigned,
            HirType::PackedDecimal { sign, .. } | HirType::BinaryInt { sign, .. } => {
                *sign == Signedness::Unsigned
            }
            _ => false,
        })
}

/// Diagnoses `unsigned < ZERO` / `unsigned >= ZERO` tautologies (`run_fundamental/0117`).
///
/// # Arguments
///
/// * `subject` - Left-hand [`Expr`].
/// * `op` - Effective [`RelOp`].
/// * `negated` - Leaf polarity.
/// * `object` - Right-hand [`Expr`].
/// * `span` - Leaf span.
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
#[expect(
    clippy::too_many_arguments,
    reason = "Checks both `unsigned < 0` and `0 > unsigned` tautological sign relations."
)]
fn check_unsigned_zero_relation(
    subject: &Expr,
    op: RelOp,
    negated: NegationMode,
    object: &Expr,
    span: SourceSpan,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let const_env = Some((scope, symtab));
    let lhs_uns_rhs_zero = is_unsigned_data_expr(subject, scope, symtab, items)
        && is_zero_constant_expr(object, const_env, interner);
    let lhs_zero_rhs_uns = is_zero_constant_expr(subject, const_env, interner)
        && is_unsigned_data_expr(object, scope, symtab, items);
    let impossible_or_taut = if lhs_uns_rhs_zero {
        matches!(
            (op, negated),
            (
                RelOp::Lt | RelOp::Ge,
                NegationMode::Positive | NegationMode::Negated
            )
        )
    } else if lhs_zero_rhs_uns {
        matches!(
            (op, negated),
            (
                RelOp::Gt | RelOp::Le,
                NegationMode::Positive | NegationMode::Negated
            )
        )
    } else {
        false
    };
    if impossible_or_taut {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::StrictTyping,
            Some(span),
            String::from("unsigned item relation against `ZERO` has constant outcome"),
        ));
    }
}

/// Diagnoses string literals longer than the compared character/group data item (`syn_misc/0003`).
///
/// # Arguments
///
/// * `data_side` - Candidate data-reference [`Expr`].
/// * `lit_side` - Candidate string-literal [`Expr`].
/// * `span` - Relation span.
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `sink` - Diagnostic sink.
fn check_relation_literal_length(
    data_side: &Expr,
    lit_side: &Expr,
    span: SourceSpan,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    sink: &mut DiagnosticSink,
) {
    let (Expr::Data(dref), Some(lit_bytes)) = (data_side, extract_string_lit_bytes(lit_side))
    else {
        return;
    };
    if dref.refmod.is_some() {
        return;
    }
    let Some(ResolvedSymbol::DataItem(id)) =
        symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)
    else {
        return;
    };
    if let Some(it) = items.get(id.as_u32() as usize)
        && matches!(
            it.ty.category(),
            DataCategory::Group
                | DataCategory::Alphanumeric
                | DataCategory::Alphabetic
                | DataCategory::AlphanumericEdited
        )
        && lit_bytes.len() > it.ty.static_byte_size() as usize
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::StrictTyping,
            Some(span),
            String::from("alphanumeric literal is longer than compared data item"),
        ));
    }
}

/// Diagnoses level-`88` condition-name values that exceed their conditional variable's capacity (`syn_misc/0004`).
///
/// # Arguments
///
/// * `dref` - Referenced condition-name [`DataRef`].
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `conditions_88` - Solved [`HirCondition88`] slice.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_condition_88_ref_capacity(
    dref: &DataRef,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    conditions_88: &[HirCondition88],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let Some(ResolvedSymbol::Condition88(cidx)) =
        symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)
    else {
        return;
    };
    let Some(cond_88) = conditions_88.get(cidx) else {
        return;
    };
    let Some(parent) = items.get(cond_88.parent_item.as_u32() as usize) else {
        return;
    };
    let mut all_impossible = !cond_88.ranges.is_empty();
    for (low, opt_high) in &cond_88.ranges {
        let low_bad = opt_high.is_none() && const_value_exceeds_item(low, &parent.ty, interner);
        if low_bad {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0004Truncate,
                WarningGroup::StrictTyping,
                Some(cond_88.span),
                String::from("level-`88` literal exceeds conditional variable size"),
            ));
        } else {
            all_impossible = false;
        }
    }
    if all_impossible {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::StrictTyping,
            Some(cond_88.span),
            String::from("expression is always FALSE"),
        ));
    }
}

/// Returns `true` when `val` cannot match any value stored in `ty` due to byte-length or digit-count overflow.
///
/// # Arguments
///
/// * `val` - Candidate [`HirConstValue`].
/// * `ty` - Parent conditional variable [`HirType`].
/// * `interner` - Symbol interner.
#[must_use]
fn const_value_exceeds_item(val: &HirConstValue, ty: &HirType, interner: &SymbolInterner) -> bool {
    match val {
        HirConstValue::Bytes(bytes) => bytes.len() > ty.static_byte_size() as usize,
        HirConstValue::Decimal { text, scale, .. } => {
            let raw = interner
                .resolve_original(*text)
                .unwrap_or("")
                .trim_start_matches(['+', '-', '0']);
            let sig_digits = raw.len();
            let item_digits = match ty {
                HirType::ZonedDecimal { digits, .. }
                | HirType::PackedDecimal { digits, .. }
                | HirType::BinaryInt { digits, .. } => usize::from(digits.get()),
                _ => return false,
            };
            scale.get() == 0 && sig_digits > item_digits
        }
        _ => false,
    }
}

/// Validates a `CALL ... BY VALUE` argument's [`HirType`] (`syn_definition/0039..0040`).
///
/// # Arguments
///
/// * `arg_ty` - Argument [`HirType`].
/// * `span` - Argument [`SourceSpan`].
/// * `sink` - Diagnostic sink.
pub fn validate_call_by_value_alphanumeric(
    arg_ty: &HirType,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    match arg_ty {
        HirType::Group { .. } => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("group item cannot be passed `BY VALUE`"),
            ));
        }
        HirType::Alphanumeric { byte_len, .. } if *byte_len > 8 => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("alphanumeric `BY VALUE` item exceeds 8 bytes"),
            ));
        }
        HirType::Alphanumeric { .. } => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::CallParams,
                Some(span),
                String::from("passing alphanumeric item `BY VALUE`"),
            ));
        }
        HirType::National { .. } | HirType::NationalEdited { .. } => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::CallParams,
                Some(span),
                String::from("`BY CONTENT` assumed for national item"),
            ));
        }
        _ => {}
    }
}

/// Emits `-Wlinkage` (`WarningGroup::ImplicitDefine`) warnings for root `LINKAGE` items not bound by `USING`, `RETURNING`, or `BASED` (`syn_misc/0087`).
///
/// # Arguments
///
/// * `items` - Unit [`HirDataItem`] arena.
/// * `bound_roots` - Root symbols bound via `PROCEDURE DIVISION USING`/`RETURNING`, `ENTRY USING`, or `SET ADDRESS OF`.
/// * `based_items` - Items declared with `BASED`.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_dangling_linkage_items(
    items: &[HirDataItem],
    bound_roots: &BTreeSet<SymbolId>,
    based_items: &BTreeSet<DataItemId>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for item in items {
        if item.section == HirStorageSection::Linkage
            && item.parent.is_none()
            && item.redefines.is_none()
            && matches!(
                item.level,
                LevelNumber::Hierarchy(1) | LevelNumber::Independent77
            )
            && !based_items.contains(&item.id)
            && let Some(sym) = item.name
            && !bound_roots.contains(&sym)
        {
            let lbl = interner.resolve_original(sym).unwrap_or("LINKAGE");
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ImplicitDefine,
                Some(item.span),
                format!("LINKAGE item '{lbl}' is not used in `USING` or `RETURNING`"),
            ));
        }
    }
}

/// Emits a warning when a `DIVIDE` divisor or `/` right-hand operand is constant `ZERO` (`run_fundamental/0071`).
///
/// # Arguments
///
/// * `divisor` - Divisor [`Expr`].
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `span` - Statement or operator span.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_divide_by_zero_constant(
    divisor: &Expr,
    scope: ScopeId,
    symtab: &SymbolTable,
    span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if is_zero_constant_expr(divisor, Some((scope, symtab)), interner) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(span),
            String::from("divide by constant ZERO"),
        ));
    }
}

/// Emits a warning when `MOVE` / `ADD` / `SUBTRACT CORRESPONDING` finds zero matching elementary pairs (`run_fundamental/0073`).
///
/// # Arguments
///
/// * `matched_pairs` - Count of matched subordinate items.
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub fn validate_corresponding_match_count(
    matched_pairs: usize,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if matched_pairs == 0 {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(span),
            String::from("no CORRESPONDING items found"),
        ));
    }
}

/// Validates `INSPECT ... CONVERTING from TO to` operand categories and equal static byte lengths (`syn_misc/0081`).
///
/// # Arguments
///
/// * `from_ty` - Source alphabet [`HirType`].
/// * `to_ty` - Replacement alphabet [`HirType`].
/// * `span` - Clause span.
/// * `sink` - Diagnostic sink.
pub fn validate_inspect_converting_operands(
    from_ty: &HirType,
    to_ty: &HirType,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let bad_cat = |cat: DataCategory| {
        matches!(
            cat,
            DataCategory::Pointer
                | DataCategory::Index
                | DataCategory::ObjectReference
                | DataCategory::BooleanBit
        )
    };
    if bad_cat(from_ty.category()) || bad_cat(to_ty.category()) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("invalid `INSPECT CONVERTING` operand category"),
        ));
        return;
    }
    if from_ty.static_byte_size() != to_ty.static_byte_size() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("`CONVERTING` operands must have equal length"),
        ));
    }
}

/// Extracts `(text, scale, is_negative)` from a decimal literal [`HirExpr`] (including `HirExpr::Neg`).
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `interner` - Symbol interner.
#[must_use]
fn extract_decimal_literal_parts(
    expr: &HirExpr,
    interner: &SymbolInterner,
) -> Option<(SymbolId, coblang_common::ScaleFactor, bool)> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, sign },
            ..
        } => {
            let neg = *sign == HirDecimalSign::Negative
                || interner
                    .resolve_original(*text)
                    .is_ok_and(|s| s.trim_start().starts_with('-'));
            Some((*text, *scale, neg))
        }
        HirExpr::Neg(inner) => {
            let (text, scale, neg) = extract_decimal_literal_parts(inner, interner)?;
            Some((text, scale, !neg))
        }
        _ => None,
    }
}

/// Emits `ignoring sign` (`-Wtruncate`) when a non-zero negative numeric literal moves to an unsigned numeric item.
///
/// # Arguments
///
/// * `src_hir` - Lowered source [`HirExpr`].
/// * `dst_ty` - Destination [`HirType`].
/// * `interner` - Symbol interner.
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
fn check_negative_literal_to_unsigned(
    src_hir: &HirExpr,
    dst_ty: &HirType,
    interner: &SymbolInterner,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let Some((text, _, true)) = extract_decimal_literal_parts(src_hir, interner) else {
        return;
    };
    let is_unsigned = matches!(
        dst_ty,
        HirType::ZonedDecimal {
            sign: NumericSignSpec::Unsigned,
            ..
        } | HirType::PackedDecimal {
            sign: Signedness::Unsigned,
            ..
        } | HirType::BinaryInt {
            sign: Signedness::Unsigned,
            ..
        }
    );
    if is_unsigned
        && interner
            .resolve_original(text)
            .is_ok_and(|raw| raw.bytes().any(|b| b.is_ascii_digit() && b != b'0'))
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::Others,
            Some(span),
            String::from("ignoring sign"),
        ));
    }
}

/// Validates numeric literal `MOVE` sign loss and integer capacity overflow under `TruncationPolicy`.
///
/// # Arguments
///
/// * `src_hir` - Lowered source [`HirExpr`].
/// * `dst_ty` - Destination [`HirType`].
/// * `interner` - Symbol interner.
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub fn validate_move_numeric_size_and_sign(
    src_hir: &HirExpr,
    dst_ty: &HirType,
    interner: &SymbolInterner,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    check_negative_literal_to_unsigned(src_hir, dst_ty, interner, span, sink);
    let Some((text, scale, _)) = extract_decimal_literal_parts(src_hir, interner) else {
        return;
    };
    let Ok(raw) = interner.resolve_original(text) else {
        return;
    };
    let digits_only: String = raw.chars().filter(char::is_ascii_digit).collect();
    let sc_val = scale.get();
    let (int_part, pad_zeros) = if sc_val >= 0 {
        let frac = usize::try_from(sc_val).unwrap_or(0);
        let head = if digits_only.len() > frac {
            digits_only.get(..digits_only.len() - frac).unwrap_or("")
        } else {
            ""
        };
        (head, 0_usize)
    } else {
        (
            digits_only.as_str(),
            usize::try_from(-i32::from(sc_val)).unwrap_or(0),
        )
    };
    let sig_head = int_part.trim_start_matches('0');
    let sig_len = if sig_head.is_empty() {
        0
    } else {
        sig_head.len().saturating_add(pad_zeros)
    };
    let exceeds = match dst_ty {
        HirType::ZonedDecimal {
            digits,
            scale: dscale,
            ..
        }
        | HirType::PackedDecimal {
            digits,
            scale: dscale,
            ..
        } => {
            let cap = usize::try_from((i16::from(digits.get()) - dscale.get()).max(0)).unwrap_or(0);
            sig_len > cap
        }
        HirType::BinaryInt {
            byte_width,
            digits,
            scale: dscale,
            sign,
            trunc,
            ..
        } => {
            if *trunc == TruncationPolicy::TruncateToPic {
                let cap =
                    usize::try_from((i16::from(digits.get()) - dscale.get()).max(0)).unwrap_or(0);
                sig_len > cap
            } else {
                let mut full_int = String::with_capacity(sig_len);
                if !sig_head.is_empty() {
                    full_int.push_str(sig_head);
                    full_int.extend(core::iter::repeat_n('0', pad_zeros));
                }
                let bits = u32::from(*byte_width).saturating_mul(8);
                let max_val = match (*sign, bits) {
                    (Signedness::Unsigned, 0..=127) => (1_u128 << bits) - 1,
                    (Signedness::Unsigned, _) => u128::MAX,
                    (Signedness::Signed, 1..=128) => (1_u128 << (bits - 1)) - 1,
                    (Signedness::Signed, _) => 0,
                };
                full_int
                    .parse::<u128>()
                    .map_or(!full_int.is_empty(), |v| v > max_val)
            }
        }
        _ => false,
    };
    if exceeds {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::Others,
            Some(span),
            String::from("value size exceeds data size"),
        ));
    }
}

/// Unit tests for dialect `MOVE` checks, static condition diagnostics, and `CALL`/`LINKAGE`/`CONVERTING` validators.
#[cfg(test)]
mod tests {
    use std::path::Path;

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
        let _ = pol.apply_cli_flag("-Wall");
        let _ = pol.apply_cli_flag("-Wdialect");
        let _ = pol.apply_cli_flag("-Wstrict-typing");
        let _ = pol.apply_cli_flag("-Wcall-params");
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
            initial_value: None,
            span: sp(),
        }
    }

    /// Exercises `validate_dialect_move_semantics` across figurative, fractional, and `INDEX`/`POINTER` moves.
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
        let grp =
            preprocess_source_file("tc.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
                .ok()
                .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
                .unwrap_or(coblang_syntax::ast::CompilationGroup {
                    units: Vec::new(),
                    turn_directives: Vec::new(),
                    dpc_in_data_directives: Vec::new(),
                    span: sp(),
                });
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
            let _ = extract_static_int_in_scope(
                &Expr::Data(d),
                env,
                &interner,
                ConstantFoldingMode::Enabled,
            );
        }
        let _ = extract_static_int_in_scope(
            &Expr::Data(mk_dref_full(c_neg, Vec::new(), Vec::new(), None)),
            None,
            &interner,
            ConstantFoldingMode::Enabled,
        );
    }

    /// Exercises `extract_static_int_in_scope` on positive constants and unresolved symbol IDs.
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
        let _ = extract_static_int_in_scope(
            &Expr::Data(mk_dref_full(c_unres, Vec::new(), Vec::new(), None)),
            env,
            &interner,
            ConstantFoldingMode::Enabled,
        );
        let _ = extract_static_int_in_scope(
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
            let _ = extract_static_int_in_scope(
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
        let _ = extract_static_int_in_scope(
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
            let _ = extract_static_int_in_scope(&b, None, &interner, ConstantFoldingMode::Enabled);
            let _ = extract_static_int_in_scope(&b, None, &interner, ConstantFoldingMode::Disabled);
        }
        for (l, r) in [(&lit2, &lit0), (&lit_bad, &lit2), (&lit2, &lit_bad)] {
            let _ = extract_static_int_in_scope(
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
                let _ = eval_static_condition(&rel, env, &interner, ConstantFoldingMode::Enabled);
                let _ = eval_static_condition(&rel, env, &interner, ConstantFoldingMode::Disabled);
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
        let _ = eval_static_condition(&rel_dyn_rhs, env, &interner, ConstantFoldingMode::Enabled);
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
        let _ = pol.apply_cli_flag("-Wextra");
        let mut sink = DiagnosticSink::new(pol, 32);
        check_single_relation_leaf(
            &str_a,
            RelOp::Eq,
            NegationMode::Negated,
            &str_b,
            sp(),
            ScopeId::new(0),
            &symtab,
            &[],
            &interner,
            &mut sink,
        );
        assert_eq!(sink.diagnostics().len(), 1);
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
            let _ = eval_static_condition(
                &Condition::And {
                    lhs: Box::new(l.clone()),
                    rhs: Box::new(r.clone()),
                    span: sp(),
                },
                env,
                &interner,
                ConstantFoldingMode::Enabled,
            );
            let _ = eval_static_condition(
                &Condition::Or {
                    lhs: Box::new(l.clone()),
                    rhs: Box::new(r.clone()),
                    span: sp(),
                },
                env,
                &interner,
                ConstantFoldingMode::Enabled,
            );
        }
        let _ = eval_static_condition(
            &Condition::Not {
                inner: Box::new(cd),
                span: sp(),
            },
            env,
            &interner,
            ConstantFoldingMode::Enabled,
        );
        let _ = eval_static_condition(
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
            let _ = is_unsigned_data_expr(&de, scope, &symtab, &items);
            check_relation_literal_length(&de, &str_e, sp(), scope, &symtab, &items, &mut sink);
        }
        let _ = is_unsigned_data_expr(&e1, scope, &symtab, &items);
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
        let _ = const_value_exceeds_item(&dec1, &pk_ty, &interner);
        let _ = const_value_exceeds_item(
            &HirConstValue::Figurative(HirFigurative::Zero),
            &pk_ty,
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
        let _ = bound.insert(s_used);
        let mut based = BTreeSet::new();
        let _ = based.insert(DataItemId::new(5));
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
            validate_move_numeric_size_and_sign(
                &expr,
                &HirType::Pointer,
                &interner,
                sp(),
                &mut sink,
            );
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
                            let _ = validate_place_subscripts_and_refmod(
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

    /// Exercises subscript bounds checking across bounded and unbounded `OCCURS` items.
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
                let _ = validate_subscripts_and_refmod_with_policy(
                    &d,
                    &tbl,
                    SubscriptArityPolicy::RequireAllSubscripts,
                    relax,
                    &interner,
                    &mut sink,
                );
                let _ = validate_subscripts_and_refmod(&d, &unb, &interner, &mut sink);
            }
        }
        assert!(sink.has_errors());
    }

    /// Exercises `validate_refmod_slice` and `make_slice_type` across static and dynamic items.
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
                    let _ = validate_place_subscripts_and_refmod(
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
        check_move_storage_overlap(
            &lit(s1),
            &HirExpr::Const {
                value: HirConstValue::Bytes(vec![b'1']),
                span: sp(),
            },
            &mk_dref_full(s_a, Vec::new(), Vec::new(), None),
            &mk_pl(0),
            &layout,
            None,
            &interner,
            ConstantFoldingMode::Enabled,
            sp(),
            &mut sink,
        );
        for (src_id, dst_id) in [(99_u32, 0_u32), (0, 1), (0, 2), (0, 3)] {
            check_move_storage_overlap(
                &dyn_a,
                &HirExpr::Place(mk_pl(src_id)),
                &mk_dref_full(s_b, Vec::new(), Vec::new(), None),
                &mk_pl(dst_id),
                &layout,
                None,
                &interner,
                ConstantFoldingMode::Enabled,
                sp(),
                &mut sink,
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
            check_move_storage_overlap(
                &Expr::Data(mk_dref_full(s_a, Vec::new(), Vec::new(), Some(s_rm))),
                &HirExpr::Place(mk_pl(0)),
                &mk_dref_full(s_a, Vec::new(), Vec::new(), Some(d_rm)),
                &mk_pl(0),
                &layout,
                None,
                &interner,
                ConstantFoldingMode::Enabled,
                sp(),
                &mut sink,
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
                &Expr::Data(mk_dref_full(
                    s_a,
                    Vec::new(),
                    ss,
                    Some(mk_rm(lit(s1), Some(lit(s1)))),
                )),
                &HirExpr::Place(mk_pl(0)),
                &mk_dref_full(s_a, Vec::new(), ds, Some(mk_rm(lit(s3), Some(lit(s1))))),
                &mk_pl(sp_id),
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
                &Expr::Data(mk_dref_full(
                    s_a,
                    Vec::new(),
                    vec![SubscriptItem::Expr(se)],
                    Some(mk_rm(lit(s1), Some(lit(s1)))),
                )),
                &HirExpr::Place(pl0.clone()),
                &mk_dref_full(
                    s_a,
                    Vec::new(),
                    vec![SubscriptItem::Expr(de)],
                    Some(mk_rm(lit(s3), Some(lit(s1)))),
                ),
                &pl0,
                &layout,
                None,
                &interner,
                ConstantFoldingMode::Enabled,
                sp(),
                &mut sink,
            );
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

    /// Exercises `validate_set_action` across literal, refmod, and condition-state operands.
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
    #[test]
    fn move_compat_and_arith_category_matrix() {
        let mut interner = SymbolInterner::new();
        let symtab = SymbolTable::default();
        let layout = SolvedDataLayout::default();
        let mut sink = all_warn_sink();
        let _ = check_and_resolve_files(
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
}
