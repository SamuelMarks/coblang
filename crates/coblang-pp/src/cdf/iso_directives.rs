//! Cohesive `iso_directives` submodule for `cdf`.

use super::vendor_directives::{
    bind_literal_token_to_env, eval_cdf_bool_expr, eval_cdf_int_atom, handle_define, handle_turn,
};
use super::{
    BranchActivity, BranchMatchState, CdfEnv, CondFrame, DQ, DpcInDataRecord, LeapSecondMode,
    PropagateMode, SQ, TurnCheckingState, TurnDirectiveRecord,
};
use coblang_common::SourceSpan;
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, DpcInDataMode, WarningGroup};

/// Parses an optional level argument following `$SET SSRANGE` and records the corresponding `>>TURN` masks.
///
/// # Arguments
///
/// * `tokens` - Uppercase `$SET` option tokens.
/// * `idx` - Mutable cursor into `tokens` (advanced when a level argument is consumed).
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn apply_dollar_set_ssrange(
    tokens: &[String],
    idx: &mut usize,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let mut mode = coblang_common::SsrangeMode::Level2;
    if let Some(arg_tok) = tokens.get(*idx + 1).map(String::as_str)
        && !is_known_dollar_set_keyword(arg_tok)
    {
        if let Some(parsed_mode) = coblang_common::SsrangeMode::parse_directive_option(arg_tok) {
            mode = parsed_mode;
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                format!("invalid SSRANGE directive option `{arg_tok}`"),
            ));
        }
        *idx += 1;
    }
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: vec![String::from("EC-BOUND-FATAL")],
        state: TurnCheckingState::EnabledWithLocation,
        span,
    });
    let (zero_state, grp_state) = match mode {
        coblang_common::SsrangeMode::Level1 => {
            (TurnCheckingState::Disabled, TurnCheckingState::Enabled)
        }
        coblang_common::SsrangeMode::Level3 => {
            (TurnCheckingState::Enabled, TurnCheckingState::Disabled)
        }
        coblang_common::SsrangeMode::Off | coblang_common::SsrangeMode::Level2 => {
            (TurnCheckingState::Disabled, TurnCheckingState::Disabled)
        }
    };
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: vec![String::from("SSRANGE-ZERO-LENGTH")],
        state: zero_state,
        span,
    });
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: vec![String::from("SSRANGE-GROUP-BOUNDS")],
        state: grp_state,
        span,
    });
}

/// Processes `$SET ...` options (`CONSTANT`, `SSRANGE`, `BOUND`, `DPC-IN-DATA`, `ODOSLIDE`).
///
/// # Arguments
///
/// * `rest` - Arguments following `$SET`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn handle_dollar_set_options(
    rest: &str,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let words = tokenize_cdf_words(rest);
    if words
        .first()
        .is_some_and(|w| w.eq_ignore_ascii_case("CONSTANT"))
    {
        handle_set_constant(words.get(1..).unwrap_or(&[]), span, env, sink);
        return;
    }

    let tokens: Vec<String> = rest
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | '=' | '(' | ')' | DQ | SQ))
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    let mut idx = 0;
    while let Some(tok) = tokens.get(idx).map(String::as_str) {
        match tok {
            "SSRANGE" => apply_dollar_set_ssrange(&tokens, &mut idx, span, env, sink),
            "BOUND" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("EC-BOUND-FATAL")],
                state: TurnCheckingState::EnabledWithLocation,
                span,
            }),
            "NOBOUND" | "NO-BOUND" | "NOSSRANGE" | "NO-SSRANGE" => {
                _ = coblang_common::SsrangeMode::Off;
                env.turn_records.push(TurnDirectiveRecord {
                    exception_names: vec![
                        String::from("EC-BOUND-FATAL"),
                        String::from("SSRANGE-GROUP-BOUNDS"),
                    ],
                    state: TurnCheckingState::Disabled,
                    span,
                });
            }
            "DPC-IN-DATA" => {
                if let Some(val_tok) = tokens.get(idx + 1)
                    && let Some(mode) = DpcInDataMode::parse_token(val_tok)
                {
                    env.dpc_in_data_records.push(DpcInDataRecord { mode, span });
                    idx += 1;
                }
            }
            "NO-DPC-IN-DATA" | "NODPC-IN-DATA" => {
                env.dpc_in_data_records.push(DpcInDataRecord {
                    mode: DpcInDataMode::None,
                    span,
                });
            }
            "ODOSLIDE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("ODOSLIDE")],
                state: TurnCheckingState::Enabled,
                span,
            }),
            "NOODOSLIDE" | "NO-ODOSLIDE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("ODOSLIDE")],
                state: TurnCheckingState::Disabled,
                span,
            }),
            "TRACE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("COB-TRACE")],
                state: TurnCheckingState::Enabled,
                span,
            }),
            "NOTRACE" | "NO-TRACE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("COB-TRACE")],
                state: TurnCheckingState::Disabled,
                span,
            }),
            _ => {}
        }
        idx += 1;
    }
}

