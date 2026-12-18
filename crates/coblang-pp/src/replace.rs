//! Phase-2 `REPLACE`, `REPLACE ALSO`, and `REPLACE [LAST] OFF` statement processor.

use coblang_common::{CoblangError, FileId, ResourceLimitKind, Result};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, ExpansionKind, PartialReplaceLiteralMode, SourceMap,
};

use crate::PreprocessLimits;
use crate::pseudo_text::{
    PpToken, PpTokenKind, ReplacementRule, apply_replacement_rules, parse_replacing_clauses_checked,
};

/// Executes Phase-2 `REPLACE` text-manipulation statements across `tokens` after `COPY` expansion.
///
/// # Arguments
///
/// * `tokens` - `COPY`-expanded [`PpToken`] stream.
/// * `source_map` - Mutable [`SourceMap`] recording [`ExpansionKind::ReplaceStatement`] frames.
/// * `sink` - Mutable [`DiagnosticSink`] receiving malformed `REPLACE` diagnostics.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `SourceMap` or [`PreprocessLimits`] capacity is exceeded.
pub fn apply_replace_statements(
    tokens: &[PpToken],
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
) -> Result<Vec<PpToken>> {
    apply_replace_statements_with_limit(
        tokens,
        PreprocessLimits::default().max_expanded_tokens,
        source_map,
        sink,
    )
}

/// Executes Phase-2 `REPLACE` statements enforcing an explicit `max_expanded_tokens` budget.
///
/// # Arguments
///
/// * `tokens` - `COPY`-expanded [`PpToken`] stream.
/// * `max_expanded_tokens` - Maximum permitted substituted [`PpToken`] count.
/// * `source_map` - Mutable [`SourceMap`] recording [`ExpansionKind::ReplaceStatement`] frames.
/// * `sink` - Mutable [`DiagnosticSink`] receiving malformed `REPLACE` diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::ResourceLimitExceeded`] if substituted output exceeds `max_expanded_tokens`.
pub fn apply_replace_statements_with_limit(
    tokens: &[PpToken],
    max_expanded_tokens: usize,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
) -> Result<Vec<PpToken>> {
    apply_replace_statements_with_mode(
        tokens,
        max_expanded_tokens,
        PartialReplaceLiteralMode::SkipSameLength,
        source_map,
        sink,
    )
}

/// Emits [`DiagnosticCode::E0009DialectUnconformable`] for every Phase-2 `REPLACE` statement when
/// `"replace-statement"` is `Unconformable` in `dialect_cfg` (`COBOL-60` through `COBOL-74`).
///
/// # Arguments
///
/// * `tokens` - Post-`COPY` [`PpToken`] slice.
/// * `dialect_cfg` - Active [`coblang_diag::DialectConfig`].
/// * `sink` - Mutable [`DiagnosticSink`].
pub fn check_replace_era_conformance(
    tokens: &[PpToken],
    dialect_cfg: &coblang_diag::DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if dialect_cfg
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::ReplaceStatement)
        .copied()
        != Some(coblang_diag::FeatureDisposition::Unconformable)
    {
        return;
    }
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.kind == PpTokenKind::Word
            && tok.text.eq_ignore_ascii_case("REPLACE")
            && !is_unit_name_replace(tokens, idx)
        {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(tok.span),
                format!(
                    "REPLACE statement does not conform to {}",
                    dialect_cfg.base_dialect.display_label()
                ),
            ));
        }
    }
}

/// Executes Phase-2 `REPLACE` statements with explicit `max_expanded_tokens` and `lit_mode`.
///
/// # Arguments
///
/// * `tokens` - `COPY`-expanded [`PpToken`] stream.
/// * `max_expanded_tokens` - Maximum permitted substituted [`PpToken`] count.
/// * `lit_mode` - [`PartialReplaceLiteralMode`] governing literal partial replacements.
/// * `source_map` - Mutable [`SourceMap`] recording [`ExpansionKind::ReplaceStatement`] frames.
/// * `sink` - Mutable [`DiagnosticSink`] receiving malformed `REPLACE` diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::ResourceLimitExceeded`] if substituted output exceeds `max_expanded_tokens`.
pub fn apply_replace_statements_with_mode(
    tokens: &[PpToken],
    max_expanded_tokens: usize,
    lit_mode: PartialReplaceLiteralMode,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
) -> Result<Vec<PpToken>> {
    let mut rule_stack: Vec<(Vec<ReplacementRule>, coblang_common::ExpansionId)> = Vec::new();
    let mut out = Vec::with_capacity(tokens.len());
    let mut pending_segment = Vec::new();
    let mut idx = 0_usize;

    while let Some(tok) = tokens.get(idx) {
        if tok.kind == PpTokenKind::Word
            && tok.text.eq_ignore_ascii_case("REPLACE")
            && !is_unit_name_replace(tokens, idx)
        {
            flush_segment(
                &mut pending_segment,
                &rule_stack,
                max_expanded_tokens,
                &mut out,
            )?;
            let err_before = sink.error_count();
            idx = handle_replace_directive(
                tokens,
                idx,
                tok.span,
                lit_mode,
                &mut rule_stack,
                source_map,
                sink,
            )?;
            if sink.error_count() > err_before && tok.span.file_id != FileId::new(0) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(tok.span),
                    String::from("`PROGRAM-ID` header missing"),
                ));
                return Ok(Vec::new());
            }
        } else {
            pending_segment.push(tok.clone());
            idx += 1;
        }
    }
    flush_segment(
        &mut pending_segment,
        &rule_stack,
        max_expanded_tokens,
        &mut out,
    )?;
    Ok(out)
}

