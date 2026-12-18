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

/// Policy governing whether a table item (`OCCURS`) may be referenced with zero or partial subscripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptArityPolicy {
    /// Require all `OCCURS` dimensions to be subscripted.
    RequireAllSubscripts,
    /// Allow zero subscripts when referencing the whole table item (e.g. `LENGTH`, `BYTE-LENGTH`, `XML/JSON`).
    AllowUnsubscriptedTable,
    /// Allow zero or partial subscripts on `ADD TABLE` / `SUBTRACT TABLE` slice operands.
    AllowPartialTableSlice,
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
    /// Group-remaining byte bound (`1..=group_rem_bytes`) enabled by `-fref-mod-group-bounds` (`run_refmod/0012`).
    StaticGroupRemaining(u32),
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
    let allow_zero = (arity_policy == SubscriptArityPolicy::AllowPartialTableSlice
        && given_dims <= expected_dims)
        || (arity_policy == SubscriptArityPolicy::AllowUnsubscriptedTable
            && given_dims <= expected_dims
            && !(dref.modifier == DataRefModifier::Plain
                && given_dims < expected_dims
                && is_inherited_only_element));

    if expected_dims == 0 && given_dims > 0 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            String::from("cannot subscript a non-table data item"),
        ));
    } else if expected_dims > 0 && !allow_zero && given_dims != expected_dims {
        let lbl = interner.resolve_original(dref.name.base).unwrap_or("item");
        if relaxed_syntax == RelaxedSyntaxMode::Relaxed && given_dims < expected_dims {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(dref.span),
                format!("subscript missing for '{lbl}' - defaulting to 1"),
            ));
        } else {
            let msg = if expected_dims == 1 && given_dims == 0 {
                format!("'{lbl}' requires one subscript")
            } else {
                format!("table item requires {expected_dims} subscript(s), found {given_dims}")
            };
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
fn compute_static_refmod_max_units(item: &HirDataItem, opts: &RefModCheckOptions<'_>) -> i128 {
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

/// Source/destination expression and category metadata for [`validate_dialect_move_semantics_with_dst`].
pub(crate) struct DialectMoveCheckReq<'a> {
    /// AST source expression.
    pub(crate) src_expr: &'a Expr,
    /// Lowered [`HirExpr`] source.
    pub(crate) src_hir: &'a HirExpr,
    /// `(src_cat, dst_cat)` [`DataCategory`] pair.
    pub(crate) cats: (DataCategory, DataCategory),
    /// Optional `(def_span, dst_name, byte_size)` for `-Wtyping` definition notes.
    pub(crate) dst_def: Option<(SourceSpan, &'a str, u32)>,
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
#[cfg(test)]
pub(crate) fn validate_dialect_move_semantics(
    src_expr: &Expr,
    src_hir: &HirExpr,
    src_cat: DataCategory,
    dst_cat: DataCategory,
    dialect: &DialectConfig,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    validate_dialect_move_semantics_with_dst(
        &DialectMoveCheckReq {
            src_expr,
            src_hir,
            cats: (src_cat, dst_cat),
            dst_def: None,
        },
        None,
        dialect,
        span,
        sink,
    );
}

/// Validates dialect-aware `MOVE` legality with optional destination definition note and interner (`run_fundamental/0015`).
///
/// # Arguments
///
/// * `req` - [`DialectMoveCheckReq`] containing source expression/HIR, source/destination categories, and optional destination note metadata.
/// * `interner` - Optional [`SymbolInterner`] for classifying `0` vs non-zero integer literals.
/// * `dialect` - Active [`DialectConfig`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(crate) fn validate_dialect_move_semantics_with_dst(
    req: &DialectMoveCheckReq<'_>,
    interner: Option<&SymbolInterner>,
    dialect: &DialectConfig,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let &DialectMoveCheckReq {
        src_expr,
        src_hir,
        cats: (src_cat, dst_cat),
        dst_def,
    } = req;
    if matches!(
        src_expr,
        Expr::Literal {
            atom: ValueAtom::String {
                prefix: coblang_syntax::StringPrefix::HpOctal,
                ..
            },
            ..
        }
    ) {
        return;
    }
    if let Expr::Literal {
        atom: ValueAtom::Integer(sym),
        ..
    } = src_expr
    {
        emit_integer_to_alpha_move_warning(*sym, dst_cat, dst_def, interner, span, sink);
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
            validate_figurative_move(fig, src_hir, dst_cat, dialect, span, sink);
        }
        return;
    }
    if try_diagnose_fractional_to_alpha_move(src_hir, (src_cat, dst_cat), dialect, span, sink) {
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
    if src_cat == DataCategory::NumericEdited
        && dst_cat == DataCategory::Numeric
        && dialect.is_strict_standard_cobol()
        && !dialect.is_cobc_flavor()
        && dialect.explicit_relax_syntax
            != coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        && dialect.base_dialect.is_pre_cobol85()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!(
                "numeric-edited to numeric de-editing MOVE does not conform to {}",
                dialect.base_dialect.display_label()
            ),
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
fn emit_integer_to_alpha_move_warning(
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
fn try_diagnose_fractional_to_alpha_move(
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
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
fn validate_figurative_move(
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
fn emit_archaic_or_obsolete_fig_to_numeric(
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
const fn has_fractional_or_float_source(src_hir: &HirExpr) -> bool {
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

/// Paired AST and HIR source/destination operands for [`check_move_storage_overlap`].
pub(crate) struct MoveOverlapOperands<'a> {
    /// AST source expression.
    pub(crate) src_expr: &'a Expr,
    /// Lowered [`HirExpr`] source.
    pub(crate) src_hir: &'a HirExpr,
    /// AST destination [`DataRef`].
    pub(crate) dst_ref: &'a DataRef,
    /// Lowered destination [`HirPlace`].
    pub(crate) dst_place: &'a HirPlace,
}

/// Checks a standard `MOVE` source/destination pair for definite (`-Woverlap`) or possible (`-Wpossible-overlap`) storage overlap.
///
/// # Arguments
///
/// * `operands` - [`MoveOverlapOperands`] pairing AST and HIR source/destination operands.
/// * `layout` - Solved Data Division layout.
/// * `const_env` - Optional `(scope, symtab)` pair for resolving level-`78` constants.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
/// * `span` - Statement span.
/// * `sink` - Diagnostic sink.
pub(crate) fn check_move_storage_overlap(
    operands: &MoveOverlapOperands<'_>,
    layout: &SolvedDataLayout,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let &MoveOverlapOperands {
        src_expr,
        src_hir,
        dst_ref,
        dst_place,
    } = operands;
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
        let _ignored = symtab.resolve_symbol(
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
        let _ignored = symtab.resolve_symbol(
            scope,
            t.name.base,
            &t.name.qualifiers,
            t.span,
            interner,
            sink,
        );
    }
    if let Expr::Data(vref) = rhs
        && !(vref.modifier == DataRefModifier::AddressOf
            && vref.subscripts.is_empty()
            && vref.refmod.is_none()
            && matches!(
                interner.resolve_canonical(vref.name.base),
                Ok("FH--FCD" | "FH--KEYDEF")
            ))
    {
        let _ignored = symtab.resolve_symbol(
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
        "FIND-STRING" => Some((2, 6)),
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

/// Resolves an unsubscripted, non-refmod [`DataRef`] to a scale-`0` integer level-`78` constant and its source text.
///
/// # Arguments
///
/// * `dref` - Candidate constant [`DataRef`].
/// * `const_env` - Optional `(scope, symtab)` pair.
/// * `interner` - Symbol interner.
#[must_use]
fn resolve_const_decimal_int<'a>(
    dref: &DataRef,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &'a SymbolInterner,
) -> Option<(i128, &'a str)> {
    let (scope, symtab) = const_env?;
    let ResolvedSymbol::Constant(HirConstValue::Decimal { text, scale, sign }) =
        symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)?
    else {
        return None;
    };
    if scale.get() != 0 {
        return None;
    }
    let raw = interner.resolve_original(text).ok()?;
    let mag = raw.trim_start_matches(['+', '-']).parse::<i128>().ok()?;
    let val = if sign == HirDecimalSign::Negative {
        -mag
    } else {
        mag
    };
    Some((val, raw))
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
            resolve_const_decimal_int(dref, const_env, interner).map(|(v, _)| v)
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
        Condition::Xor { lhs, rhs, .. } => Some(
            eval_static_condition(lhs, const_env, interner, folding)?
                != eval_static_condition(rhs, const_env, interner, folding)?,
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
    validate_condition_diagnostics_with_folding(
        cond,
        (scope, symtab),
        items,
        conditions_88,
        ConstantFoldingMode::Enabled,
        interner,
        sink,
    );
}

/// Validates constant-expression, literal-size, unsigned-relation, and level-`88` capacity warnings under `folding`.
///
/// # Arguments
///
/// * `cond` - AST [`Condition`] tree.
/// * `scope_env` - Active `(scope, symtab)` pair.
/// * `items` - Solved [`HirDataItem`] arena.
/// * `conditions_88` - Solved [`HirCondition88`] slice.
/// * `folding` - Active [`ConstantFoldingMode`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_condition_diagnostics_with_folding(
    cond: &Condition,
    scope_env: (ScopeId, &SymbolTable),
    items: &[HirDataItem],
    conditions_88: &[HirCondition88],
    folding: ConstantFoldingMode,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (scope, symtab) = scope_env;
    match cond {
        Condition::Relation {
            subject,
            op,
            rhs,
            span,
        } => {
            validate_abbrev_rhs_diagnostics(
                subject,
                *op,
                rhs,
                *span,
                RelationDiagEnv {
                    scope,
                    symtab,
                    folding,
                    items,
                    interner,
                },
                sink,
            );
        }
        Condition::SignCheck {
            subject,
            sign: SignCheckKind::Negative,
            span,
            ..
        } => {
            if let Expr::Data(dref) = subject
                && is_unsigned_data_expr(subject, scope, symtab, items)
            {
                let lbl = interner.resolve_original(dref.name.base).unwrap_or("item");
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(*span),
                    format!("unsigned '{lbl}' may not be LESS THAN ZERO"),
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
            validate_condition_diagnostics_with_folding(
                inner,
                scope_env,
                items,
                conditions_88,
                folding,
                interner,
                sink,
            );
        }
        Condition::And { lhs, rhs, .. }
        | Condition::Xor { lhs, rhs, .. }
        | Condition::Or { lhs, rhs, .. } => {
            validate_condition_diagnostics_with_folding(
                lhs,
                scope_env,
                items,
                conditions_88,
                folding,
                interner,
                sink,
            );
            validate_condition_diagnostics_with_folding(
                rhs,
                scope_env,
                items,
                conditions_88,
                folding,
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

/// Shared scope, symbol-table, layout, constant-folding, and interner context for relation diagnostics.
#[derive(Clone, Copy)]
struct RelationDiagEnv<'a> {
    /// Active unit lexical [`ScopeId`].
    scope: ScopeId,
    /// Populated [`SymbolTable`].
    symtab: &'a SymbolTable,
    /// Active [`ConstantFoldingMode`].
    folding: ConstantFoldingMode,
    /// Solved [`HirDataItem`] arena.
    items: &'a [HirDataItem],
    /// Shared [`SymbolInterner`].
    interner: &'a SymbolInterner,
}

/// Walks an [`AbbrevRhs`] relation tree to diagnose constant relations, unsigned `< 0`, and oversized literals.
///
/// # Arguments
///
/// * `subject` - Left-hand relation subject.
/// * `inherited_op` - Inherited [`RelOp`] from enclosing relation.
/// * `rhs` - Right-hand [`AbbrevRhs`] node.
/// * `rel_span` - Enclosing [`Condition::Relation`] span (including trailing lookahead token).
/// * `env` - Shared [`RelationDiagEnv`] holding scope, symbol table, folding mode, layout items, and interner.
/// * `sink` - Diagnostic sink.
fn validate_abbrev_rhs_diagnostics(
    subject: &Expr,
    inherited_op: RelOp,
    rhs: &AbbrevRhs,
    rel_span: SourceSpan,
    env: RelationDiagEnv<'_>,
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
            let diag_span = if matches!(object, Expr::Binary { .. })
                && rel_span.file_id == span.file_id
                && rel_span.end_saturating().as_u32() > object.span().end_saturating().as_u32()
            {
                SourceSpan::new(
                    rel_span.file_id,
                    coblang_common::ByteOffset::new(
                        rel_span.end_saturating().as_u32().saturating_sub(1),
                    ),
                    coblang_common::ByteLength::new(1),
                    rel_span.expansion_id,
                )
            } else {
                *span
            };
            check_single_relation_leaf(subject, eff_op, *negated, object, diag_span, env, sink);
        }
        AbbrevRhs::Binary {
            lhs, rhs: right, ..
        } => {
            validate_abbrev_rhs_diagnostics(subject, inherited_op, lhs, rel_span, env, sink);
            let next_op = rightmost_explicit_rel_op(lhs).unwrap_or(inherited_op);
            validate_abbrev_rhs_diagnostics(subject, next_op, right, rel_span, env, sink);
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

/// Evaluates compile-time integer expressions including static `FUNCTION LENGTH(x)` / `BYTE-LENGTH(x)` (`run_misc/0162`).
///
/// # Arguments
///
/// * `expr` - Candidate AST [`Expr`].
/// * `scope_env` - Active `(scope, symtab)` pair.
/// * `items` - Solved [`HirDataItem`] arena.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
#[must_use]
fn extract_static_int_with_items(
    expr: &Expr,
    scope_env: (ScopeId, &SymbolTable),
    items: &[HirDataItem],
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
) -> Option<(i128, String)> {
    let (sc, st) = scope_env;
    if let Expr::Data(dref) = expr
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
        && let Some((v, raw)) = resolve_const_decimal_int(dref, Some(scope_env), interner)
    {
        return Some((v, raw.to_owned()));
    }
    if let Some(v) = extract_static_int_in_scope(expr, Some(scope_env), interner, folding) {
        return Some((v, v.to_string()));
    }
    if let Expr::FunctionCall { name, args, .. } = expr
        && let [SubscriptItem::Expr(Expr::Data(dref))] = args.as_slice()
        && dref.refmod.is_none()
        && dref.subscripts.is_empty()
        && let Ok(fn_canon) = interner.resolve_canonical(*name)
        && matches!(fn_canon, "LENGTH" | "BYTE-LENGTH")
        && let Some(ResolvedSymbol::DataItem(id)) =
            st.resolve_symbol_silent(sc, dref.name.base, &dref.name.qualifiers)
        && let Some(it) = items.get(id.as_u32() as usize)
        && it.dimensions.is_empty()
        && !matches!(
            it.ty,
            HirType::Group {
                odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
    {
        let units = if fn_canon == "LENGTH" {
            match &it.ty {
                HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. } => {
                    i128::from(*char_len)
                }
                _ => i128::from(it.ty.static_byte_size()),
            }
        } else {
            i128::from(it.ty.static_byte_size())
        };
        return Some((units, units.to_string()));
    }
    None
}

/// Checks one `(subject, op, negated, object)` leaf for constant truth, unsigned `< 0`, and literal overflow.
///
/// # Arguments
///
/// * `subject` - Left-hand [`Expr`].
/// * `op` - Effective [`RelOp`].
/// * `negated` - `NOT` polarity on the leaf.
/// * `object` - Right-hand [`Expr`].
/// * `span` - Leaf [`SourceSpan`].
/// * `env` - Shared [`RelationDiagEnv`] holding scope, symbol table, folding mode, layout items, and interner.
/// * `sink` - Diagnostic sink.
fn check_single_relation_leaf(
    subject: &Expr,
    op: RelOp,
    negated: NegationMode,
    object: &Expr,
    span: SourceSpan,
    env: RelationDiagEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let RelationDiagEnv {
        scope,
        symtab,
        folding,
        items,
        interner,
    } = env;
    let lhs_strong = resolve_ast_expr_strong_type(subject, scope, symtab, items, interner);
    let rhs_strong = resolve_ast_expr_strong_type(object, scope, symtab, items, interner);
    validate_strong_typedef_pair(
        lhs_strong.as_deref(),
        rhs_strong.as_deref(),
        "comparison",
        span,
        sink,
    );
    let const_env = Some((scope, symtab));
    if folding == ConstantFoldingMode::Enabled
        && let (Some((l, l_disp)), Some((r, r_disp))) = (
            extract_static_int_with_items(subject, (scope, symtab), items, interner, folding),
            extract_static_int_with_items(object, (scope, symtab), items, interner, folding),
        )
    {
        let raw = eval_ord_rel_op(l.cmp(&r), op, negated);
        let word = if raw { "TRUE" } else { "FALSE" };
        let rel_lbl = format_cobol_rel_op(op, negated);
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::ConstantNumlitExpression,
            Some(span),
            format!("expression '{l_disp}' {rel_lbl} '{r_disp}' is always {word}"),
        ));
        return;
    }
    if folding == ConstantFoldingMode::Enabled
        && let (Some(ls), Some(rs)) = (
            extract_string_const_bytes(subject, const_env),
            extract_string_const_bytes(object, const_env),
        )
    {
        let raw = eval_ord_rel_op(cmp_cobol_space_padded(&ls, &rs), op, negated);
        let word = if raw { "TRUE" } else { "FALSE" };
        let l_s = String::from_utf8_lossy(&ls);
        let r_s = String::from_utf8_lossy(&rs);
        let rel_lbl = format_cobol_rel_op(op, negated);
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::ConstantExpression,
            Some(span),
            format!("expression '{l_s}' {rel_lbl} '{r_s}' is always {word}"),
        ));
        return;
    }
    let norm_op = effective_rel_op(op, negated);
    if check_numeric_item_constant_relation(subject, object, norm_op, span, env, sink)
        || check_numeric_item_constant_relation(
            object,
            subject,
            flip_rel_op_sides(norm_op),
            span,
            env,
            sink,
        )
    {
        return;
    }
    check_unsigned_zero_relation(subject, op, negated, object, span, env, sink);
    check_relation_literal_length(subject, object, norm_op, span, env, sink);
    check_relation_literal_length(object, subject, flip_rel_op_sides(norm_op), span, env, sink);
}

/// Applies `NOT` polarity (`negated`) to `op` to obtain a single unnegated [`RelOp`].
///
/// # Arguments
///
/// * `op` - Base relational operator.
/// * `negated` - Leaf `NOT` polarity.
#[must_use]
const fn effective_rel_op(op: RelOp, negated: NegationMode) -> RelOp {
    match (op, negated) {
        (_, NegationMode::Positive) => op,
        (RelOp::Eq, NegationMode::Negated) => RelOp::Ne,
        (RelOp::Ne, NegationMode::Negated) => RelOp::Eq,
        (RelOp::Lt, NegationMode::Negated) => RelOp::Ge,
        (RelOp::Ge, NegationMode::Negated) => RelOp::Lt,
        (RelOp::Gt, NegationMode::Negated) => RelOp::Le,
        (RelOp::Le, NegationMode::Negated) => RelOp::Gt,
    }
}

/// Reverses `lhs op rhs` into `rhs flipped_op lhs`.
///
/// # Arguments
///
/// * `op` - Relational operator with `lhs` on the left.
#[must_use]
const fn flip_rel_op_sides(op: RelOp) -> RelOp {
    match op {
        RelOp::Eq => RelOp::Eq,
        RelOp::Ne => RelOp::Ne,
        RelOp::Lt => RelOp::Gt,
        RelOp::Gt => RelOp::Lt,
        RelOp::Le => RelOp::Ge,
        RelOp::Ge => RelOp::Le,
    }
}

/// Extracts raw string bytes from a string literal or a level-`78`/`01 CONSTANT` string constant.
///
/// # Arguments
///
/// * `expr` - Candidate [`Expr`].
/// * `const_env` - Optional `(scope, symtab)` pair.
#[must_use]
fn extract_string_const_bytes(
    expr: &Expr,
    const_env: Option<(ScopeId, &SymbolTable)>,
) -> Option<Vec<u8>> {
    match expr {
        Expr::Literal {
            atom: ValueAtom::String { bytes, .. },
            ..
        } => Some(bytes.clone()),
        Expr::Data(dref) if dref.subscripts.is_empty() && dref.refmod.is_none() => {
            match const_env.and_then(|(sc, st)| {
                st.resolve_symbol_silent(sc, dref.name.base, &dref.name.qualifiers)
            }) {
                Some(ResolvedSymbol::Constant(HirConstValue::Bytes(bytes))) => Some(bytes),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Formats `(op, negated)` into `GnuCOBOL`'s uppercase relational operator wording.
///
/// # Arguments
///
/// * `op` - Relational operator.
/// * `negated` - Leaf `NOT` polarity.
#[must_use]
const fn format_cobol_rel_op(op: RelOp, negated: NegationMode) -> &'static str {
    match (op, negated) {
        (RelOp::Eq, NegationMode::Positive) | (RelOp::Ne, NegationMode::Negated) => "EQUALS",
        (RelOp::Ne, NegationMode::Positive) | (RelOp::Eq, NegationMode::Negated) => "NOT EQUAL",
        (RelOp::Lt, NegationMode::Positive) | (RelOp::Ge, NegationMode::Negated) => "LESS THAN",
        (RelOp::Gt, NegationMode::Positive) | (RelOp::Le, NegationMode::Negated) => "GREATER THAN",
        (RelOp::Le, NegationMode::Positive) | (RelOp::Gt, NegationMode::Negated) => "LESS OR EQUAL",
        (RelOp::Ge, NegationMode::Positive) | (RelOp::Lt, NegationMode::Negated) => {
            "GREATER OR EQUAL"
        }
    }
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

/// Exact scaled decimal constant (`value = signed_scaled_9 * 10^-9`) for compile-time numeric relation diagnostics.
struct StaticDecConst {
    /// Whether the constant is strictly negative (`< 0`).
    neg: bool,
    /// Whether the constant is exact zero (`= 0`).
    is_zero: bool,
    /// Significant integer digit count (excluding leading zeros).
    int_digits: usize,
    /// Significant fractional digit count (excluding trailing fractional zeros).
    eff_frac_digits: usize,
    /// Display string for warning messages.
    disp: String,
    /// Value scaled by `10^9` when `eff_frac_digits <= 9` and `int_digits <= 18`.
    scaled_9: Option<i128>,
}

/// Evaluates an AST [`Expr`] as an exact decimal constant (including `ZERO`, integer/decimal literals,
/// all-digit string literals, level-`78` constants, and constant `+`/`-`/`*`/`/` expressions).
///
/// # Arguments
///
/// * `expr` - Candidate [`Expr`].
/// * `const_env` - Optional `(scope, symtab)` pair.
/// * `interner` - Symbol interner.
/// * `folding` - Active [`ConstantFoldingMode`].
#[must_use]
fn eval_static_dec_const(
    expr: &Expr,
    const_env: Option<(ScopeId, &SymbolTable)>,
    interner: &SymbolInterner,
    folding: ConstantFoldingMode,
) -> Option<StaticDecConst> {
    match expr {
        Expr::Literal { atom, .. } => eval_static_dec_atom(atom, interner),
        Expr::Data(dref) if dref.subscripts.is_empty() && dref.refmod.is_none() => {
            match const_env.and_then(|(sc, st)| {
                st.resolve_symbol_silent(sc, dref.name.base, &dref.name.qualifiers)
            }) {
                Some(ResolvedSymbol::Constant(HirConstValue::Decimal { text, scale, sign })) => {
                    let raw = interner.resolve_original(text).unwrap_or("");
                    let mut s = String::new();
                    if sign == HirDecimalSign::Negative && !raw.starts_with('-') {
                        s.push('-');
                    }
                    let clean = raw.trim_start_matches(['+', '-']);
                    let sc_u = usize::try_from(scale.get().max(0)).unwrap_or(0);
                    if sc_u == 0 || clean.contains('.') {
                        s.push_str(clean);
                    } else if clean.len() > sc_u {
                        let split = clean.len() - sc_u;
                        s.push_str(clean.get(..split).unwrap_or(""));
                        s.push('.');
                        s.push_str(clean.get(split..).unwrap_or(""));
                    } else {
                        s.push_str("0.");
                        for _ in 0..(sc_u - clean.len()) {
                            s.push('0');
                        }
                        s.push_str(clean);
                    }
                    parse_dec_const_str(&s)
                }
                Some(ResolvedSymbol::Constant(HirConstValue::Figurative(HirFigurative::Zero))) => {
                    Some(StaticDecConst {
                        neg: false,
                        is_zero: true,
                        int_digits: 0,
                        eff_frac_digits: 0,
                        disp: String::from("ZERO"),
                        scaled_9: Some(0),
                    })
                }
                _ => None,
            }
        }
        Expr::Unary { op, operand, .. } => {
            let inner = eval_static_dec_const(operand, const_env, interner, folding)?;
            match op {
                coblang_syntax::ast::UnaryOp::Plus => Some(inner),
                coblang_syntax::ast::UnaryOp::Minus => {
                    if inner.is_zero {
                        Some(inner)
                    } else {
                        let neg = !inner.neg;
                        let disp = if neg {
                            format!("-{}", inner.disp.trim_start_matches(['+', '-']))
                        } else {
                            inner.disp.trim_start_matches(['+', '-']).to_owned()
                        };
                        Some(StaticDecConst {
                            neg,
                            scaled_9: inner.scaled_9.map(|v| -v),
                            disp,
                            ..inner
                        })
                    }
                }
                coblang_syntax::ast::UnaryOp::BitNot => None,
            }
        }
        Expr::Binary { op, lhs, rhs, .. } if folding == ConstantFoldingMode::Enabled => {
            let l = eval_static_dec_const(lhs, const_env, interner, folding)?.scaled_9?;
            let r = eval_static_dec_const(rhs, const_env, interner, folding)?.scaled_9?;
            let res_9 = match op {
                BinaryOp::Add => l + r,
                BinaryOp::Sub => l - r,
                BinaryOp::Mul => l.checked_mul(r)? / 1_000_000_000,
                BinaryOp::Div if r != 0 => (l * 1_000_000_000) / r,
                _ => return None,
            };
            format_scaled_9_to_dec_const(res_9)
        }
        _ => None,
    }
}

/// Evaluates a literal [`ValueAtom`] into a [`StaticDecConst`] when numeric.
///
/// # Arguments
///
/// * `atom` - Literal [`ValueAtom`].
/// * `interner` - Symbol interner.
#[must_use]
fn eval_static_dec_atom(atom: &ValueAtom, interner: &SymbolInterner) -> Option<StaticDecConst> {
    match atom {
        ValueAtom::Figurative(FigurativeValue::Zero) => Some(StaticDecConst {
            neg: false,
            is_zero: true,
            int_digits: 0,
            eff_frac_digits: 0,
            disp: String::from("ZERO"),
            scaled_9: Some(0),
        }),
        ValueAtom::Integer(sym) => {
            parse_dec_const_str(interner.resolve_original(*sym).unwrap_or(""))
        }
        ValueAtom::Decimal {
            digits,
            scale,
            sign,
        } => {
            let raw_d = interner.resolve_original(*digits).unwrap_or("");
            let sc = usize::try_from(scale.get().max(0)).unwrap_or(0);
            let mut formatted = String::new();
            if *sign == coblang_syntax::LiteralSign::Negative && !raw_d.starts_with('-') {
                formatted.push('-');
            }
            let clean = raw_d.trim_start_matches(['+', '-']);
            if sc == 0 {
                formatted.push_str(clean);
            } else if clean.len() > sc {
                let split = clean.len() - sc;
                formatted.push_str(clean.get(..split).unwrap_or(""));
                formatted.push('.');
                formatted.push_str(clean.get(split..).unwrap_or(""));
            } else {
                formatted.push('.');
                for _ in 0..(sc - clean.len()) {
                    formatted.push('0');
                }
                formatted.push_str(clean);
            }
            parse_dec_const_str(&formatted)
        }
        ValueAtom::String { bytes, .. } => {
            let s = core::str::from_utf8(bytes).ok()?;
            if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
                parse_dec_const_str(s)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Formats a `10^9`-scaled signed integer into a [`StaticDecConst`].
///
/// # Arguments
///
/// * `val_9` - Signed value scaled by `10^9`.
#[must_use]
fn format_scaled_9_to_dec_const(val_9: i128) -> Option<StaticDecConst> {
    let neg = val_9 < 0;
    let abs = val_9.unsigned_abs();
    let int_part = abs / 1_000_000_000;
    let frac_part = abs % 1_000_000_000;
    let s = if frac_part == 0 {
        format!("{}{int_part}", if neg { "-" } else { "" })
    } else {
        let frac_s = format!("{frac_part:09}");
        let trimmed_frac = frac_s.trim_end_matches('0');
        format!("{}{int_part}.{trimmed_frac}", if neg { "-" } else { "" })
    };
    parse_dec_const_str(&s)
}

/// Parses a signed decimal string (`"0000234"`, `"-.1"`, `"1.100"`) into a [`StaticDecConst`].
///
/// # Arguments
///
/// * `raw` - Raw decimal string.
#[must_use]
fn parse_dec_const_str(raw: &str) -> Option<StaticDecConst> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let neg_sign = trimmed.starts_with('-');
    let body = trimmed.trim_start_matches(['+', '-']);
    let (int_raw, frac_raw, has_dot) = if let Some((i, f)) = body.split_once('.') {
        (i, f, true)
    } else {
        (body, "", false)
    };
    if (int_raw.is_empty() && frac_raw.is_empty())
        || !int_raw.bytes().all(|b| b.is_ascii_digit())
        || !frac_raw.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let sig_int = int_raw.trim_start_matches('0');
    let eff_frac = frac_raw.trim_end_matches('0');
    let is_zero = sig_int.is_empty() && eff_frac.is_empty();
    let neg = neg_sign && !is_zero;
    let disp_int = if sig_int.is_empty() {
        if int_raw.is_empty() { "" } else { "0" }
    } else {
        sig_int
    };
    let mut disp = String::new();
    if neg {
        disp.push('-');
    }
    disp.push_str(disp_int);
    if has_dot {
        disp.push('.');
        disp.push_str(frac_raw);
    }
    let scaled_9 = if sig_int.len() <= 18 && eff_frac.len() <= 9 {
        let i_val: i128 = sig_int.parse().unwrap_or(0);
        let mut f_padded = String::from(eff_frac);
        while f_padded.len() < 9 {
            f_padded.push('0');
        }
        let f_val: i128 = f_padded.parse().unwrap_or(0);
        let mag = i_val * 1_000_000_000 + f_val;
        Some(if neg { -mag } else { mag })
    } else {
        None
    };
    Some(StaticDecConst {
        neg,
        is_zero,
        int_digits: sig_int.len(),
        eff_frac_digits: eff_frac.len(),
        disp,
        scaled_9,
    })
}

/// Resolved `PICTURE` capacity, signedness, and source spelling of a numeric data item in a constant relation.
#[derive(Clone, Copy)]
struct NumericRelationItemSpec<'a> {
    /// Total decimal digit positions (`1..=38`).
    digits: coblang_common::DigitCount,
    /// Decimal scale factor.
    scale: coblang_common::ScaleFactor,
    /// Whether the item is unsigned (`PIC 9...`).
    is_unsigned: bool,
    /// Source-level item name for diagnostic messages.
    item_name: &'a str,
    /// Integer digit capacity (`max(digits - scale, 0)`).
    int_cap: usize,
    /// Fractional digit capacity (`max(scale, 0)`).
    frac_cap: usize,
}

/// Checks numeric-item vs constant-literal/expression relations for precision, digit-overflow, sign, and max/min bounds (`syn_misc/0003`).
///
/// # Arguments
///
/// * `data_side` - Candidate numeric data-reference [`Expr`].
/// * `const_side` - Candidate constant/literal [`Expr`].
/// * `item_op` - Effective [`RelOp`] normalized with `data_side` on the left.
/// * `span` - Diagnostic [`SourceSpan`].
/// * `env` - Shared [`RelationDiagEnv`] holding scope, symbol table, folding mode, layout items, and interner.
/// * `sink` - Diagnostic sink.
fn check_numeric_item_constant_relation(
    data_side: &Expr,
    const_side: &Expr,
    item_op: RelOp,
    span: SourceSpan,
    env: RelationDiagEnv<'_>,
    sink: &mut DiagnosticSink,
) -> bool {
    let RelationDiagEnv {
        scope,
        symtab,
        folding,
        items,
        interner,
    } = env;
    let Expr::Data(dref) = data_side else {
        return false;
    };
    if dref.refmod.is_some()
        || matches!(const_side, Expr::Data(od) if symtab.resolve_symbol_silent(scope, od.name.base, &od.name.qualifiers).is_some_and(|s| matches!(s, ResolvedSymbol::DataItem(_))))
    {
        return false;
    }
    let Some(ResolvedSymbol::DataItem(id)) =
        symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)
    else {
        return false;
    };
    let Some(it) = items.get(id.as_u32() as usize) else {
        return false;
    };
    let (digits, scale, is_unsigned) = match &it.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (*digits, *scale, *sign == NumericSignSpec::Unsigned),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        }
        | HirType::BinaryInt {
            digits,
            scale,
            sign,
            trunc: TruncationPolicy::TruncateToPic,
            ..
        } => (*digits, *scale, *sign == Signedness::Unsigned),
        _ => return false,
    };
    let item_name = interner.resolve_original(dref.name.base).unwrap_or("item");
    if let Expr::Literal {
        atom: ValueAtom::String { bytes, .. },
        ..
    } = const_side
        && !bytes.iter().all(u8::is_ascii_digit)
    {
        let lit_s = String::from_utf8_lossy(bytes);
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::ConstantExpression,
            Some(span),
            format!("literal '{lit_s}' is alphanumeric but '{item_name}' is numeric"),
        ));
        return true;
    }
    let Some(cst) = eval_static_dec_const(const_side, Some((scope, symtab)), interner, folding)
    else {
        return false;
    };
    let spec = NumericRelationItemSpec {
        digits,
        scale,
        is_unsigned,
        item_name,
        int_cap: usize::try_from((i16::from(digits.get()) - scale.get()).max(0)).unwrap_or(0),
        frac_cap: usize::try_from(scale.get().max(0)).unwrap_or(0),
    };
    if !try_emit_unsigned_constant_relation_diag(spec, &cst, item_op, span, sink) {
        emit_numeric_capacity_relation_diags(spec, &cst, item_op, span, sink);
    }
    true
}

/// Emits unsigned-vs-zero or unsigned-vs-negative constant-relation warnings, returning `true` if handled.
///
/// # Arguments
///
/// * `spec` - Resolved [`NumericRelationItemSpec`] of the numeric item.
/// * `cst` - Evaluated [`StaticDecConst`].
/// * `item_op` - Effective [`RelOp`] normalized with `spec` on the left.
/// * `span` - Diagnostic [`SourceSpan`].
/// * `sink` - Diagnostic sink.
fn try_emit_unsigned_constant_relation_diag(
    spec: NumericRelationItemSpec<'_>,
    cst: &StaticDecConst,
    item_op: RelOp,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    let item_name = spec.item_name;
    if spec.is_unsigned && cst.is_zero {
        match item_op {
            RelOp::Lt => {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::ConstantExpression,
                    Some(span),
                    format!("unsigned '{item_name}' may not be LESS THAN ZERO"),
                ));
            }
            RelOp::Ge => {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::ConstantExpression,
                    Some(span),
                    format!("unsigned '{item_name}' may always be GREATER OR EQUAL ZERO"),
                ));
            }
            _ => {}
        }
        return true;
    }

    if spec.is_unsigned && cst.neg {
        if cst.eff_frac_digits > spec.frac_cap {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ConstantExpression,
                Some(span),
                format!(
                    "literal '{}' has more decimals than '{item_name}'",
                    cst.disp
                ),
            ));
        }
        let msg = match item_op {
            RelOp::Lt | RelOp::Le => {
                format!("unsigned '{item_name}' may not be LESS THAN {}", cst.disp)
            }
            RelOp::Gt => format!(
                "unsigned '{item_name}' may always be GREATER THAN {}",
                cst.disp
            ),
            RelOp::Ge => format!(
                "unsigned '{item_name}' may always be GREATER OR EQUAL {}",
                cst.disp
            ),
            RelOp::Eq => String::from("expression is always FALSE"),
            RelOp::Ne => String::from("expression is always TRUE"),
        };
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::ConstantExpression,
            Some(span),
            msg,
        ));
        return true;
    }
    false
}

/// Emits fractional-precision, integer-digit-overflow, and maximum/minimum `PIC` boundary warnings for a constant numeric relation.
///
/// # Arguments
///
/// * `spec` - Resolved [`NumericRelationItemSpec`] of the numeric item.
/// * `cst` - Evaluated [`StaticDecConst`].
/// * `item_op` - Effective [`RelOp`] normalized with `spec` on the left.
/// * `span` - Diagnostic [`SourceSpan`].
/// * `sink` - Diagnostic sink.
fn emit_numeric_capacity_relation_diags(
    spec: NumericRelationItemSpec<'_>,
    cst: &StaticDecConst,
    item_op: RelOp,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let item_name = spec.item_name;
    if cst.eff_frac_digits > spec.frac_cap {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::ConstantExpression,
            Some(span),
            format!(
                "literal '{}' has more decimals than '{item_name}'",
                cst.disp
            ),
        ));
        if matches!(item_op, RelOp::Eq | RelOp::Ne) {
            let word = if item_op == RelOp::Eq {
                "FALSE"
            } else {
                "TRUE"
            };
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ConstantExpression,
                Some(span),
                format!("expression is always {word}"),
            ));
        }
        return;
    }

    if cst.int_digits > spec.int_cap {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::ConstantExpression,
            Some(span),
            format!("literal '{}' has more digits than '{item_name}'", cst.disp),
        ));
        let always_true = if cst.neg {
            matches!(item_op, RelOp::Ne | RelOp::Gt | RelOp::Ge)
        } else {
            matches!(item_op, RelOp::Ne | RelOp::Lt | RelOp::Le)
        };
        let word = if always_true { "TRUE" } else { "FALSE" };
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::ConstantExpression,
            Some(span),
            format!("expression is always {word}"),
        ));
        return;
    }

    if spec.scale.get() >= 0 && usize::from(spec.digits.get()) <= 18 && spec.frac_cap <= 9 {
        let c_9 = cst.scaled_9.unwrap_or(0);
        let total_nines = 10_i128.pow(u32::from(spec.digits.get())) - 1;
        let scale_factor_9 = 10_i128.pow(9 - u32::try_from(spec.frac_cap).unwrap_or(0));
        let max_9 = total_nines.saturating_mul(scale_factor_9);
        let max_disp = format_max_pic_bound(spec.int_cap, spec.frac_cap);
        if c_9 == max_9 && matches!(item_op, RelOp::Gt | RelOp::Ge) {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ConstantExpression,
                Some(span),
                format!("'{item_name}' may not be GREATER THAN {max_disp}"),
            ));
        } else if !spec.is_unsigned && c_9 == -max_9 && matches!(item_op, RelOp::Lt | RelOp::Le) {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ConstantExpression,
                Some(span),
                format!("'{item_name}' may not be LESS THAN -{max_disp}"),
            ));
        }
    }
}