/// Binds `$SET CONSTANT name [AS] literal` or `>>SET CONSTANT name [AS] literal` if not already set.
///
/// # Arguments
///
/// * `tail` - Quote-preserving tokens following `CONSTANT`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn handle_set_constant(
    tail: &[String],
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let Some(name) = tail.first() else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("missing constant name in `SET CONSTANT` directive"),
        ));
        return;
    };
    let mut pos = 1_usize;
    if tail
        .get(pos)
        .is_some_and(|w| w.eq_ignore_ascii_case("AS") || w == "=")
    {
        pos += 1;
    }
    let Some(val_tok) = tail.get(pos) else {
        return;
    };
    if env.get(name).is_some() {
        return;
    }
    bind_literal_token_to_env(name, val_tok, env);
}

/// Checks whether `tok` is a standalone `$SET` keyword rather than an argument to `SSRANGE`.
///
/// # Arguments
///
/// * `tok` - Uppercased `$SET` token.
#[must_use]
pub(super) fn is_known_dollar_set_keyword(tok: &str) -> bool {
    matches!(
        tok,
        "BOUND"
            | "NOBOUND"
            | "NO-BOUND"
            | "SSRANGE"
            | "NOSSRANGE"
            | "NO-SSRANGE"
            | "DPC-IN-DATA"
            | "NO-DPC-IN-DATA"
            | "NODPC-IN-DATA"
            | "ODOSLIDE"
            | "SOURCEFORMAT"
    )
}

/// Splits a CDF directive tail into tokens while keeping quoted literals (`"..."` / `'...'`) intact.
///
/// # Arguments
///
/// * `input` - Raw directive argument text.
#[must_use]
pub(super) fn tokenize_cdf_words(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut i = 0_usize;
    while let Some(&(start_b, ch)) = chars.get(i) {
        if ch.is_whitespace() || ch == '(' || ch == ')' {
            i += 1;
            continue;
        }
        if ch == DQ || ch == SQ {
            let quote = ch;
            i += 1;
            while let Some(&(_, c)) = chars.get(i) {
                i += 1;
                if c == quote {
                    if chars.get(i).is_some_and(|p| p.1 == quote) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            let end_b = chars.get(i).map_or(input.len(), |p| p.0);
            tokens.push(String::from(input.get(start_b..end_b).unwrap_or("")));
            continue;
        }
        i += 1;
        while let Some(&(_, c)) = chars.get(i) {
            if c.is_whitespace() || c == '(' || c == ')' || c == DQ || c == SQ {
                break;
            }
            i += 1;
        }
        let end_b = chars.get(i).map_or(input.len(), |p| p.0);
        tokens.push(String::from(input.get(start_b..end_b).unwrap_or("")));
    }
    tokens
}

/// Dispatches a `>>...` CDF directive line.
///
/// # Arguments
///
/// * `body` - Text immediately following `>>`.
/// * `span` - Directive [`SourceSpan`].
/// * `active` - Current [`BranchActivity`].
/// * `stack` - Conditional nesting stack.
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - Diagnostic sink.
pub(super) fn handle_chevron_directive(
    body: &str,
    span: SourceSpan,
    active: BranchActivity,
    stack: &mut Vec<CondFrame>,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let had_lead_space = body.starts_with(char::is_whitespace);
    let clean_body = body.trim();
    let mut parts = clean_body.splitn(2, char::is_whitespace);
    let raw_kw = parts.next().unwrap_or("");
    let kw = raw_kw.to_ascii_uppercase();
    let rest = parts.next().unwrap_or("").trim().trim_end_matches('.');

    match kw.as_str() {
        "IF" => handle_if(rest, span, active, stack, env, sink),
        "ELIF" | "ELSE-IF" => handle_elif(rest, span, stack, env, sink),
        "ELSE" => handle_else(span, stack, sink),
        "END-IF" => {
            if !matches!(stack.pop(), Some(CondFrame::If { .. })) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    String::from("unmatched `>>END-IF` directive"),
                ));
            }
        }
        "EVALUATE" => handle_evaluate(rest, active, stack, env),
        "WHEN" => handle_when(rest, span, stack, env, sink),
        "END-EVALUATE" => {
            if !matches!(stack.pop(), Some(CondFrame::Evaluate { .. })) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    String::from("unmatched `>>END-EVALUATE` directive"),
                ));
            }
        }
        _ if active == BranchActivity::Inactive => {}
        _ => handle_active_chevron_directive((&kw, raw_kw, had_lead_space), rest, span, env, sink),
    }
}