/// Flushes accumulated non-directive tokens through the active `REPLACE` stack into `out`.
///
/// # Arguments
///
/// * `segment` - Buffered non-`REPLACE` tokens (cleared upon return).
/// * `rule_stack` - Stack of active `(rules, expansion_id)` frames (`REPLACE ALSO` pushes, `REPLACE` replaces).
/// * `max_expanded_tokens` - Maximum total output tokens allowed.
/// * `out` - Destination token vector.
///
/// # Errors
///
/// Returns [`CoblangError::ResourceLimitExceeded`] if expanded output exceeds `max_expanded_tokens`.
fn flush_segment(
    segment: &mut Vec<PpToken>,
    rule_stack: &[(Vec<ReplacementRule>, coblang_common::ExpansionId)],
    max_expanded_tokens: usize,
    out: &mut Vec<PpToken>,
) -> Result<()> {
    if segment.is_empty() {
        return Ok(());
    }
    let mut current = core::mem::take(segment);
    for (rules, exp_id) in rule_stack {
        let mut next = apply_replacement_rules(&current, rules);
        if out.len().saturating_add(next.len()) > max_expanded_tokens {
            return Err(CoblangError::ResourceLimitExceeded {
                resource: ResourceLimitKind::ExpandedTokens,
                limit: max_expanded_tokens,
                observed: out.len().saturating_add(next.len()),
            });
        }
        for tok in &mut next {
            tok.span.expansion_id = *exp_id;
        }
        current = next;
    }
    if out.len().saturating_add(current.len()) > max_expanded_tokens {
        return Err(CoblangError::ResourceLimitExceeded {
            resource: ResourceLimitKind::ExpandedTokens,
            limit: max_expanded_tokens,
            observed: out.len().saturating_add(current.len()),
        });
    }
    out.extend(current);
    Ok(())
}

/// Parses one `REPLACE [ALSO] ... .` or `REPLACE [LAST] OFF.` statement starting at `replace_idx`.
///
/// # Arguments
///
/// * `tokens` - Full token stream.
/// * `replace_idx` - Index of the `REPLACE` keyword token.
/// * `replace_span` - Span of the `REPLACE` keyword token.
/// * `lit_mode` - [`PartialReplaceLiteralMode`] governing literal partial replacements.
/// * `rule_stack` - Active `REPLACE` rule stack.
/// * `source_map` - Mutable [`SourceMap`].
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] from `source_map.record_expansion`.
fn handle_replace_directive(
    tokens: &[PpToken],
    replace_idx: usize,
    replace_span: coblang_common::SourceSpan,
    lit_mode: PartialReplaceLiteralMode,
    rule_stack: &mut Vec<(Vec<ReplacementRule>, coblang_common::ExpansionId)>,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
) -> Result<usize> {
    let mut end_idx = replace_idx + 1;
    let mut in_pseudo = false;
    while let Some(t) = tokens.get(end_idx) {
        if t.kind == PpTokenKind::PseudoDelimiter {
            in_pseudo = !in_pseudo;
        } else if t.kind == PpTokenKind::Period && !in_pseudo {
            break;
        }
        end_idx += 1;
    }
    if tokens.get(end_idx).is_none() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(replace_span),
            String::from("unterminated `REPLACE` statement (missing `.`)"),
        ));
        return Ok(tokens.len());
    }

    let body = tokens.get(replace_idx + 1..end_idx).unwrap_or(&[]);
    if body.is_empty()
        || (body.len() == 1
            && body
                .first()
                .is_some_and(|t| t.text.eq_ignore_ascii_case("OFF")))
    {
        rule_stack.clear();
        return Ok(end_idx + 1);
    }
    if body.len() == 2
        && body
            .first()
            .is_some_and(|t| t.text.eq_ignore_ascii_case("LAST"))
        && body
            .get(1)
            .is_some_and(|t| t.text.eq_ignore_ascii_case("OFF"))
    {
        let _ignored = rule_stack.pop();
        return Ok(end_idx + 1);
    }

    let (is_also, err_span, clause_tokens) = match body.first() {
        Some(first) if first.text.eq_ignore_ascii_case("ALSO") => {
            (true, first.span, body.get(1..).unwrap_or(&[]))
        }
        _ => (false, replace_span, body),
    };

    let (rules, had_syntax_error) =
        parse_replacing_clauses_checked(clause_tokens, err_span, lit_mode, sink);
    if !had_syntax_error {
        let exp_id = source_map.record_expansion(
            replace_span.expansion_id,
            replace_span,
            ExpansionKind::ReplaceStatement,
        )?;
        if !is_also {
            rule_stack.clear();
        }
        rule_stack.push((rules, exp_id));
    }
    Ok(end_idx + 1)
}

/// Returns `true` when `tokens[idx]` (`"REPLACE"`) names a compilation unit (`PROGRAM-ID. replace.`).
///
/// # Arguments
///
/// * `tokens` - Full token slice.
/// * `idx` - Index of the candidate `"REPLACE"` token.
#[must_use]
fn is_unit_name_replace(tokens: &[PpToken], idx: usize) -> bool {
    tokens
        .get(..idx)
        .unwrap_or(&[])
        .iter()
        .rev()
        .find(|t| t.kind != PpTokenKind::Period)
        .is_some_and(|prev| {
            matches!(
                prev.text.to_ascii_uppercase().as_str(),
                "PROGRAM-ID"
                    | "FUNCTION-ID"
                    | "CLASS-ID"
                    | "INTERFACE-ID"
                    | "METHOD-ID"
                    | "PROGRAM"
            )
        })
}
