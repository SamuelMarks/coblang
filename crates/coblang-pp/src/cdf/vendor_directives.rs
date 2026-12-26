//! Cohesive `vendor_directives` submodule for `cdf`.

use super::iso_directives::tokenize_cdf_words;
use super::values_and_expr::parse_external_param_str;
use super::{
    CdfEnv, CdfValue, DQ, DefineOverrideMode, RelKind, ResolvedAtom, SQ, TurnCheckingState,
    TurnDirectiveRecord,
};
use coblang_common::SourceSpan;
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, FeatureDisposition, WarningGroup};
use std::collections::BTreeMap;

/// Checks `env.define_constant_disp` for `>>DEFINE CONSTANT`, returning `false` when unconformable.
///
/// # Arguments
///
/// * `env` - Active [`CdfEnv`].
/// * `span` - Directive [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn check_define_constant_allowed(
    env: &CdfEnv,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    match env.define_constant_disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => true,
        FeatureDisposition::Unconformable | FeatureDisposition::Error => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    ">> DEFINE CONSTANT var does not conform to {}",
                    env.dialect_label
                ),
            ));
            false
        }
        FeatureDisposition::Archaic => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0001Archaic,
                WarningGroup::Obsolete,
                Some(span),
                format!(">> DEFINE CONSTANT var is archaic in {}", env.dialect_label),
            ));
            true
        }
        FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                format!(
                    ">> DEFINE CONSTANT var is obsolete in {}",
                    env.dialect_label
                ),
            ));
            true
        }
        FeatureDisposition::Warning => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from(">> DEFINE CONSTANT var used"),
            ));
            true
        }
    }
}

/// Parses `>>DEFINE [CONSTANT] name [AS] {literal | PARAMETER | OFF} [OVERRIDE]`.
///
/// # Arguments
///
/// * `rest` - Arguments following `>>DEFINE`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - Diagnostic sink.
pub(super) fn handle_define(
    rest: &str,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let words = tokenize_cdf_words(rest);
    let mut pos = 0_usize;
    let has_constant = words
        .get(pos)
        .is_some_and(|w| w.eq_ignore_ascii_case("CONSTANT"));
    if has_constant {
        pos += 1;
    }
    let Some(name) = words.get(pos) else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("missing variable name in `>>DEFINE`"),
        ));
        return;
    };
    pos += 1;
    let has_as = words.get(pos).is_some_and(|w| w.eq_ignore_ascii_case("AS"));
    if has_as {
        pos += 1;
    }
    if has_constant && !has_as && !check_define_constant_allowed(env, span, sink) {
        return;
    }

    let override_mode = if words
        .last()
        .is_some_and(|w| w.eq_ignore_ascii_case("OVERRIDE"))
    {
        DefineOverrideMode::OverrideExisting
    } else {
        DefineOverrideMode::PreserveExisting
    };
    let val_tok = words.get(pos).map(String::as_str);

    if val_tok.is_some_and(|w| w.eq_ignore_ascii_case("PARAMETER")) {
        apply_define_parameter(name, override_mode, env);
        return;
    }

    if val_tok.is_some_and(|w| w.eq_ignore_ascii_case("OFF")) {
        env.set(name, CdfValue::Unset);
        return;
    }

    if env.get(name).is_some() && override_mode == DefineOverrideMode::PreserveExisting {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            format!("duplicate DEFINE directive '{name}'"),
        ));
        return;
    }

    match val_tok {
        None => env.set(name, CdfValue::DefinedUnit),
        Some(w) if w.eq_ignore_ascii_case("OVERRIDE") => env.set(name, CdfValue::DefinedUnit),
        Some(w) => bind_literal_token_to_env(name, w, env),
    }
}