/// Formats the maximum `999[.99]` decimal magnitude for `int_digits` and `frac_digits`.
///
/// # Arguments
///
/// * `int_digits` - Integer digit positions.
/// * `frac_digits` - Fractional digit positions.
#[must_use]
fn format_max_pic_bound(int_digits: usize, frac_digits: usize) -> String {
    let mut s = "9".repeat(int_digits);
    if frac_digits > 0 {
        s.push('.');
        s.push_str(&"9".repeat(frac_digits));
    }
    s
}

/// Returns `true` when `expr` is a literal `ZERO` or static zero constant (`0`, `0.0`, `.0`).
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
    eval_static_dec_const(expr, const_env, interner, ConstantFoldingMode::Enabled)
        .is_some_and(|c| c.is_zero)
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
/// * `env` - Shared [`RelationDiagEnv`] holding scope, symbol table, layout items, and interner.
/// * `sink` - Diagnostic sink.
fn check_unsigned_zero_relation(
    subject: &Expr,
    op: RelOp,
    negated: NegationMode,
    object: &Expr,
    span: SourceSpan,
    env: RelationDiagEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let RelationDiagEnv {
        scope,
        symtab,
        items,
        interner,
        ..
    } = env;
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
            WarningGroup::ConstantExpression,
            Some(span),
            String::from("unsigned item relation against `ZERO` has constant outcome"),
        ));
    }
}

