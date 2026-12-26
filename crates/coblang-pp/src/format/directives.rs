//! Cohesive `directives` submodule for `format`.

use super::fixed_var::{
    emit_area_check_diagnostic, is_end_scope_terminator, is_procedure_statement_verb,
};
use super::free_auto::strip_floating_comment_with_opts;
use super::{
    ActiveRefFormat, CommentOptions, DQ, DivPhase, FormatMetaState, FormatStackOp, LineIndicator,
    ListingControl, MarginZone, NormalizedLine, SQ, SourceFormatArgStatus, TAB_CHAR,
    strip_floating_comment,
};
use coblang_common::{Dialect, SourceSpan};
use coblang_diag::{
    AreaCheckMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    ExplicitSyntaxRelaxation, FeatureDisposition, WarningGroup,
};

/// Returns `true` if columns 1–6 contain sequence digits followed by a valid column-7 indicator.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
#[must_use]
pub(super) fn has_fixed_sequence_digits(expanded: &str) -> bool {
    let chars: Vec<char> = expanded.chars().take(7).collect();
    let (Some(seq), Some(&ind)) = (chars.get(..6), chars.get(6)) else {
        return false;
    };
    seq.iter().all(|c| c.is_ascii_digit() || *c == ' ')
        && seq.iter().any(char::is_ascii_digit)
        && matches!(ind, ' ' | '*' | '/' | '-' | 'D' | 'd' | '$')
}

/// Detects `>>PUSH SOURCE FORMAT` or `>>POP SOURCE FORMAT`.
///
/// # Arguments
///
/// * `trimmed_lead` - Leading-whitespace-trimmed line text.
#[must_use]
pub(super) fn detect_push_pop_source_format(trimmed_lead: &str) -> Option<FormatStackOp> {
    let rest = trimmed_lead.strip_prefix(">>")?;
    let canonical = rest
        .split_whitespace()
        .map(str::to_ascii_uppercase)
        .collect::<Vec<_>>()
        .join(" ");
    match canonical.as_str() {
        "PUSH SOURCE FORMAT" => Some(FormatStackOp::Push),
        "POP SOURCE FORMAT" => Some(FormatStackOp::Pop),
        _ => None,
    }
}

