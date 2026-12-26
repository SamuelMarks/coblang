//! Cohesive `mutations_and_subscripts` submodule for `typecheck`.

use super::intrinsics_and_era_checks::check_relation_literal_length;
use super::relations_and_arith::extract_static_int_with_items;
use super::{
    NumericRelationItemSpec, RelationDiagEnv, StaticDecConst, resolve_ast_expr_strong_type,
    validate_strong_typedef_pair,
};
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{ScopeId, SourceSpan};
use coblang_diag::{
    ConstantFoldingMode, Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    HirConstValue, HirDataItem, HirDecimalSign, HirFigurative, HirType, NumericSignSpec,
    Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{BinaryOp, Expr, FigurativeValue, NegationMode, RelOp, ValueAtom};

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
pub(super) fn check_single_relation_leaf(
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
pub(super) const fn effective_rel_op(op: RelOp, negated: NegationMode) -> RelOp {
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
pub(super) const fn flip_rel_op_sides(op: RelOp) -> RelOp {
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
pub(super) fn extract_string_const_bytes(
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
pub(super) const fn format_cobol_rel_op(op: RelOp, negated: NegationMode) -> &'static str {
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
pub(super) const fn eval_ord_rel_op(
    ord: core::cmp::Ordering,
    op: RelOp,
    negated: NegationMode,
) -> bool {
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
pub(super) fn cmp_cobol_space_padded(lhs: &[u8], rhs: &[u8]) -> core::cmp::Ordering {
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
pub(super) fn eval_static_dec_const(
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
pub(super) fn eval_static_dec_atom(
    atom: &ValueAtom,
    interner: &SymbolInterner,
) -> Option<StaticDecConst> {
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
pub(super) fn format_scaled_9_to_dec_const(val_9: i128) -> Option<StaticDecConst> {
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
pub(super) fn parse_dec_const_str(raw: &str) -> Option<StaticDecConst> {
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
pub(super) fn check_numeric_item_constant_relation(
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
pub(super) fn try_emit_unsigned_constant_relation_diag(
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
pub(super) fn emit_numeric_capacity_relation_diags(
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
pub(super) fn format_max_pic_bound(int_digits: usize, frac_digits: usize) -> String {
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
pub(super) fn is_zero_constant_expr(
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
pub(super) fn is_unsigned_data_expr(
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
pub(super) fn check_unsigned_zero_relation(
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
    } else {
        lhs_zero_rhs_uns
            && matches!(
                (op, negated),
                (
                    RelOp::Gt | RelOp::Le,
                    NegationMode::Positive | NegationMode::Negated
                )
            )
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