/// Extracts literal bytes when comparing a character/group item (or reference-modified slice) against a literal (`syn_misc/0003`).
///
/// # Arguments
///
/// * `expr` - Candidate literal [`Expr`].
/// * `interner` - Symbol interner.
#[must_use]
fn extract_alpha_cmp_lit_bytes(expr: &Expr, interner: &SymbolInterner) -> Option<Vec<u8>> {
    match expr {
        Expr::Literal { atom, .. } => match atom {
            ValueAtom::String { bytes, .. } => Some(bytes.clone()),
            ValueAtom::Integer(sym) => Some(
                interner
                    .resolve_original(*sym)
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec(),
            ),
            ValueAtom::Decimal {
                digits,
                scale,
                sign,
            } => {
                let raw = interner.resolve_original(*digits).unwrap_or("");
                let sc = usize::try_from(scale.get().max(0)).unwrap_or(0);
                let mut s = String::new();
                if *sign == coblang_syntax::LiteralSign::Negative && !raw.starts_with('-') {
                    s.push('-');
                }
                let clean = raw.trim_start_matches(['+', '-']);
                if sc == 0 {
                    s.push_str(clean);
                } else if clean.len() > sc {
                    let split = clean.len() - sc;
                    s.push_str(clean.get(..split).unwrap_or(""));
                    s.push('.');
                    s.push_str(clean.get(split..).unwrap_or(""));
                } else {
                    s.push('.');
                    for _ in 0..(sc - clean.len()) {
                        s.push('0');
                    }
                    s.push_str(clean);
                }
                Some(s.into_bytes())
            }
            _ => None,
        },
        _ => None,
    }
}