/// Extracts normalized `$SET ...` payload from column 7 or Area A/B when present.
///
/// # Arguments
///
/// * `expanded_line` - Tab-expanded line.
#[must_use]
pub(super) fn extract_dollar_set_payload(expanded_line: &str) -> Option<&str> {
    let candidate = if expanded_line.len() > 6 && expanded_line.as_bytes().get(6) == Some(&b'$') {
        expanded_line.get(7..).unwrap_or("").trim_start()
    } else {
        expanded_line.trim_start().strip_prefix('$')?.trim_start()
    };
    let rest = candidate
        .get(..3)
        .filter(|p| p.eq_ignore_ascii_case("SET"))
        .and_then(|_| candidate.get(3..))?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

/// Detects `$SET AREACHECK` / `$SET AREA-CHECK` / `$SET NOAREACHECK` / `$SET NO-AREA-CHECK`.
///
/// # Arguments
///
/// * `expanded_line` - Tab-expanded source line.
/// * `enabled_mode` - [`AreaCheckMode`] (`Warn` or `Error`) activated when enabling checks.
#[must_use]
pub(super) fn detect_areacheck_directive(
    expanded_line: &str,
    enabled_mode: AreaCheckMode,
) -> Option<AreaCheckMode> {
    let set_body = extract_dollar_set_payload(expanded_line)?;
    let clean = strip_floating_comment(set_body);
    let mut result = None;
    for tok in clean.split_whitespace() {
        let up = tok.trim_end_matches('.').to_ascii_uppercase();
        match up.as_str() {
            "AREACHECK" | "AREA-CHECK" => result = Some(enabled_mode),
            "NOAREACHECK" | "NO-AREA-CHECK" => result = Some(AreaCheckMode::Disabled),
            _ => {}
        }
    }
    result
}

/// Extracts normalized `$SET ...` or `>>SET ...` payload when present.
///
/// # Arguments
///
/// * `expanded_line` - Tab-expanded source line.
#[must_use]
pub(super) fn extract_set_directive_payload(expanded_line: &str) -> Option<&str> {
    if let Some(dollar_body) = extract_dollar_set_payload(expanded_line) {
        return Some(dollar_body);
    }
    let after_chev = expanded_line.trim_start().strip_prefix(">>")?.trim_start();
    let rest = after_chev
        .get(..3)
        .filter(|p| p.eq_ignore_ascii_case("SET"))
        .and_then(|_| after_chev.get(3..))?;
    rest.starts_with(char::is_whitespace).then(|| rest.trim())
}

/// Consumes and validates standalone `$SET SOURCEFORMAT` / `>>SET SOURCEFORMAT` directives.
///
/// # Arguments
///
/// * `expanded_line` - Tab-expanded source line.
/// * `loc` - `(line_no, span)` pair.
/// * `ctx` - `(fixed_col, dialect_cfg)` tuple.
/// * `meta` - Mutable [`FormatMetaState`].
/// * `out` - Output [`NormalizedLine`] buffer (receives residual token on malformed literal).
/// * `sink` - [`DiagnosticSink`] receiving `SOURCEFORMAT` validation errors/warnings.
pub(super) fn try_consume_set_sourceformat(
    expanded_line: &str,
    loc: (u32, SourceSpan),
    ctx: (usize, &DialectConfig),
    meta: &mut FormatMetaState,
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) -> bool {
    let (line_no, span) = loc;
    let (fixed_col, dialect_cfg) = ctx;
    let Some(set_body) = extract_set_directive_payload(expanded_line) else {
        return false;
    };
    let clean = strip_floating_comment(set_body);
    let trimmed = clean.trim();
    let Some(after_kw) = trimmed
        .get(..12)
        .filter(|p| p.eq_ignore_ascii_case("SOURCEFORMAT"))
        .and_then(|_| trimmed.get(12..))
    else {
        return false;
    };
    let rest_raw = after_kw.trim();
    if rest_raw.is_empty() {
        return true;
    }
    let (arg_raw, had_period) = rest_raw
        .strip_suffix('.')
        .map_or((rest_raw, false), |before| (before.trim(), true));
    if had_period {
        if dialect_cfg.explicit_relax_syntax == ExplicitSyntaxRelaxation::ExplicitlyRelaxed {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(span),
                String::from("unexpected period"),
            ));
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                String::from("unexpected period"),
            ));
        }
    }
    if apply_parsed_sourceformat_arg(arg_raw, span, (fixed_col, dialect_cfg), meta, sink)
        == SourceFormatArgStatus::UnclosedLiteral
    {
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::NormalSpace,
            zone: MarginZone::AreaB,
            code: String::from("\"\""),
            span,
            listing_control: None,
        });
    }
    true
}

