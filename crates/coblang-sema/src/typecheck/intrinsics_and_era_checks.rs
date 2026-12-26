//! Cohesive `intrinsics_and_era_checks` submodule for `typecheck`.

use super::mutations_and_subscripts::is_zero_constant_expr;
use super::{
    RelationDiagEnv, extract_static_int_in_scope, validate_referenced_dangling_linkage_items,
};
use crate::layout::SolvedDataLayout;
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{DataItemId, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{
    ConstantFoldingMode, Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, HirCondition88, HirConstValue, HirDataItem, HirDecimalSign, HirExpr, HirType,
    NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{DataRef, Expr, RelOp, SetAction, ValueAtom};
use std::collections::BTreeSet;

/// Extracts literal bytes when comparing a character/group item (or reference-modified slice) against a literal (`syn_misc/0003`).
///
/// # Arguments
///
/// * `expr` - Candidate literal [`Expr`].
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn extract_alpha_cmp_lit_bytes(
    expr: &Expr,
    interner: &SymbolInterner,
) -> Option<Vec<u8>> {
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
pub(super) fn check_relation_literal_length(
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
pub(super) fn validate_condition_88_ref_capacity(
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

/// Returns a truncation message when `val` cannot match any value stored in `ty` due to byte-length or digit-count overflow.
///
/// # Arguments
///
/// * `val` - Candidate [`HirConstValue`].
/// * `ty` - Parent conditional variable [`HirType`].
/// * `parent_lbl` - Display name of the parent conditional variable.
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn const_value_overflow_message(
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
pub(super) fn extract_decimal_literal_parts(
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
pub(super) fn check_negative_literal_to_unsigned(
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
pub(super) fn numeric_integer_digit_capacity(ty: &HirType) -> Option<i16> {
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
pub(super) fn dst_ty_exceeds_sig_digits(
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
pub(super) fn exceeds_full_binary_range(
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
pub(super) fn collect_stmt_mutated_drefs<'a>(
    stmt: &'a coblang_syntax::ast::Stmt,
    out: &mut Vec<&'a DataRef>,
) {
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
pub(super) fn collect_stmt_mutated_drefs_flow_io<'a>(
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