/// Diagnoses literals longer than the compared character/group data item or reference-modification slice (`syn_misc/0003`).
///
/// # Arguments
///
/// * `data_side` - Candidate data-reference [`Expr`].
/// * `lit_side` - Candidate literal [`Expr`].
/// * `item_op` - Effective [`RelOp`] normalized with `data_side` on the left.
/// * `span` - Relation span.
/// * `env` - Shared [`RelationDiagEnv`] holding scope, symbol table, folding mode, layout items, and interner.
/// * `sink` - Diagnostic sink.
fn check_relation_literal_length(
    data_side: &Expr,
    lit_side: &Expr,
    item_op: RelOp,
    span: SourceSpan,
    env: RelationDiagEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let RelationDiagEnv {
        scope,
        symtab,
        folding,
        items,
        interner,
    } = env;
    let (Expr::Data(dref), Some(lit_bytes)) =
        (data_side, extract_alpha_cmp_lit_bytes(lit_side, interner))
    else {
        return;
    };
    let Some(ResolvedSymbol::DataItem(id)) =
        symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)
    else {
        return;
    };
    let Some(it) = items.get(id.as_u32() as usize) else {
        return;
    };
    let base_sz = it.ty.static_byte_size() as usize;
    let max_len = if let Some(rm) = &dref.refmod {
        let const_env = Some((scope, symtab));
        let off_opt = extract_static_int_in_scope(&rm.offset, const_env, interner, folding);
        let len_opt = rm
            .length
            .as_ref()
            .and_then(|le| extract_static_int_in_scope(le, const_env, interner, folding));
        let max_from_off = off_opt
            .and_then(|o| usize::try_from(o).ok())
            .filter(|&o| o >= 1 && o <= base_sz)
            .map_or(base_sz, |o| base_sz - o + 1);
        len_opt
            .and_then(|l| usize::try_from(l).ok())
            .filter(|&l| l >= 1)
            .map_or(max_from_off, |l| max_from_off.min(l))
    } else if matches!(
        it.ty.category(),
        DataCategory::Group
            | DataCategory::Alphanumeric
            | DataCategory::Alphabetic
            | DataCategory::AlphanumericEdited
    ) {
        base_sz
    } else {
        return;
    };

    let non_space_overflow = lit_bytes.len() > max_len
        && lit_bytes
            .get(max_len..)
            .is_some_and(|tail| tail.iter().any(|&b| b != b' '));
    if non_space_overflow {
        let lit_s = String::from_utf8_lossy(&lit_bytes);
        let item_name = interner.resolve_original(dref.name.base).unwrap_or("item");
        let msg = if dref.refmod.is_some() {
            format!("literal '{lit_s}' is longer than reference-modification of '{item_name}'")
        } else {
            format!("literal '{lit_s}' is longer than '{item_name}'")
        };
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::ConstantExpression,
            Some(span),
            msg,
        ));
        if matches!(item_op, RelOp::Eq | RelOp::Ne) {
            let word = if item_op == RelOp::Eq {
                "FALSE"
            } else {
                "TRUE"
            };
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ConstantExpression,
                Some(span),
                format!("expression is always {word}"),
            ));
        }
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
    let parent_lbl = parent
        .name
        .and_then(|s| interner.resolve_original(s).ok())
        .unwrap_or("item");
    for (low, opt_high) in &cond_88.ranges {
        if opt_high.is_none()
            && let Some(msg) = const_value_overflow_message(low, &parent.ty, parent_lbl, interner)
        {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0004Truncate,
                WarningGroup::ConstantExpression,
                Some(cond_88.span),
                msg,
            ));
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ConstantExpression,
                Some(cond_88.span),
                String::from("expression is always FALSE"),
            ));
        }
    }
}