/// Validates and applies the argument token following `$SET SOURCEFORMAT` or `>>SET SOURCEFORMAT`.
///
/// # Arguments
///
/// * `arg_raw` - Trimmed argument text (with any trailing `.` already stripped).
/// * `span` - Directive [`SourceSpan`].
/// * `ctx` - `(fixed_col, dialect_cfg)` tuple.
/// * `meta` - Mutable [`FormatMetaState`].
/// * `sink` - [`DiagnosticSink`] receiving `SOURCEFORMAT` option diagnostics.
pub(super) fn apply_parsed_sourceformat_arg(
    arg_raw: &str,
    span: SourceSpan,
    ctx: (usize, &DialectConfig),
    meta: &mut FormatMetaState,
    sink: &mut DiagnosticSink,
) -> SourceFormatArgStatus {
    let (fixed_col, dialect_cfg) = ctx;
    let body = arg_raw
        .get(..2)
        .filter(|p| p.eq_ignore_ascii_case("AS"))
        .and_then(|_| arg_raw.get(2..))
        .filter(|r| r.starts_with(char::is_whitespace))
        .map_or(arg_raw, str::trim);

    let first = body.chars().next().unwrap_or(' ');
    let last = body.chars().last().unwrap_or(' ');
    if (first == DQ || first == SQ) && (body.len() < 2 || last != first) {
        let inner = body
            .get(1..)
            .unwrap_or("")
            .trim_end_matches(DQ)
            .trim_end_matches(SQ);
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("syntax error, unexpected Variable, expecting Literal"),
        ));
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("invalid SOURCEFORMAT directive option"),
        ));
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0002Lexical,
            Some(span),
            format!("unterminated SOURCEFORMAT literal `{inner}`"),
        ));
        return SourceFormatArgStatus::UnclosedLiteral;
    }

    let raw_opt = if (first == '(' && last == ')') || first == DQ || first == SQ {
        body.get(1..body.len() - 1).unwrap_or("").trim()
    } else {
        body.trim_start_matches('=').trim()
    };

    if let Some((switched, area_override)) =
        map_format_keyword(&raw_opt.to_ascii_uppercase(), fixed_col, dialect_cfg)
    {
        meta.active_format = switched;
        if let Some(ac) = area_override {
            meta.active_area_check = ac;
        }
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            format!("invalid SOURCEFORMAT directive option '{raw_opt}'"),
        ));
    }
    SourceFormatArgStatus::Consumed
}

/// Consumes and validates standalone `>>SOURCE [FORMAT] [IS] <option>` directives.
///
/// # Arguments
///
/// * `expanded_line` - Tab-expanded line without trailing CR/LF.
/// * `loc` - `(line_no, span)` pair.
/// * `ctx` - `(fixed_col, dialect_cfg)` tuple.
/// * `meta` - Mutable [`FormatMetaState`].
/// * `out` - Output [`NormalizedLine`] buffer (receives invalid literal token when quoted).
/// * `sink` - [`DiagnosticSink`] receiving `SOURCE` directive option errors.
pub(super) fn try_consume_source_directive(
    expanded_line: &str,
    loc: (u32, SourceSpan),
    ctx: (usize, &DialectConfig),
    meta: &mut FormatMetaState,
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) -> bool {
    let (fixed_col, dialect_cfg) = ctx;
    let clean = strip_floating_comment(expanded_line.trim_start());
    let trimmed = clean.trim();
    let Some(after_chev) = trimmed.strip_prefix(">>") else {
        return false;
    };
    let after_chev = after_chev.trim_start();
    let Some(rest0) = after_chev
        .get(..6)
        .filter(|p| p.eq_ignore_ascii_case("SOURCE"))
        .and_then(|_| after_chev.get(6..))
    else {
        return false;
    };
    if !rest0.is_empty() && !rest0.starts_with(char::is_whitespace) {
        return false;
    }
    let mut rest = rest0.trim().trim_end_matches('.').trim();
    if let Some(after_fmt) = rest
        .get(..6)
        .filter(|p| p.eq_ignore_ascii_case("FORMAT"))
        .and_then(|_| rest.get(6..))
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
    {
        rest = after_fmt.trim();
    }
    if let Some(after_is) = rest
        .get(..2)
        .filter(|p| p.eq_ignore_ascii_case("IS"))
        .and_then(|_| rest.get(2..))
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
    {
        rest = after_is.trim();
    }
    if rest.starts_with(DQ) || rest.starts_with(SQ) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(loc.1),
            String::from("invalid SOURCE directive option"),
        ));
        out.push(NormalizedLine {
            line_no: loc.0,
            sequence: String::new(),
            indicator: LineIndicator::NormalSpace,
            zone: MarginZone::AreaB,
            code: String::from(rest),
            span: loc.1,
            listing_control: None,
        });
        return true;
    }
    let opt = rest.split_whitespace().next().unwrap_or("");
    if opt.eq_ignore_ascii_case("FREE")
        && dialect_cfg
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::FreeFormat)
            .copied()
            == Some(FeatureDisposition::Unconformable)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(loc.1),
            format!(
                "FREE reference format does not conform to {}",
                dialect_cfg.base_dialect.display_label()
            ),
        ));
    }
    if let Some((switched, area_override)) =
        map_format_keyword(&opt.to_ascii_uppercase(), fixed_col, dialect_cfg)
    {
        meta.active_format = if meta.active_format == ActiveRefFormat::AutoExtended
            && switched == ActiveRefFormat::IsoFree
        {
            ActiveRefFormat::AutoExtended
        } else {
            switched
        };
        if let Some(ac) = area_override {
            meta.active_area_check = ac;
        }
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(loc.1),
            format!("invalid SOURCE directive option '{opt}'"),
        ));
    }
    true
}