/// Resolves `>>DEFINE <name> [AS] PARAMETER [OVERRIDE]` from CLI `-D` or process environment.
///
/// # Arguments
///
/// * `name` - Target compilation variable identifier.
/// * `override_mode` - Whether `OVERRIDE` was specified.
/// * `env` - Mutable [`CdfEnv`].
pub(super) fn apply_define_parameter(
    name: &str,
    override_mode: DefineOverrideMode,
    env: &mut CdfEnv,
) {
    let up = name.to_ascii_uppercase();
    if env.get(name).is_some()
        && override_mode == DefineOverrideMode::PreserveExisting
        && !env.external_params.contains_key(&up)
    {
        return;
    }
    let resolved = env.external_params.get(&up).cloned().or_else(|| {
        std::env::var(&up)
            .ok()
            .or_else(|| std::env::var(name).ok())
            .map(|v| parse_external_param_str(&v))
    });
    match resolved {
        Some(val) => env.set(name, val),
        None => env.set(name, CdfValue::Unset),
    }
}

/// Binds a literal token (`"text"`, `'text'`, or integer) to `name` in `env`.
///
/// # Arguments
///
/// * `name` - Variable identifier.
/// * `raw_tok` - Quote-preserved literal token.
/// * `env` - Mutable [`CdfEnv`].
pub(super) fn bind_literal_token_to_env(name: &str, raw_tok: &str, env: &mut CdfEnv) {
    let up = name.to_ascii_uppercase();
    env.raw_tokens.insert(up.clone(), String::from(raw_tok));
    let val = raw_tok.parse::<i128>().map_or_else(
        |_| {
            raw_tok
                .strip_prefix(DQ)
                .and_then(|s| s.strip_suffix(DQ))
                .map(|inner| inner.replace(r#""""#, r#"""#))
                .or_else(|| {
                    raw_tok
                        .strip_prefix(SQ)
                        .and_then(|s| s.strip_suffix(SQ))
                        .map(|inner| inner.replace("''", "'"))
                })
                .map_or_else(|| CdfValue::Text(String::from(raw_tok)), CdfValue::Text)
        },
        CdfValue::Integer,
    );
    env.vars.insert(up, val);
}

/// Expands `>>DEFINE` / `$SET CONSTANT` variables across whole identifier tokens outside literals/comments.
///
/// # Arguments
///
/// * `code` - Active source line code slice.
/// * `raw_tokens` - Uppercase variable name -> raw replacement text map.
#[must_use]
pub(super) fn substitute_cdf_vars(code: &str, raw_tokens: &BTreeMap<String, String>) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0_usize;
    while let Some(&b) = bytes.get(i) {
        if b == b'*' && bytes.get(i + 1) == Some(&b'>') {
            out.push_str(code.get(i..).unwrap_or(""));
            break;
        }
        if b == 0x22 || b == 0x27 {
            let quote = b;
            let start = i;
            i += 1;
            while let Some(&cb) = bytes.get(i) {
                i += 1;
                if cb == quote {
                    if bytes.get(i) == Some(&quote) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            out.push_str(code.get(start..i).unwrap_or(""));
            continue;
        }
        if is_cdf_ident_char(b) && !b.is_ascii_digit() {
            let start = i;
            i += 1;
            while let Some(&cb) = bytes.get(i) {
                if is_cdf_ident_char(cb) {
                    i += 1;
                } else {
                    break;
                }
            }
            let word = code.get(start..i).unwrap_or("");
            if let Some(rep) = raw_tokens.get(&word.to_ascii_uppercase()) {
                out.push_str(rep);
            } else {
                out.push_str(word);
            }
            continue;
        }
        let ch = code.get(i..).and_then(|s| s.chars().next()).unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    out
}

/// Returns `true` if `b` may appear inside a COBOL / CDF identifier (`A-Z`, `a-z`, `0-9`, `-`, `_`).
///
/// # Arguments
///
/// * `b` - Candidate ASCII byte.
#[must_use]
pub(super) const fn is_cdf_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// Parses `>>TURN ec-name ... CHECKING {ON [[WITH] LOCATION] | OFF}`.
///
/// # Arguments
///
/// * `rest` - Tokens following `>>TURN`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - Diagnostic sink.
pub(super) fn handle_turn(
    rest: &str,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let words: Vec<&str> = rest
        .split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ';')
        .filter(|s| !s.is_empty())
        .collect();
    let Some(chk_pos) = words
        .iter()
        .position(|w| w.eq_ignore_ascii_case("CHECKING"))
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("expected `CHECKING` in `>>TURN` directive"),
        ));
        return;
    };
    let ec_names: Vec<String> = words
        .get(..chk_pos)
        .unwrap_or(&[])
        .iter()
        .map(|w| w.to_ascii_uppercase())
        .collect();
    let tail = words.get(chk_pos + 1..).unwrap_or(&[]);
    let state = if tail.first().is_some_and(|w| w.eq_ignore_ascii_case("OFF")) {
        TurnCheckingState::Disabled
    } else if tail.iter().any(|w| w.eq_ignore_ascii_case("LOCATION")) {
        TurnCheckingState::EnabledWithLocation
    } else {
        TurnCheckingState::Enabled
    };
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: ec_names,
        state,
        span,
    });
}