/// Emits `value size exceeds data size` when `SET cond-88 TO TRUE/FALSE` moves an oversized value (`syn_misc/0004`).
///
/// # Arguments
///
/// * `val` - Chosen [`HirConstValue`] moved to the parent item.
/// * `parent_ty` - Parent conditional variable [`HirType`].
/// * `interner` - Symbol interner.
/// * `span` - `SET` statement span.
/// * `sink` - Diagnostic sink.
pub(crate) fn validate_set_88_truncation(
    val: &HirConstValue,
    parent_ty: &HirType,
    interner: &SymbolInterner,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if const_value_overflow_message(val, parent_ty, "item", interner).is_some() {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::Others,
            Some(span),
            String::from("value size exceeds data size"),
        ));
    }
}

/// Returns a truncation message when `val` cannot match any value stored in `ty` due to byte-length or digit-count overflow.
///
/// # Arguments
///
/// * `val` - Candidate [`HirConstValue`].
/// * `ty` - Parent conditional variable [`HirType`].
/// * `parent_lbl` - Display name of the parent conditional variable.
/// * `interner` - Symbol interner.
#[must_use]
fn const_value_overflow_message(
    val: &HirConstValue,
    ty: &HirType,
    parent_lbl: &str,
    interner: &SymbolInterner,
) -> Option<String> {
    match val {
        HirConstValue::Bytes(bytes) => {
            let cap = ty.static_byte_size() as usize;
            let overflows = bytes.len() > cap
                && bytes
                    .get(cap..)
                    .is_some_and(|tail| tail.iter().any(|&b| b != b' '));
            overflows.then(|| {
                format!(
                    "literal '{}' is longer than '{parent_lbl}'",
                    String::from_utf8_lossy(bytes)
                )
            })
        }
        HirConstValue::Decimal { text, scale, .. } => {
            let raw_orig = interner.resolve_original(*text).unwrap_or("");
            let sig_digits = raw_orig.trim_start_matches(['+', '-', '0']).len();
            let item_digits = match ty {
                HirType::ZonedDecimal { digits, .. }
                | HirType::PackedDecimal { digits, .. }
                | HirType::BinaryInt { digits, .. } => usize::from(digits.get()),
                _ => return None,
            };
            (scale.get() == 0 && sig_digits > item_digits)
                .then(|| format!("literal '{raw_orig}' has more digits than '{parent_lbl}'"))
        }
        _ => None,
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
    let all_ids: BTreeSet<DataItemId> = items.iter().map(|i| i.id).collect();
    validate_referenced_dangling_linkage_items(
        items,
        bound_roots,
        based_items,
        &all_ids,
        interner,
        sink,
    );
}

/// Emits `-Wlinkage` (`WarningGroup::ImplicitDefine`) warnings for referenced root `LINKAGE` items
/// not bound by `USING`, `RETURNING`, or `BASED` (`syn_misc/0087`).
///
/// # Arguments
///
/// * `items` - Unit [`HirDataItem`] arena.
/// * `bound_roots` - Root symbols bound via `PROCEDURE DIVISION USING`/`RETURNING`, `ENTRY USING`, or `SET ADDRESS OF`.
/// * `based_items` - Items declared with `BASED`.
/// * `referenced_roots` - Primary `01`/`77` root [`DataItemId`]s referenced in `PROCEDURE DIVISION`.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(crate) fn validate_referenced_dangling_linkage_items(
    items: &[HirDataItem],
    bound_roots: &BTreeSet<SymbolId>,
    based_items: &BTreeSet<DataItemId>,
    referenced_roots: &BTreeSet<DataItemId>,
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
            && referenced_roots.contains(&item.id)
            && let Some(sym) = item.name
            && !bound_roots.contains(&sym)
        {
            let lbl = interner.resolve_original(sym).unwrap_or("LINKAGE");
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ImplicitDefine,
                Some(item.span),
                format!("LINKAGE item '{lbl}' is not a PROCEDURE USING parameter"),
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

/// Emits a warning when `0 ** exp` has a constant non-positive `exp <= 0` (`run_fundamental/0071`).
///
/// # Arguments
///
/// * `base` - Exponentiation base [`Expr`].
/// * `exponent` - Exponent [`Expr`].
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `span` - Operator or statement span.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_pow_zero_constant(
    base: &Expr,
    exponent: &Expr,
    scope: ScopeId,
    symtab: &SymbolTable,
    span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let env = Some((scope, symtab));
    if is_zero_constant_expr(base, env, interner)
        && (is_zero_constant_expr(exponent, env, interner)
            || extract_static_int_in_scope(exponent, env, interner, ConstantFoldingMode::Enabled)
                .is_some_and(|e| e <= 0))
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(span),
            String::from("invalid exponentiation of constant ZERO"),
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

/// Returns the integer-digit capacity (`(digits - scale).max(0)`) of a fixed-point numeric [`HirType`].
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
#[must_use]
fn numeric_integer_digit_capacity(ty: &HirType) -> Option<i16> {
    match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. }
        | HirType::BinaryInt { digits, scale, .. } => {
            Some((i16::from(digits.get()) - scale.get()).max(0))
        }
        _ => None,
    }
}

/// Emits `-Wtruncate` / `-Wothers` / `-Wpossible-truncate` warnings for numeric `MOVE` truncation or unsigned destination sign loss.
///
/// # Arguments
///
/// * `src_hir` - Lowered `MOVE` source expression.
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
    if let HirExpr::Place(src_pl) = src_hir
        && let (Some(src_int), Some(dst_int)) = (
            numeric_integer_digit_capacity(&src_pl.effective_ty),
            numeric_integer_digit_capacity(dst_ty),
        )
        && src_int > dst_int
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::PossibleTruncate,
            Some(span),
            String::from("some digits may be truncated"),
        ));
    }
    if let HirExpr::Const {
        value: HirConstValue::Bytes(bytes),
        ..
    } = src_hir
        && matches!(
            dst_ty.category(),
            DataCategory::Alphabetic
                | DataCategory::Alphanumeric
                | DataCategory::AlphanumericEdited
                | DataCategory::Group
        )
    {
        let cap = dst_ty.static_byte_size() as usize;
        if bytes.len() > cap
            && bytes
                .get(cap..)
                .is_some_and(|tail| tail.iter().any(|&b| b != b' '))
        {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0004Truncate,
                WarningGroup::Others,
                Some(span),
                String::from("value size exceeds data size"),
            ));
        }
        return;
    }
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
    if dst_ty_exceeds_sig_digits(dst_ty, sig_head, pad_zeros, sig_len) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::Others,
            Some(span),
            String::from("value size exceeds data size"),
        ));
    }
}