/// Checks for multi-option `$SET ... SOURCEFORMAT"<fmt>"` directives.
///
/// # Arguments
///
/// * `expanded_line` - Tab-expanded line without trailing CR/LF.
/// * `fixed_col` - Default fixed-format right margin column (`72`).
/// * `dialect_cfg` - Active [`DialectConfig`].
#[must_use]
pub(super) fn detect_inline_format_directive(
    expanded_line: &str,
    fixed_col: usize,
    dialect_cfg: &DialectConfig,
) -> Option<(ActiveRefFormat, Option<AreaCheckMode>)> {
    if let Some(set_body) = extract_dollar_set_payload(expanded_line) {
        let up_set = strip_floating_comment(set_body).to_ascii_uppercase();
        if let Some(idx) = up_set.find("SOURCEFORMAT") {
            let after = up_set.get(idx + "SOURCEFORMAT".len()..).unwrap_or("");
            if let Some(word) = after
                .split(|c: char| !c.is_ascii_alphanumeric())
                .find(|w| !w.is_empty())
            {
                return map_format_keyword(word, fixed_col, dialect_cfg);
            }
        }
    }
    None
}

/// Maps an uppercase format keyword (`FREE`, `FIXED`, `VARIABLE`, `COBOLX`, `XOPEN`, `TERMINAL`, etc.) to [`ActiveRefFormat`].
///
/// # Arguments
///
/// * `word` - Uppercase candidate format name.
/// * `fixed_col` - Default fixed-format right margin.
/// * `dialect_cfg` - Active [`DialectConfig`].
#[must_use]
pub(super) fn map_format_keyword(
    word: &str,
    fixed_col: usize,
    dialect_cfg: &DialectConfig,
) -> Option<(ActiveRefFormat, Option<AreaCheckMode>)> {
    let free_fmt = if matches!(
        dialect_cfg.base_dialect,
        Dialect::MicroFocus | Dialect::XOpen
    ) {
        ActiveRefFormat::XOpenFree
    } else {
        ActiveRefFormat::IsoFree
    };
    match word {
        "FREE" => Some((free_fmt, None)),
        "FIXED" | "CRT" => Some((
            ActiveRefFormat::Fixed {
                right_margin: fixed_col,
            },
            None,
        )),
        "COBOL85" => Some((
            ActiveRefFormat::Fixed { right_margin: 72 },
            Some(AreaCheckMode::Error),
        )),
        "VARIABLE" => Some((ActiveRefFormat::Variable, None)),
        "XCARD" => Some((ActiveRefFormat::Fixed { right_margin: 255 }, None)),
        "XOPEN" | "MF" => Some((ActiveRefFormat::XOpenFree, None)),
        "COBOLX" => Some((ActiveRefFormat::CobolX, None)),
        "TERMINAL" => Some((ActiveRefFormat::Terminal, None)),
        _ => None,
    }
}