/// Executes non-branching `>>...` directives inside an active conditional branch.
///
/// # Arguments
///
/// * `kw_info` - `(uppercase_kw, raw_kw, had_leading_space)` tuple following `>>`.
/// * `rest` - Directive tail text with trailing `.` stripped.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn handle_active_chevron_directive(
    kw_info: (&str, &str, bool),
    rest: &str,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let (kw, raw_kw, had_lead_space) = kw_info;
    match kw {
        "DEFINE" => handle_define(rest, span, env, sink),
        "SET" => handle_dollar_set_options(rest, span, env, sink),
        "TURN" => handle_turn(rest, span, env, sink),
        "PUSH" => env.saved_stack.push((
            env.vars.clone(),
            env.raw_tokens.clone(),
            env.leap_second,
            env.propagate,
        )),
        "POP" => {
            if let Some((prev_vars, prev_raw, prev_leap, prev_prop)) = env.saved_stack.pop() {
                env.vars = prev_vars;
                env.raw_tokens = prev_raw;
                env.leap_second = prev_leap;
                env.propagate = prev_prop;
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    String::from("`>>POP` with empty `>>PUSH` stack"),
                ));
            }
        }
        "LEAP-SECOND" => {
            if let Some(enabled) = parse_iso_on_off_arg("LEAP-SECOND", rest, span, sink) {
                env.leap_second = if enabled {
                    LeapSecondMode::On
                } else {
                    LeapSecondMode::Off
                };
            }
        }
        "PROPAGATE" => {
            if let Some(enabled) = parse_iso_on_off_arg("PROPAGATE", rest, span, sink) {
                env.propagate = if enabled {
                    PropagateMode::On
                } else {
                    PropagateMode::Off
                };
            }
        }
        "DISPLAY" => env
            .display_messages
            .push(String::from(rest.trim_matches(DQ).trim_matches(SQ))),
        "REF-MOD-ZERO-LENGTH" => {
            let state = if rest.trim().eq_ignore_ascii_case("OFF") {
                TurnCheckingState::Disabled
            } else {
                TurnCheckingState::Enabled
            };
            env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("REF-MOD-ZERO-LENGTH")],
                state,
                span,
            });
        }
        "IMP" => handle_imp_directive(rest, span, sink),
        "CALL-CONVENTION" | "PAGE" | "LISTING" | "COBOL-WORDS" => {}
        other => {
            if env.dialect_label == "GnuCOBOL" || raw_kw.starts_with('>') {
                let shown = if had_lead_space {
                    format!(">> {raw_kw}")
                } else {
                    format!(">>{raw_kw}")
                };
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(span),
                    format!("ignoring invalid directive: '{shown}'"),
                ));
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    format!("unknown compiler directive `>>{other}`"),
                ));
            }
        }
    }
}

/// Parses the optional `[ON | OFF]` operand of an ISO `>>LEAP-SECOND` or `>>PROPAGATE` directive.
///
/// # Arguments
///
/// * `directive` - Canonical directive keyword (`"LEAP-SECOND"` or `"PROPAGATE"`).
/// * `rest` - Trimmed directive tail text.
/// * `span` - Directive [`SourceSpan`].
/// * `sink` - Mutable [`DiagnosticSink`].
pub(super) fn parse_iso_on_off_arg(
    directive: &str,
    rest: &str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> Option<bool> {
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("ON") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("OFF") {
        Some(false)
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            format!("invalid `>>{directive}` argument `{trimmed}`; expected `ON` or `OFF`"),
        ));
        None
    }
}

/// Validates `>>IMP ...` directives (including `>>IMP INCLUDE "file.h"` / `<file.h>`).
///
/// # Arguments
///
/// * `rest` - Arguments following `>>IMP`.
/// * `span` - Directive [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn handle_imp_directive(rest: &str, span: SourceSpan, sink: &mut DiagnosticSink) {
    let words = tokenize_cdf_words(rest);
    if words
        .first()
        .is_some_and(|w| w.eq_ignore_ascii_case("INCLUDE"))
        && words.get(1).is_none()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("invalid IMP INCLUDE directive"),
        ));
    }
}