/// Returns `true` when the decimal literal integer magnitude `(sig_head, pad_zeros, sig_len)` overflows `dst_ty`.
///
/// # Arguments
///
/// * `dst_ty` - Destination [`HirType`].
/// * `sig_head` - Non-zero leading decimal digits (empty when zero).
/// * `pad_zeros` - Trailing zero count from negative `ScaleFactor`.
/// * `sig_len` - Total significant integer digits.
#[must_use]
fn dst_ty_exceeds_sig_digits(
    dst_ty: &HirType,
    sig_head: &str,
    pad_zeros: usize,
    sig_len: usize,
) -> bool {
    match dst_ty {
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
                exceeds_full_binary_range(sig_head, pad_zeros, sig_len, *byte_width, *sign)
            }
        }
        _ => false,
    }
}

/// Returns `true` when the integer magnitude `(sig_head, pad_zeros)` overflows full binary `(byte_width, sign)`.
///
/// # Arguments
///
/// * `sig_head` - Non-zero leading decimal digits (empty when zero).
/// * `pad_zeros` - Trailing zero count from negative `ScaleFactor`.
/// * `sig_len` - Total significant integer digits.
/// * `byte_width` - Binary storage byte width (`1..=16`).
/// * `sign` - Signed vs unsigned binary mode.
#[must_use]
fn exceeds_full_binary_range(
    sig_head: &str,
    pad_zeros: usize,
    sig_len: usize,
    byte_width: u8,
    sign: Signedness,
) -> bool {
    let mut full_int = String::with_capacity(sig_len);
    if !sig_head.is_empty() {
        full_int.push_str(sig_head);
        full_int.extend(core::iter::repeat_n('0', pad_zeros));
    }
    let bits = u32::from(byte_width).saturating_mul(8);
    let max_val = match (sign, bits) {
        (Signedness::Unsigned, 0..=127) => (1_u128 << bits) - 1,
        (Signedness::Unsigned, _) => u128::MAX,
        (Signedness::Signed, 1..=128) => (1_u128 << (bits - 1)) - 1,
        (Signedness::Signed, _) => 0,
    };
    full_int
        .parse::<u128>()
        .map_or(!full_int.is_empty(), |v| v > max_val)
}