/// Evaluates a CDF boolean condition (`OR`, `AND`, `NOT`, `DEFINED(...)`, `[IS] [NOT] DEFINED`, comparisons).
///
/// # Arguments
///
/// * `expr` - Raw boolean expression string.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
#[must_use]
pub(super) fn eval_cdf_bool_expr(
    expr: &str,
    span: SourceSpan,
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("empty conditional expression in CDF directive"),
        ));
        return false;
    }

    if let Some((lhs, rhs)) = split_top_kw(trimmed, " OR ") {
        return eval_cdf_bool_expr(lhs, span, env, sink)
            || eval_cdf_bool_expr(rhs, span, env, sink);
    }
    if let Some((lhs, rhs)) = split_top_kw(trimmed, " AND ") {
        return eval_cdf_bool_expr(lhs, span, env, sink)
            && eval_cdf_bool_expr(rhs, span, env, sink);
    }

    let upper = trimmed.to_ascii_uppercase();
    if let Some(inner) = upper.strip_prefix("NOT ") {
        let orig_inner = trimmed.get(4..).unwrap_or(inner);
        return !eval_cdf_bool_expr(orig_inner, span, env, sink);
    }
    if let Some(def_arg) = upper
        .strip_prefix("DEFINED(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return env.get(def_arg.trim()).is_some();
    }
    if let Some(var) = upper
        .strip_suffix(" IS NOT DEFINED")
        .or_else(|| upper.strip_suffix(" NOT DEFINED"))
        .or_else(|| upper.strip_suffix(" IS NOT SET"))
        .or_else(|| upper.strip_suffix(" NOT SET"))
    {
        return env.get(var.trim()).is_none();
    }
    if let Some(var) = upper
        .strip_suffix(" IS DEFINED")
        .or_else(|| upper.strip_suffix(" DEFINED"))
        .or_else(|| upper.strip_suffix(" IS SET"))
        .or_else(|| upper.strip_suffix(" SET"))
    {
        return env.get(var.trim()).is_some();
    }
    if let Some(var) = upper.strip_prefix("DEFINED ") {
        return env.get(var.trim()).is_some();
    }

    eval_cdf_comparison(trimmed, span, env, sink)
}

/// Splits `s` on case-insensitive `kw_upper` outside quotes.
///
/// # Arguments
///
/// * `s` - Input expression.
/// * `kw_upper` - Uppercase keyword with surrounding spaces (`" OR "` / `" AND "`).
#[must_use]
pub(super) fn split_top_kw<'a>(s: &'a str, kw_upper: &str) -> Option<(&'a str, &'a str)> {
    let mut in_quote: Option<char> = None;
    let kw_len = kw_upper.len();
    for (idx, ch) in s.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
        } else if ch == DQ || ch == SQ {
            in_quote = Some(ch);
        } else if s
            .get(idx..idx + kw_len)
            .is_some_and(|sub| sub.eq_ignore_ascii_case(kw_upper))
        {
            let lhs = s.get(..idx).unwrap_or("");
            let rhs = s.get(idx + kw_len..).unwrap_or("");
            return Some((lhs, rhs));
        }
    }
    None
}

