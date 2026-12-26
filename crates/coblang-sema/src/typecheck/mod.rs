//! Semantic validation for files, `MOVE` categories, arithmetic operands, subscripts, refmods, `SET`, and intrinsics.

/// Submodule `intrinsics_and_era_checks` of `typecheck`.
mod intrinsics_and_era_checks;
/// Submodule `moves_and_sets` of `typecheck`.
mod moves_and_sets;
/// Submodule `mutations_and_subscripts` of `typecheck`.
mod mutations_and_subscripts;
/// Submodule `relations_and_arith` of `typecheck`.
mod relations_and_arith;

use crate::layout::SolvedDataLayout;
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{DataItemId, Dialect, LevelNumber, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{
    ConstantFoldingMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirConstValue, HirDataItem, HirExpr, HirPlace, HirStorageSection, HirType,
};
use coblang_syntax::ast::{
    AbbrevRhs, BinaryOp, Condition, CorrespondingMode, DataDivision, DataRef, DataRefModifier,
    Expr, NegationMode, RelOp, SubscriptItem, ValueAtom,
};
use std::collections::BTreeSet;

#[cfg(test)]
use self::intrinsics_and_era_checks::check_relation_literal_length;
use self::intrinsics_and_era_checks::const_value_overflow_message;
pub use self::intrinsics_and_era_checks::{
    validate_call_by_value_alphanumeric, validate_corresponding_match_count,
    validate_dangling_linkage_items, validate_divide_by_zero_constant,
    validate_inspect_converting_operands, validate_move_numeric_size_and_sign,
    validate_pow_zero_constant, validate_stmt_constant_mutations,
};
#[cfg(test)]
use self::moves_and_sets::emit_archaic_or_obsolete_fig_to_numeric;
pub use self::moves_and_sets::{
    check_and_resolve_files, validate_arith_category, validate_move_compatibility,
    validate_subscripts_and_refmod, validate_subscripts_and_refmod_with_policy,
};
use self::moves_and_sets::{
    compute_slice_interval, emit_integer_to_alpha_move_warning, ranges_overlap,
    subscripts_provably_equal, try_diagnose_fractional_to_alpha_move, ultimate_storage_owner,
    validate_figurative_move, validate_figurative_special_target, validate_refmod_slice,
};
#[cfg(test)]
use self::mutations_and_subscripts::{
    check_numeric_item_constant_relation, check_single_relation_leaf, eval_static_dec_atom,
    eval_static_dec_const, extract_string_const_bytes, format_scaled_9_to_dec_const,
    is_unsigned_data_expr, parse_dec_const_str,
};
#[cfg(test)]
use self::relations_and_arith::extract_static_int_with_items;
use self::relations_and_arith::resolve_const_decimal_int;
pub use self::relations_and_arith::{
    intrinsic_arity_bounds, validate_condition_diagnostics,
    validate_condition_diagnostics_with_folding, validate_intrinsic_arity, validate_set_action,
};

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

/// Dialect policy governing `MOVE` statements involving `USAGE INDEX` operands.
#[derive(Clone, Copy)]
enum IndexMovePolicy {
    /// Reject `MOVE` to/from `INDEX` items per strict ISO COBOL.
    Forbid,
    /// Permit `MOVE` with `INDEX` items as a dialect extension warning.
    AllowExtension,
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

/// Whether `NumericEdited` is permitted on an arithmetic destination (`GIVING` / `COMPUTE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditedTargetPolicy {
    /// Strict numeric operand/in-place target (`ADD A TO B`).
    StrictNumeric,
    /// `GIVING` / `COMPUTE` target (`Numeric` or `NumericEdited`).
    AllowNumericEdited,
}

/// Controls whether `ADDRESS OF` targets on `SET` are deferred to `m11_pointers` or resolved immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddressOfTargetMode {
    /// Defer `ADDRESS OF` targets to `m11_pointers` (`SET ADDRESS OF item TO ...`).
    DeferToPointerPass,
    /// Resolve all targets immediately (`SET prog-ptr TO ENTRY ...`).
    ResolveImmediately,
}

/// Policy governing whether `INDEX`, `POINTER`, or `NULL` operands are accepted in a `SET` expression.
#[derive(Clone, Copy)]
enum SetHandleOperandPolicy {
    /// Allow `INDEX`, `POINTER`, and `NULL` at the top level of `SET <index> TO <value>`.
    AllowHandles,
    /// Require pure integer operands inside arithmetic subexpressions or `SET ... UP/DOWN BY`.
    IntegerOnly,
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

#[cfg(test)]
use coblang_hir::{
    HirCondition88, HirDecimalSign, HirFigurative, NumericSignSpec, Signedness, TruncationPolicy,
};
#[cfg(test)]
use coblang_syntax::ast::{EnvironmentDivision, FigurativeValue, SetAction, SignCheckKind};

/// Unit tests for `typecheck`.
#[cfg(test)]
mod tests;