/// Validates that `stmt` does not mutate any read-only `CONSTANT SECTION` data item (`COBOL-60`..=`COBOL-65`).
///
/// # Arguments
///
/// * `stmt` - AST statement under inspection.
/// * `layout` - Solved data layout carrying `constant_section_items`.
/// * `scope` - Active lexical [`ScopeId`].
/// * `symtab` - Program [`SymbolTable`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - [`DiagnosticSink`] receiving [`DiagnosticCode::E0008TypeMismatch`] errors.
pub fn validate_stmt_constant_mutations(
    stmt: &coblang_syntax::ast::Stmt,
    layout: &SolvedDataLayout,
    scope: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if layout.constant_section_items.is_empty() && layout.dyntbl_by_cap_item.is_empty() {
        return;
    }
    let is_set = matches!(stmt, coblang_syntax::ast::Stmt::Set { .. });
    let mut targets: Vec<&DataRef> = Vec::new();
    collect_stmt_mutated_drefs(stmt, &mut targets);
    for dref in targets {
        if let Some(ResolvedSymbol::DataItem(item_id)) =
            symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)
        {
            if layout.constant_section_items.contains(&item_id) {
                let lbl = interner.resolve_original(dref.name.base).unwrap_or("item");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dref.span),
                    format!("cannot modify read-only CONSTANT SECTION item `{lbl}`"),
                ));
            } else if !is_set && layout.dyntbl_by_cap_item.contains_key(&item_id) {
                let lbl = interner.resolve_original(dref.name.base).unwrap_or("item");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dref.span),
                    format!("cannot modify OCCURS DYNAMIC CAPACITY item `{lbl}` outside `SET`"),
                ));
            }
        }
    }
}

/// Appends every receiving [`DataRef`] directly mutated by `stmt` into `out`.
///
/// # Arguments
///
/// * `stmt` - AST statement under inspection.
/// * `out` - Output vector of mutated [`DataRef`] borrows.
fn collect_stmt_mutated_drefs<'a>(stmt: &'a coblang_syntax::ast::Stmt, out: &mut Vec<&'a DataRef>) {
    use coblang_syntax::ast::{InspectOperation, Stmt};

    match stmt {
        Stmt::Move { targets, .. } | Stmt::Initialize { targets, .. } => out.extend(targets),
        Stmt::Add {
            to_targets,
            giving_targets,
            ..
        } => out.extend(to_targets.iter().chain(giving_targets).map(|r| &r.target)),
        Stmt::Subtract {
            from_targets,
            giving_targets,
            ..
        } => out.extend(from_targets.iter().chain(giving_targets).map(|r| &r.target)),
        Stmt::Multiply {
            by_targets,
            giving_targets,
            ..
        } => out.extend(by_targets.iter().chain(giving_targets).map(|r| &r.target)),
        Stmt::Divide {
            into_targets,
            giving_targets,
            remainder,
            ..
        } => {
            out.extend(into_targets.iter().chain(giving_targets).map(|r| &r.target));
            out.extend(remainder.as_ref());
        }
        Stmt::Compute { targets, .. } => out.extend(targets.iter().map(|r| &r.target)),
        Stmt::Accept { target, .. } | Stmt::Transform { target, .. } => out.push(target),
        Stmt::Inspect {
            target, operations, ..
        } => {
            if let Expr::Data(dref) = target
                && operations.iter().any(|op| {
                    matches!(
                        op,
                        InspectOperation::Replacing { .. } | InspectOperation::Converting { .. }
                    )
                })
            {
                out.push(dref);
            }
            for op in operations {
                if let InspectOperation::Tallying { counter, .. } = op {
                    out.push(counter);
                }
            }
        }
        other => collect_stmt_mutated_drefs_flow_io(other, out),
    }
}