/// Pushes a new `>>IF` frame onto `stack`.
///
/// # Arguments
///
/// * `expr` - Conditional expression text.
/// * `span` - Directive [`SourceSpan`].
/// * `parent_active` - Enclosing [`BranchActivity`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
pub(super) fn handle_if(
    expr: &str,
    span: SourceSpan,
    parent_active: BranchActivity,
    stack: &mut Vec<CondFrame>,
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) {
    if parent_active == BranchActivity::Inactive {
        stack.push(CondFrame::If {
            parent_active: BranchActivity::Inactive,
            matched_any: BranchMatchState::Matched,
            current_active: BranchActivity::Inactive,
        });
        return;
    }
    let cond = eval_cdf_bool_expr(expr, span, env, sink);
    stack.push(CondFrame::If {
        parent_active: BranchActivity::Active,
        matched_any: if cond {
            BranchMatchState::Matched
        } else {
            BranchMatchState::Unmatched
        },
        current_active: if cond {
            BranchActivity::Active
        } else {
            BranchActivity::Inactive
        },
    });
}

/// Updates the top `>>IF` frame for `>>ELIF`.
///
/// # Arguments
///
/// * `expr` - Conditional expression text.
/// * `span` - Directive [`SourceSpan`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
pub(super) fn handle_elif(
    expr: &str,
    span: SourceSpan,
    stack: &mut [CondFrame],
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let Some(CondFrame::If {
        parent_active,
        matched_any,
        current_active,
    }) = stack.last_mut()
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("`>>ELIF` outside of `>>IF` block"),
        ));
        return;
    };
    if *parent_active == BranchActivity::Inactive || *matched_any == BranchMatchState::Matched {
        *current_active = BranchActivity::Inactive;
        return;
    }
    if eval_cdf_bool_expr(expr, span, env, sink) {
        *matched_any = BranchMatchState::Matched;
        *current_active = BranchActivity::Active;
    } else {
        *current_active = BranchActivity::Inactive;
    }
}

/// Updates the top `>>IF` frame for `>>ELSE`.
///
/// # Arguments
///
/// * `span` - Directive [`SourceSpan`].
/// * `stack` - Conditional stack.
/// * `sink` - Diagnostic sink.
pub(super) fn handle_else(span: SourceSpan, stack: &mut [CondFrame], sink: &mut DiagnosticSink) {
    let Some(CondFrame::If {
        parent_active,
        matched_any,
        current_active,
    }) = stack.last_mut()
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("`>>ELSE` outside of `>>IF` block"),
        ));
        return;
    };
    if *parent_active == BranchActivity::Active && *matched_any == BranchMatchState::Unmatched {
        *matched_any = BranchMatchState::Matched;
        *current_active = BranchActivity::Active;
    } else {
        *current_active = BranchActivity::Inactive;
    }
}

/// Pushes a new `>>EVALUATE` frame onto `stack`.
///
/// # Arguments
///
/// * `rest` - Subject expression (`TRUE` or integer/variable).
/// * `parent_active` - Enclosing [`BranchActivity`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
pub(super) fn handle_evaluate(
    rest: &str,
    parent_active: BranchActivity,
    stack: &mut Vec<CondFrame>,
    env: &CdfEnv,
) {
    let subj = if rest.eq_ignore_ascii_case("TRUE") {
        1
    } else {
        eval_cdf_int_atom(rest, env)
    };
    stack.push(CondFrame::Evaluate {
        parent_active,
        subject: subj,
        matched_any: BranchMatchState::Unmatched,
        current_active: BranchActivity::Inactive,
    });
}

/// Updates the top `>>EVALUATE` frame for `>>WHEN`.
///
/// # Arguments
///
/// * `rest` - `OTHER` or condition/value expression.
/// * `span` - Directive [`SourceSpan`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
pub(super) fn handle_when(
    rest: &str,
    span: SourceSpan,
    stack: &mut [CondFrame],
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let Some(CondFrame::Evaluate {
        parent_active,
        subject,
        matched_any,
        current_active,
    }) = stack.last_mut()
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("`>>WHEN` outside of `>>EVALUATE` block"),
        ));
        return;
    };
    if *parent_active == BranchActivity::Inactive || *matched_any == BranchMatchState::Matched {
        *current_active = BranchActivity::Inactive;
        return;
    }
    let matches = if rest.eq_ignore_ascii_case("OTHER") {
        true
    } else {
        eval_cdf_int_atom(rest, env) == *subject
    };
    if matches {
        *matched_any = BranchMatchState::Matched;
        *current_active = BranchActivity::Active;
    } else {
        *current_active = BranchActivity::Inactive;
    }
}