/// Parses standalone listing directives (`EJECT`, `SKIP1..3`, `TITLE "..."`, `>>PAGE`, `>>LISTING`).
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `active_format` - Active [`ActiveRefFormat`].
/// * `comment_opts` - Active [`CommentOptions`].
#[must_use]
pub(super) fn parse_standalone_listing_directive(
    expanded: &str,
    active_format: ActiveRefFormat,
    comment_opts: CommentOptions,
) -> Option<ListingControl> {
    let lead = expanded.trim_start();
    if let Some(after_gt) = lead.strip_prefix(">>") {
        let words: Vec<String> = strip_floating_comment_with_opts(after_gt, comment_opts.acu)
            .split_whitespace()
            .map(str::to_ascii_uppercase)
            .collect();
        if words.first().map(String::as_str) == Some("PAGE") {
            return Some(ListingControl::PageEject);
        }
        if words.first().map(String::as_str) == Some("LISTING") {
            return match words.get(1).map(String::as_str) {
                Some("OFF") => Some(ListingControl::SourceOff),
                _ => Some(ListingControl::SourceOn),
            };
        }
    }

    let body = extract_directive_body_for_format(expanded, active_format)?;
    let clean = strip_floating_comment_with_opts(body, comment_opts.acu);
    let trimmed = clean.trim();
    let upper = trimmed.to_ascii_uppercase();
    match upper.as_str() {
        "EJECT" | "EJECT." => return Some(ListingControl::PageEject),
        "SKIP1" | "SKIP1." => return Some(ListingControl::SkipLines(1)),
        "SKIP2" | "SKIP2." => return Some(ListingControl::SkipLines(2)),
        "SKIP3" | "SKIP3." => return Some(ListingControl::SkipLines(3)),
        _ => {}
    }
    parse_title_directive(trimmed)
}

/// Extracts the non-comment code slice of `expanded` eligible for standalone listing directives.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `active_format` - Active [`ActiveRefFormat`].
#[must_use]
pub(super) fn extract_directive_body_for_format(
    expanded: &str,
    active_format: ActiveRefFormat,
) -> Option<&str> {
    match active_format {
        ActiveRefFormat::Fixed { right_margin } => {
            if expanded.chars().nth(6)? != ' ' {
                return None;
            }
            let chars: Vec<(usize, char)> = expanded.char_indices().collect();
            let start_b = chars.get(7).map_or(expanded.len(), |p| p.0);
            let end_b = chars
                .get(right_margin)
                .map_or(expanded.len(), |p| p.0)
                .max(start_b);
            expanded.get(start_b..end_b)
        }
        ActiveRefFormat::Variable => {
            if expanded.chars().nth(6)? != ' ' {
                return None;
            }
            let start_b = expanded
                .char_indices()
                .nth(7)
                .map_or(expanded.len(), |p| p.0);
            expanded.get(start_b..)
        }
        ActiveRefFormat::CobolX => expanded.strip_prefix(' '),
        ActiveRefFormat::Terminal
        | ActiveRefFormat::IsoFree
        | ActiveRefFormat::XOpenFree
        | ActiveRefFormat::AutoExtended => Some(expanded),
    }
}

/// Parses `TITLE "subtitle"` / `TITLE 'subtitle'` `[.]` into [`ListingControl::Title`].
///
/// # Arguments
///
/// * `trimmed` - Trimmed candidate line body.
#[must_use]
pub(super) fn parse_title_directive(trimmed: &str) -> Option<ListingControl> {
    let after_kw = trimmed
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("TITLE"))
        .and_then(|_| trimmed.get(5..))?;
    if !after_kw.starts_with(char::is_whitespace) {
        return None;
    }
    let lit = after_kw.trim_start().trim_end_matches('.').trim_end();
    let quote = lit.chars().next().filter(|&c| c == DQ || c == SQ)?;
    let inner = lit.strip_prefix(quote).unwrap_or("").strip_suffix(quote)?;
    let unescaped = if quote == DQ {
        inner.replace(r#""""#, r#"""#)
    } else {
        inner.replace("''", "'")
    };
    Some(ListingControl::Title(unescaped))
}

