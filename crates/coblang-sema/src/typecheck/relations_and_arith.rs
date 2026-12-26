//! Cohesive `relations_and_arith` submodule for `typecheck`.

use super::intrinsics_and_era_checks::validate_condition_88_ref_capacity;
use super::mutations_and_subscripts::{check_single_relation_leaf, is_unsigned_data_expr};
use super::{
    AddressOfTargetMode, RelationDiagEnv, SetHandleOperandPolicy, extract_static_int_in_scope,
};
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{DataItemId, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{
    ConstantFoldingMode, Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirCondition88, HirConstValue, HirDataItem, HirDecimalSign, HirFigurative,
    HirType,
};
use coblang_syntax::ast::{
    AbbrevRhs, BinaryOp, Condition, DataRef, DataRefModifier, Expr, FigurativeValue, RelOp,
    SetAction, SignCheckKind, SubscriptItem, ValueAtom,
};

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
pub(super) fn validate_set_step_index(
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
pub(super) fn resolve_set_targets_and_rhs(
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
pub(super) fn validate_set_index_to_value(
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
pub(super) fn is_valid_set_index_operand(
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
pub(super) fn indexed_by_upper_bound(index_id: DataItemId, items: &[HirDataItem]) -> Option<u32> {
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
pub(super) fn extract_set_static_int(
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
pub(super) fn is_nullary_intrinsic(name: &str) -> bool {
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
pub(super) fn is_unary_intrinsic(name: &str) -> bool {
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

/// Resolves an unsubscripted, non-refmod [`DataRef`] to a scale-`0` integer level-`78` constant and its source text.
///
/// # Arguments
///
/// * `dref` - Candidate constant [`DataRef`].
/// * `const_env` - Optional `(scope, symtab)` pair.
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn resolve_const_decimal_int<'a>(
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
pub(super) fn validate_abbrev_rhs_diagnostics(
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
pub(super) fn rightmost_explicit_rel_op(rhs: &AbbrevRhs) -> Option<RelOp> {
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
pub(super) fn extract_static_int_with_items(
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