/// Splits `expr` on the first relational symbol (`<>`, `!=`, `<=`, `>=`, `=`, `<`, `>`) outside quotes.
///
/// # Arguments
///
/// * `expr` - Candidate comparison expression.
#[must_use]
pub(super) fn split_relational_expr(expr: &str) -> Option<(&str, RelKind, &str)> {
    let mut in_quote: Option<char> = None;
    let bytes = expr.as_bytes();
    for (idx, ch) in expr.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        if ch == DQ || ch == SQ {
            in_quote = Some(ch);
            continue;
        }
        let next = bytes.get(idx + 1).copied();
        let matched = match (ch, next) {
            ('<', Some(b'>')) | ('!', Some(b'=')) => Some((2, RelKind::Ne)),
            ('<', Some(b'=')) => Some((2, RelKind::Le)),
            ('>', Some(b'=')) => Some((2, RelKind::Ge)),
            ('=', _) => Some((1, RelKind::Eq)),
            ('<', _) => Some((1, RelKind::Lt)),
            ('>', _) => Some((1, RelKind::Gt)),
            _ => None,
        };
        if let Some((op_len, kind)) = matched {
            return Some((
                expr.get(..idx).unwrap_or(""),
                kind,
                expr.get(idx + op_len..).unwrap_or(""),
            ));
        }
    }
    None
}

/// Evaluates relational comparisons (`<>`, `!=`, `<=`, `>=`, `=`, `<`, `>`, word operators) or truthy atoms.
///
/// # Arguments
///
/// * `expr` - Atomic comparison string.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Active [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
#[must_use]
pub(super) fn eval_cdf_comparison(
    expr: &str,
    span: SourceSpan,
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) -> bool {
    if let Some((l_raw, pred, r_raw)) =
        split_relational_expr(expr).or_else(|| split_word_relational_expr(expr))
    {
        let lv = resolve_atom_text_or_int(l_raw.trim(), env);
        let rv = resolve_atom_text_or_int(r_raw.trim(), env);
        return compare_atoms(&lv, &rv, pred);
    }

    let t = expr.trim();
    if t.eq_ignore_ascii_case("TRUE") {
        return true;
    }
    if t.eq_ignore_ascii_case("FALSE") {
        return false;
    }
    if t.parse::<i128>().is_ok()
        || t.contains(" + ")
        || t.contains(" - ")
        || t.contains(" * ")
        || t.contains(" / ")
    {
        return eval_cdf_int_atom(t, env) != 0;
    }
    if let Some(val) = env.vars.get(&t.to_ascii_uppercase()) {
        return match val {
            CdfValue::Integer(n) => *n != 0,
            CdfValue::DefinedUnit | CdfValue::Text(_) => true,
            CdfValue::Unset => false,
        };
    }

    sink.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(span),
        String::from("invalid IF directive"),
    ));
    false
}

/// Splits COBOL word relational operators (`IS NOT EQUAL TO`, `IS GREATER THAN`, etc.) in CDF `>>IF`.
///
/// # Arguments
///
/// * `expr` - Candidate CDF comparison string.
#[must_use]
pub(super) fn split_word_relational_expr(expr: &str) -> Option<(&str, RelKind, &str)> {
    for (pat, kind) in [
        (" IS NOT GREATER THAN OR EQUAL TO ", RelKind::Lt),
        (" NOT GREATER THAN OR EQUAL TO ", RelKind::Lt),
        (" IS NOT LESS THAN OR EQUAL TO ", RelKind::Gt),
        (" NOT LESS THAN OR EQUAL TO ", RelKind::Gt),
        (" IS GREATER THAN OR EQUAL TO ", RelKind::Ge),
        (" GREATER THAN OR EQUAL TO ", RelKind::Ge),
        (" IS LESS THAN OR EQUAL TO ", RelKind::Le),
        (" LESS THAN OR EQUAL TO ", RelKind::Le),
        (" IS NOT GREATER THAN ", RelKind::Le),
        (" NOT GREATER THAN ", RelKind::Le),
        (" IS NOT LESS THAN ", RelKind::Ge),
        (" NOT LESS THAN ", RelKind::Ge),
        (" IS NOT EQUAL TO ", RelKind::Ne),
        (" NOT EQUAL TO ", RelKind::Ne),
        (" IS NOT EQUAL ", RelKind::Ne),
        (" NOT EQUAL ", RelKind::Ne),
        (" IS GREATER THAN ", RelKind::Gt),
        (" GREATER THAN ", RelKind::Gt),
        (" IS LESS THAN ", RelKind::Lt),
        (" LESS THAN ", RelKind::Lt),
        (" IS EQUAL TO ", RelKind::Eq),
        (" EQUAL TO ", RelKind::Eq),
        (" IS EQUALS ", RelKind::Eq),
        (" EQUALS ", RelKind::Eq),
        (" IS EQUAL ", RelKind::Eq),
        (" EQUAL ", RelKind::Eq),
    ] {
        if let Some((lhs, rhs)) = split_top_kw(expr, pat) {
            return Some((lhs, kind, rhs));
        }
    }
    None
}