/// Returns `true` if `after_star` begins with `CONTROL` or `CBL` followed by whitespace or end-of-line.
///
/// # Arguments
///
/// * `after_star` - Text immediately following a leading `*`.
#[must_use]
pub(super) fn is_cbl_or_control_header(after_star: &str) -> bool {
    let trimmed = after_star.trim_start();
    let Some(rest) = trimmed
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("CONTROL"))
        .and_then(|_| trimmed.get(7..))
        .or_else(|| {
            trimmed
                .get(..3)
                .filter(|p| p.eq_ignore_ascii_case("CBL"))
                .and_then(|_| trimmed.get(3..))
        })
    else {
        return false;
    };
    rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_whitespace())
}

/// Parses `*CONTROL` or `*CBL` comment payloads (`SOURCE`/`NOSOURCE`/`LIST`/`NOLIST`).
///
/// # Arguments
///
/// * `comment_after_star` - Text immediately following the indicator `*`.
#[must_use]
pub(super) fn parse_star_control_comment(comment_after_star: &str) -> Option<ListingControl> {
    if !is_cbl_or_control_header(comment_after_star) {
        return None;
    }
    let mut ctrl = None;
    for tok in comment_after_star.split(|c: char| c.is_ascii_whitespace() || c == ',' || c == '.') {
        match tok.to_ascii_uppercase().as_str() {
            "NOSOURCE" | "NOLIST" => ctrl = Some(ListingControl::SourceOff),
            "SOURCE" | "LIST" => ctrl = Some(ListingControl::SourceOn),
            _ => {}
        }
    }
    ctrl
}