/// Appends receiving [`DataRef`]s for string, `SET`, I/O `INTO`, `PERFORM VARYING`, and `CALL` statements.
///
/// # Arguments
///
/// * `stmt` - AST statement under inspection.
/// * `out` - Output vector of mutated [`DataRef`] borrows.
fn collect_stmt_mutated_drefs_flow_io<'a>(
    stmt: &'a coblang_syntax::ast::Stmt,
    out: &mut Vec<&'a DataRef>,
) {
    use coblang_syntax::ast::{CallArg, CallReturning, PassingMode, PerformControl, Stmt};

    match stmt {
        Stmt::StringVerb { into, pointer, .. } => {
            out.push(into);
            out.extend(pointer.as_ref());
        }
        Stmt::Unstring {
            targets,
            pointer,
            tallying,
            ..
        } => {
            for ut in targets {
                out.push(&ut.into);
                out.extend(ut.delimiter_in.as_ref());
                out.extend(ut.count_in.as_ref());
            }
            out.extend(pointer.as_ref());
            out.extend(tallying.as_ref());
        }
        Stmt::Set { actions, .. } => {
            for act in actions {
                if let SetAction::ToValue { targets, .. }
                | SetAction::ToEntry { targets, .. }
                | SetAction::StepIndex { targets, .. }
                | SetAction::ConditionState { targets, .. } = act
                {
                    out.extend(targets);
                }
            }
        }
        Stmt::Read {
            into: Some(dst), ..
        }
        | Stmt::Return {
            into: Some(dst), ..
        } => out.push(dst),
        Stmt::PerformOutofLine {
            control: PerformControl::Varying { clauses, .. },
            ..
        }
        | Stmt::PerformInline {
            control: PerformControl::Varying { clauses, .. },
            ..
        } => out.extend(clauses.iter().map(|c| &c.counter)),
        Stmt::Call {
            args, returning, ..
        } => {
            for arg in args {
                if let CallArg::Value {
                    mode: PassingMode::ByReference,
                    expr: Expr::Data(dref),
                    ..
                } = arg
                {
                    out.push(dref);
                }
            }
            if let CallReturning::Target(ret_ref) = returning {
                out.push(ret_ref);
            }
        }
        _ => {}
    }
}

/// Collects canonical uppercase `TYPEDEF IS STRONG` names declared in `data` (seeded with `inherited`).
///
/// # Arguments
///
/// * `data` - Unit [`coblang_syntax::ast::DataDivision`] AST.
/// * `inherited` - Enclosing `IS GLOBAL` strong `TYPEDEF` canonical names.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub(crate) fn collect_data_division_strong_typedefs(
    data: &DataDivision,
    inherited: &BTreeSet<String>,
    interner: &SymbolInterner,
) -> BTreeSet<String> {
    let mut strong = inherited.clone();
    let sections = [
        data.working_storage.as_slice(),
        data.local_storage.as_slice(),
        data.linkage.as_slice(),
    ];
    for entries in sections {
        for entry in entries {
            if let (
                coblang_syntax::ast::DataEntryName::Named(sym),
                coblang_syntax::ast::TypeRole::Typedef { base, strength },
            ) = (entry.name, &entry.flags.type_role)
            {
                let derived_strong = base.is_some_and(|(bs, _)| {
                    interner
                        .resolve_canonical(bs)
                        .is_ok_and(|c| strong.contains(c))
                });
                if *strength == coblang_syntax::ast::TypedefStrength::Strong || derived_strong {
                    let _ignored =
                        strong.insert(interner.resolve_canonical(sym).unwrap_or("").to_owned());
                }
            }
        }
    }
    strong
}

/// Extracts `(param_strong_types, return_strong_type)` for a unit's `PROCEDURE DIVISION` header.
///
/// # Arguments
///
/// * `data` - Unit [`coblang_syntax::ast::DataDivision`] AST.
/// * `header` - Unit [`coblang_syntax::ast::ProcedureHeader`] AST.
/// * `inherited_strong` - Enclosing `IS GLOBAL` strong `TYPEDEF` canonical names.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub(crate) fn collect_unit_formal_strong_sig(
    data: &DataDivision,
    header: &coblang_syntax::ast::ProcedureHeader,
    inherited_strong: &BTreeSet<String>,
    interner: &SymbolInterner,
) -> (Vec<Option<String>>, Option<String>) {
    let strong_set = collect_data_division_strong_typedefs(data, inherited_strong, interner);
    let lookup = |sym: SymbolId| -> Option<String> {
        let entry = data
            .linkage
            .iter()
            .find(|e| e.name == coblang_syntax::ast::DataEntryName::Named(sym))?;
        let coblang_syntax::ast::TypeRole::TypeInstance { type_sym, .. } = entry.flags.type_role
        else {
            return None;
        };
        let canon = interner.resolve_canonical(type_sym).unwrap_or("");
        if strong_set.contains(canon) {
            Some(canon.to_owned())
        } else {
            None
        }
    };
    let params = header.using_params.iter().map(|p| lookup(p.name)).collect();
    let ret = header.returning.and_then(lookup);
    (params, ret)
}

/// Resolves the canonical `STRONG` `TYPEDEF` name of a [`HirDataItem`] if it has one.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] table.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub(crate) fn resolve_item_strong_type(
    item_id: DataItemId,
    items: &[HirDataItem],
    interner: &SymbolInterner,
) -> Option<String> {
    let ts = items
        .get(item_id.as_u32() as usize)
        .and_then(|it| it.strong_typedef)?;
    interner.resolve_canonical(ts).ok().map(str::to_owned)
}

/// Resolves the canonical `STRONG` `TYPEDEF` name of a lowered [`HirExpr`], if any.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
/// * `items` - Solved [`HirDataItem`] table.
/// * `udf_sigs` - Group User-Defined Function signature table.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub(crate) fn resolve_hir_expr_strong_type(
    expr: &HirExpr,
    items: &[HirDataItem],
    udf_sigs: &std::collections::BTreeMap<String, crate::intrinsics::UdfUnitSignature>,
    interner: &SymbolInterner,
) -> Option<String> {
    match expr {
        HirExpr::Place(pl) => resolve_item_strong_type(pl.item, items, interner),
        HirExpr::M12Call(call) => match &call.callee {
            coblang_hir::HirM12Callee::UserDefined { external_name }
            | coblang_hir::HirM12Callee::FunctionPointer {
                proto_external: Some(external_name),
                ..
            } => {
                let key = interner.resolve_canonical(*external_name).unwrap_or("");
                udf_sigs
                    .get(key)
                    .and_then(|sig| sig.return_strong_type.clone())
            }
            _ => None,
        },
        _ => None,
    }
}

/// Resolves the canonical `STRONG` `TYPEDEF` name of an AST [`Expr`], if any.
///
/// # Arguments
///
/// * `expr` - Candidate AST [`Expr`].
/// * `scope` - Active [`ScopeId`].
/// * `symtab` - Unit [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] table.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub(crate) fn resolve_ast_expr_strong_type(
    expr: &Expr,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &SymbolInterner,
) -> Option<String> {
    let Expr::Data(dref) = expr else {
        return None;
    };
    let ResolvedSymbol::DataItem(id) =
        symtab.resolve_symbol_silent(scope, dref.name.base, &dref.name.qualifiers)?
    else {
        return None;
    };
    resolve_item_strong_type(id, items, interner)
}

/// Enforces nominal `TYPEDEF IS STRONG` equality whenever either `lhs` or `rhs` carries a `STRONG` type.
///
/// # Arguments
///
/// * `lhs` - Left/source/actual canonical `STRONG` type name, if any.
/// * `rhs` - Right/destination/formal canonical `STRONG` type name, if any.
/// * `verb_context` - Diagnostic context label (`"MOVE"`, `"comparison"`, `"EVALUATE"`, `"CALL"`, `"FUNCTION"`, `"INVOKE"`).
/// * `span` - Offending statement/expression span.
/// * `sink` - Compiler [`DiagnosticSink`].
pub(crate) fn validate_strong_typedef_pair(
    lhs: Option<&str>,
    rhs: Option<&str>,
    verb_context: &str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if (lhs.is_some() || rhs.is_some()) && lhs != rhs {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "type mismatch in {verb_context}: incompatible STRONG TYPEDEF types ('{}' vs '{}')",
                lhs.unwrap_or("untyped"),
                rhs.unwrap_or("untyped")
            ),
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
        let grp =
            preprocess_source_file("tc.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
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
            eval_static_dec_atom(&ValueAtom::Figurative(FigurativeValue::Space), &interner)
                .is_none()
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
                    dst_ref: &mk_dref_full(
                        s_a,
                        Vec::new(),
                        ds,
                        Some(mk_rm(lit(s3), Some(lit(s1)))),
                    ),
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
            let _ignored =
                extract_string_const_bytes(&Expr::Data(dref_v.clone()), Some((sc, symtab)));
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
}