/// Evaluates an arithmetic CDF expression (`+`, `-`, `*`, `/`) or variable/integer atom.
///
/// # Arguments
///
/// * `raw` - Expression text.
/// * `env` - Active [`CdfEnv`].
#[must_use]
pub(super) fn eval_cdf_int_atom(raw: &str, env: &CdfEnv) -> i128 {
    let t = raw.trim();
    if let Some((a, b)) = t.rsplit_once(" + ") {
        return eval_cdf_int_atom(a, env).saturating_add(eval_cdf_int_atom(b, env));
    }
    if let Some((a, b)) = t.rsplit_once(" - ") {
        return eval_cdf_int_atom(a, env).saturating_sub(eval_cdf_int_atom(b, env));
    }
    if let Some((a, b)) = t.rsplit_once(" * ") {
        return eval_cdf_int_atom(a, env).saturating_mul(eval_cdf_int_atom(b, env));
    }
    if let Some((a, b)) = t.rsplit_once(" / ") {
        let denom = eval_cdf_int_atom(b, env);
        return if denom == 0 {
            0
        } else {
            eval_cdf_int_atom(a, env) / denom
        };
    }
    if t.eq_ignore_ascii_case("TRUE") {
        return 1;
    }
    if t.eq_ignore_ascii_case("FALSE") {
        return 0;
    }
    if let Ok(n) = t.parse::<i128>() {
        return n;
    }
    match env.vars.get(&t.to_ascii_uppercase()) {
        Some(CdfValue::Integer(n)) => *n,
        Some(CdfValue::DefinedUnit | CdfValue::Text(_)) => 1,
        Some(CdfValue::Unset) | None => 0,
    }
}

/// Resolves an operand into either [`ResolvedAtom::Int`] or [`ResolvedAtom::Str`].
///
/// # Arguments
///
/// * `raw` - Operand text.
/// * `env` - Active [`CdfEnv`].
#[must_use]
pub(super) fn resolve_atom_text_or_int(raw: &str, env: &CdfEnv) -> ResolvedAtom {
    if let Some(lit) = raw.strip_prefix(DQ).and_then(|s| s.strip_suffix(DQ)) {
        return ResolvedAtom::Str(lit.replace(r#""""#, r#"""#));
    }
    if let Some(lit) = raw.strip_prefix(SQ).and_then(|s| s.strip_suffix(SQ)) {
        return ResolvedAtom::Str(lit.replace("''", "'"));
    }
    if let Some(CdfValue::Text(s)) = env.get(raw) {
        return ResolvedAtom::Str(s.clone());
    }
    ResolvedAtom::Int(eval_cdf_int_atom(raw, env))
}

/// Applies `pred` between two [`ResolvedAtom`] operands.
///
/// # Arguments
///
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
/// * `pred` - Relational predicate.
#[must_use]
pub(super) fn compare_atoms(lhs: &ResolvedAtom, rhs: &ResolvedAtom, pred: RelKind) -> bool {
    if let (ResolvedAtom::Str(a), ResolvedAtom::Str(b)) = (lhs, rhs) {
        return match pred {
            RelKind::Eq => a == b,
            RelKind::Ne => a != b,
            RelKind::Lt => a < b,
            RelKind::Le => a <= b,
            RelKind::Gt => a > b,
            RelKind::Ge => a >= b,
        };
    }
    let a = match lhs {
        ResolvedAtom::Int(n) => *n,
        ResolvedAtom::Str(_) => 0,
    };
    let b = match rhs {
        ResolvedAtom::Int(n) => *n,
        ResolvedAtom::Str(_) => 0,
    };
    match pred {
        RelKind::Eq => a == b,
        RelKind::Ne => a != b,
        RelKind::Lt => a < b,
        RelKind::Le => a <= b,
        RelKind::Gt => a > b,
        RelKind::Ge => a >= b,
    }
}