/// Expands horizontal tabs (`0x09`) to spaces using uniform `tab_width` or multi-stop `tab_stops`.
///
/// # Arguments
///
/// * `line` - Input line without trailing CR/LF.
/// * `tab_width` - Fallback uniform tab stop interval (`>= 1`).
/// * `tab_stops` - Optional multi-stop relative tab widths (`-ftab-width=6,1,4`).
#[must_use]
pub(super) fn expand_tabs_with_stops(line: &str, tab_width: u8, tab_stops: &[u8]) -> String {
    if !line.contains(TAB_CHAR) {
        return String::from(line);
    }
    let step = usize::from(tab_width.max(1));
    let mut out = String::with_capacity(line.len() + 8);
    let mut col = 0_usize;
    for ch in line.chars() {
        if ch == TAB_CHAR {
            let next_col = next_tab_column(col, step, tab_stops);
            for _ in col..next_col {
                out.push(' ');
            }
            col = next_col;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

/// Computes the next 0-based column strictly greater than `col` for a tab character.
///
/// # Arguments
///
/// * `col` - Current 0-based column index.
/// * `step` - Fallback uniform tab interval (`>= 1`).
/// * `tab_stops` - Explicit relative tab stop widths, if configured.
#[must_use]
pub(super) fn next_tab_column(col: usize, step: usize, tab_stops: &[u8]) -> usize {
    let mut cursor = 0_usize;
    for &w in tab_stops {
        cursor += usize::from(w.max(1));
        if cursor > col {
            return cursor;
        }
    }
    let tail_step = tab_stops
        .last()
        .copied()
        .map_or(step, |w| usize::from(w.max(1)));
    col + tail_step - ((col - cursor) % tail_step)
}

/// Enforces Area A / Area B placement rules when `area_check` is active.
///
/// # Arguments
///
/// * `zone` - Starting margin zone (`AreaA` or `AreaB`) of the line.
/// * `code` - Normalized non-comment code payload on the line.
/// * `div_phase` - Mutable [`DivPhase`] tracking the active COBOL division.
/// * `area_check` - Active [`AreaCheckMode`] policy.
/// * `span` - [`SourceSpan`] of the line.
/// * `sink` - [`DiagnosticSink`] receiving placement diagnostics.
pub(super) fn check_fixed_area_placement(
    zone: MarginZone,
    code: &str,
    div_phase: &mut DivPhase,
    area_check: AreaCheckMode,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let trimmed = code.trim_start();
    let first_len = trimmed
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .unwrap_or(trimmed.len());
    let first_upper = trimmed.get(..first_len).unwrap_or("").to_ascii_uppercase();
    let rest = trimmed.get(first_len..).unwrap_or("").trim_start();
    let second_len = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .unwrap_or(rest.len());
    let second_upper = rest.get(..second_len).unwrap_or("").to_ascii_uppercase();

    if *div_phase == DivPhase::IdentComment {
        if zone != MarginZone::AreaA {
            return;
        }
        *div_phase = DivPhase::Ident;
    }

    if second_upper == "DIVISION"
        && matches!(
            first_upper.as_str(),
            "CONTROL" | "IDENTIFICATION" | "ID" | "ENVIRONMENT" | "DATA" | "PROCEDURE"
        )
    {
        *div_phase = match first_upper.as_str() {
            "CONTROL" => DivPhase::Control,
            "ENVIRONMENT" => DivPhase::Env,
            "DATA" => DivPhase::Data,
            "PROCEDURE" => DivPhase::Procedure,
            _ => DivPhase::Ident,
        };
        if area_check != AreaCheckMode::Disabled && zone == MarginZone::AreaB {
            emit_area_check_diagnostic(
                area_check,
                span,
                format!("{first_upper} DIVISION should start in Area A"),
                sink,
            );
        }
        return;
    }

    if *div_phase == DivPhase::Ident
        && zone == MarginZone::AreaA
        && matches!(
            first_upper.as_str(),
            "AUTHOR" | "INSTALLATION" | "DATE-WRITTEN" | "DATE-COMPILED" | "SECURITY" | "REMARKS"
        )
    {
        *div_phase = DivPhase::IdentComment;
        return;
    }

    if area_check == AreaCheckMode::Disabled {
        return;
    }

    match *div_phase {
        DivPhase::Data => {
            if zone == MarginZone::AreaB && matches!(first_upper.as_str(), "01" | "1" | "77") {
                emit_area_check_diagnostic(
                    area_check,
                    span,
                    format!("'{first_upper}' should start in Area A"),
                    sink,
                );
            }
        }
        DivPhase::Env => {
            if zone == MarginZone::AreaA && first_upper == "SELECT" {
                emit_area_check_diagnostic(
                    area_check,
                    span,
                    String::from("start of statement in Area A"),
                    sink,
                );
            }
        }
        DivPhase::Control => {
            if zone == MarginZone::AreaA && matches!(first_upper.as_str(), "ACCEPT" | "DISPLAY") {
                emit_area_check_diagnostic(
                    area_check,
                    span,
                    String::from("start of statement in Area A"),
                    sink,
                );
            }
        }
        DivPhase::Procedure => {
            if zone == MarginZone::AreaA {
                check_procedure_area_a(code, &first_upper, &second_upper, area_check, span, sink);
            }
        }
        DivPhase::Ident | DivPhase::IdentComment => {}
    }
}

/// Enforces Area A placement restrictions inside `PROCEDURE DIVISION`.
///
/// # Arguments
///
/// * `code` - Normalized non-comment code payload on the line.
/// * `first_upper` - Uppercase leading token on the line.
/// * `second_upper` - Uppercase second token on the line.
/// * `area_check` - Active [`AreaCheckMode`] policy.
/// * `span` - [`SourceSpan`] of the line.
/// * `sink` - [`DiagnosticSink`] receiving placement diagnostics.
pub(super) fn check_procedure_area_a(
    code: &str,
    first_upper: &str,
    second_upper: &str,
    area_check: AreaCheckMode,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if code.trim_start().starts_with('.') {
        emit_area_check_diagnostic(
            area_check,
            span,
            String::from("separator period in Area A"),
            sink,
        );
    } else if first_upper == "ENTRY" {
        emit_area_check_diagnostic(
            area_check,
            span,
            String::from("ENTRY should not start in Area A"),
            sink,
        );
    } else if is_end_scope_terminator(first_upper) {
        emit_area_check_diagnostic(
            area_check,
            span,
            format!("{first_upper} should not start in Area A"),
            sink,
        );
    } else if second_upper != "SECTION" && is_procedure_statement_verb(first_upper) {
        emit_area_check_diagnostic(
            area_check,
            span,
            String::from("start of statement in Area A"),
            sink,
        );
    }
}
