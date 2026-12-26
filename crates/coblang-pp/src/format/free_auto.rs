//! Cohesive `free_auto` submodule for `format`.

use super::directives::{is_cbl_or_control_header, parse_star_control_comment};
use super::fixed_var::{
    apply_fixed_continuation, apply_unpadded_continuation, extract_inline_vendor_directive,
    push_indicator_only_line, try_process_fixed_prefix_line,
};
use super::{
    ActiveRefFormat, AcuCommentMode, CommentOptions, DQ, DebugLinePolicy, LineIndicator,
    ListingControl, MarginZone, NormalizedLine, SQ,
};
use coblang_common::{Dialect, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition, WarningGroup,
};

/// Normalizes a single GCOS `COBOLX` source line (column-1 indicator, Area A cols 2–5, Area B cols 6+).
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `loc` - `(line_no, span)` pair.
/// * `opts` - `(comment_opts, debug_policy)` pair.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`].
pub(super) fn process_cobolx_line(
    expanded: &str,
    loc: (u32, SourceSpan),
    opts: (CommentOptions, DebugLinePolicy),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) {
    let (line_no, span) = loc;
    let (comment_opts, debug_policy) = opts;
    let lead = expanded.trim_start();
    if lead.starts_with("*>") || lead.starts_with(">>") {
        let _ignored = try_process_fixed_prefix_line(expanded, 0, loc, opts, out);
        return;
    }
    let Some(ind) = expanded.chars().next() else {
        push_indicator_only_line(
            (line_no, span, String::new()),
            LineIndicator::NormalSpace,
            MarginZone::AreaB,
            None,
            out,
        );
        return;
    };
    let rest = expanded.get(ind.len_utf8()..).unwrap_or("");
    match ind {
        '*' | '/' => {
            let (indicator, ctrl) = if ind == '/' {
                (
                    LineIndicator::CommentSlashPageEject,
                    Some(ListingControl::PageEject),
                )
            } else {
                (
                    LineIndicator::CommentAsterisk,
                    parse_star_control_comment(rest),
                )
            };
            push_indicator_only_line(
                (line_no, span, String::new()),
                indicator,
                MarginZone::IndicatorArea,
                ctrl,
                out,
            );
        }
        '-' => {
            apply_unpadded_continuation(rest, comment_opts.acu, span, out, sink);
            push_indicator_only_line(
                (line_no, span, String::new()),
                LineIndicator::ContinuationHyphen,
                MarginZone::AreaB,
                None,
                out,
            );
        }
        '$' => {
            out.push(NormalizedLine {
                line_no,
                sequence: String::new(),
                indicator: LineIndicator::VendorDirectiveDollar,
                zone: MarginZone::AreaA,
                code: strip_floating_comment_with_opts(rest, comment_opts.acu),
                span,
                listing_control: None,
            });
        }
        'D' | 'd' if debug_policy == DebugLinePolicy::StripDebugLines => {
            push_indicator_only_line(
                (line_no, span, String::new()),
                LineIndicator::DebugD,
                MarginZone::IndicatorArea,
                None,
                out,
            );
        }
        ' ' | 'D' | 'd' => {
            let indicator = if ind == ' ' {
                LineIndicator::NormalSpace
            } else {
                LineIndicator::DebugD
            };
            let code = strip_floating_comment_with_opts(rest, comment_opts.acu);
            let zone = if code.chars().take(4).any(|c| c != ' ') {
                MarginZone::AreaA
            } else {
                MarginZone::AreaB
            };
            out.push(NormalizedLine {
                line_no,
                sequence: String::new(),
                indicator,
                zone,
                code,
                span,
                listing_control: None,
            });
        }
        other => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                format!("invalid indicator '{other}' at column 1"),
            ));
        }
    }
}

/// Normalizes a single ACUCOBOL `TERMINAL` source line (`\D` 2-col debug, col-1 `*`/`/`/`-`, Area A cols 1–4).
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `loc` - `(line_no, span)` pair.
/// * `opts` - `(comment_opts, debug_policy)` pair.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`].
pub(super) fn process_terminal_line(
    expanded: &str,
    loc: (u32, SourceSpan),
    opts: (CommentOptions, DebugLinePolicy),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) {
    let (line_no, span) = loc;
    let (comment_opts, debug_policy) = opts;
    if expanded.starts_with('*')
        || expanded.starts_with('/')
        || (comment_opts.acu == AcuCommentMode::Enabled && expanded.starts_with('$'))
    {
        let indicator = if expanded.starts_with('/') {
            LineIndicator::CommentSlashPageEject
        } else {
            LineIndicator::CommentAsterisk
        };
        let listing_control = if expanded.starts_with('/') {
            Some(ListingControl::PageEject)
        } else if expanded.starts_with('*') {
            parse_star_control_comment(expanded.get(1..).unwrap_or(""))
        } else {
            None
        };
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator,
            zone: MarginZone::IndicatorArea,
            code: String::new(),
            span,
            listing_control,
        });
        return;
    }
    if let Some(after_dash) = expanded.strip_prefix('-') {
        apply_unpadded_continuation(after_dash, comment_opts.acu, span, out, sink);
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::ContinuationHyphen,
            zone: MarginZone::AreaB,
            code: String::new(),
            span,
            listing_control: None,
        });
        return;
    }
    if let Some(after_bs_d) = expanded
        .strip_prefix(r"\D")
        .or_else(|| expanded.strip_prefix(r"\d"))
    {
        let code = match debug_policy {
            DebugLinePolicy::StripDebugLines => String::new(),
            DebugLinePolicy::CompileDebugLines => {
                strip_floating_comment_with_opts(after_bs_d, comment_opts.acu)
            }
        };
        let zone = if code.chars().take(4).any(|c| c != ' ') {
            MarginZone::AreaA
        } else {
            MarginZone::AreaB
        };
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::DebugD,
            zone,
            code,
            span,
            listing_control: None,
        });
        return;
    }
    if try_process_fixed_prefix_line(expanded, 0, loc, opts, out) {
        return;
    }
    if let Some(dollar_rest) = extract_inline_vendor_directive(expanded) {
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::VendorDirectiveDollar,
            zone: MarginZone::AreaA,
            code: strip_floating_comment_with_opts(dollar_rest, comment_opts.acu),
            span,
            listing_control: None,
        });
        return;
    }
    let code = strip_floating_comment_with_opts(expanded, comment_opts.acu);
    let zone = if code.chars().take(4).any(|c| c != ' ') {
        MarginZone::AreaA
    } else {
        MarginZone::AreaB
    };
    out.push(NormalizedLine {
        line_no,
        sequence: String::new(),
        indicator: LineIndicator::NormalSpace,
        zone,
        code,
        span,
        listing_control: None,
    });
}

/// Processes column-7 `*`, `/`, `-`, and `D`/`d` indicators under `AutoExtended` format.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded line.
/// * `loc` - `(line_no, span)` pair.
/// * `opts` - `(comment_opts, debug_policy)` pair.
/// * `cont_state` - Mutable `(last_code_cols, total_cont_len)` state for `-` continuation padding.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - Diagnostic sink.
pub(super) fn try_process_auto_col7_indicator(
    expanded: &str,
    loc: (u32, SourceSpan),
    opts: (CommentOptions, DebugLinePolicy),
    cont_state: &mut (usize, usize),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) -> bool {
    let (line_no, span) = loc;
    let (comment_opts, debug_policy) = opts;
    let trimmed = expanded.trim();
    if matches!(trimmed, "[" | "]") && !expanded.starts_with(' ') {
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::NormalSpace,
            zone: MarginZone::SequenceArea,
            code: String::new(),
            span,
            listing_control: None,
        });
        return true;
    }
    let Some(after_seq) = expanded.strip_prefix("      ") else {
        return false;
    };
    if after_seq.starts_with("*>") {
        return false;
    }
    if let Some(star_rest) = after_seq.strip_prefix('*') {
        out.push(NormalizedLine {
            line_no,
            sequence: String::from("      "),
            indicator: LineIndicator::CommentAsterisk,
            zone: MarginZone::IndicatorArea,
            code: String::new(),
            span,
            listing_control: parse_star_control_comment(star_rest),
        });
        return true;
    }
    if after_seq.starts_with('/') {
        out.push(NormalizedLine {
            line_no,
            sequence: String::from("      "),
            indicator: LineIndicator::CommentSlashPageEject,
            zone: MarginZone::IndicatorArea,
            code: String::new(),
            span,
            listing_control: Some(ListingControl::PageEject),
        });
        return true;
    }
    if let Some(cont_body) = after_seq.strip_prefix('-') {
        apply_fixed_continuation(
            cont_body,
            72,
            span,
            (None, comment_opts.acu),
            cont_state,
            out,
            sink,
        );
        out.push(NormalizedLine {
            line_no,
            sequence: String::from("      "),
            indicator: LineIndicator::ContinuationHyphen,
            zone: MarginZone::AreaB,
            code: String::new(),
            span,
            listing_control: None,
        });
        return true;
    }
    if let Some(d_body) = after_seq
        .strip_prefix('D')
        .or_else(|| after_seq.strip_prefix('d'))
        && (d_body.is_empty() || d_body.starts_with(' '))
    {
        let kept = match debug_policy {
            DebugLinePolicy::StripDebugLines => String::new(),
            DebugLinePolicy::CompileDebugLines => {
                strip_floating_comment_with_opts(d_body, comment_opts.acu)
            }
        };
        out.push(NormalizedLine {
            line_no,
            sequence: String::from("      "),
            indicator: LineIndicator::DebugD,
            zone: MarginZone::FreeFlow,
            code: kept,
            span,
            listing_control: None,
        });
        return true;
    }
    false
}

/// Processes a single free-format (`IsoFree`, `XOpenFree`, or `AutoExtended`) line.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded line.
/// * `loc` - `(line_no, span)` pair.
/// * `fmt_opts` - `(active_format, comment_opts, debug_policy)` tuple.
/// * `lit_ctx` - `(max_lit_len, dash_span)` continuation length/span state.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - Diagnostic sink.
pub(super) fn process_free_line(
    expanded: &str,
    loc: (u32, SourceSpan),
    fmt_opts: (ActiveRefFormat, CommentOptions, DebugLinePolicy),
    lit_ctx: (usize, &mut Option<SourceSpan>),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) {
    let (line_no, span) = loc;
    let (fmt, comment_opts, debug_policy) = fmt_opts;
    let (max_lit_len, dash_span) = lit_ctx;
    let allow_col1_star = matches!(
        fmt,
        ActiveRefFormat::XOpenFree | ActiveRefFormat::AutoExtended
    );
    let trimmed_lead = expanded.trim_start();

    let is_cbl_ctrl = trimmed_lead
        .strip_prefix('*')
        .is_some_and(is_cbl_or_control_header);

    if trimmed_lead.starts_with("*>")
        || is_cbl_ctrl
        || (comment_opts.acu == AcuCommentMode::Enabled && trimmed_lead.starts_with('|'))
        || (allow_col1_star && (expanded.starts_with('*') || expanded.starts_with('/')))
    {
        let listing_control = if allow_col1_star && expanded.starts_with('/') {
            Some(ListingControl::PageEject)
        } else if let Some(after_star) = trimmed_lead
            .strip_prefix('*')
            .filter(|_| is_cbl_ctrl || (allow_col1_star && expanded.starts_with('*')))
        {
            parse_star_control_comment(after_star)
        } else {
            None
        };
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::FloatingComment,
            zone: MarginZone::FreeFlow,
            code: String::new(),
            span,
            listing_control,
        });
        return;
    }

    if fmt == ActiveRefFormat::XOpenFree
        && let Some(d_rest) = expanded
            .strip_prefix('D')
            .or_else(|| expanded.strip_prefix('d'))
        && (d_rest.is_empty() || d_rest.starts_with(' '))
    {
        let kept = match debug_policy {
            DebugLinePolicy::StripDebugLines => String::new(),
            DebugLinePolicy::CompileDebugLines => {
                strip_floating_comment_with_opts(d_rest, comment_opts.acu)
            }
        };
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::DebugD,
            zone: MarginZone::FreeFlow,
            code: kept,
            span,
            listing_control: None,
        });
        return;
    }

    let clean = strip_floating_comment_with_opts(expanded, comment_opts.acu);
    if try_process_free_directive(&clean, loc, debug_policy, out, sink) {
        return;
    }
    if try_join_free_continuation(&clean, loc, (max_lit_len, dash_span), out, sink) {
        return;
    }

    *dash_span = strip_free_continuation_marker(&clean).map(|_| span);
    out.push(NormalizedLine {
        line_no,
        sequence: String::new(),
        indicator: LineIndicator::NormalSpace,
        zone: MarginZone::FreeFlow,
        code: clean,
        span,
        listing_control: None,
    });
}

/// Handles `>>D` debugging lines and `$` vendor directives on a free-format line.
///
/// # Arguments
///
/// * `clean` - Comment-stripped free-format line.
/// * `loc` - `(line_no, span)` pair.
/// * `debug_policy` - Active [`DebugLinePolicy`].
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`].
pub(super) fn try_process_free_directive(
    clean: &str,
    loc: (u32, SourceSpan),
    debug_policy: DebugLinePolicy,
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) -> bool {
    let (line_no, span) = loc;
    let trimmed_clean = clean.trim_start();
    if let Some(after_d) = trimmed_clean
        .strip_prefix(">>D")
        .or_else(|| trimmed_clean.strip_prefix(">>d"))
        && (after_d.is_empty() || after_d.starts_with(char::is_whitespace))
    {
        let kept = match debug_policy {
            DebugLinePolicy::StripDebugLines => String::new(),
            DebugLinePolicy::CompileDebugLines => String::from(after_d),
        };
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::DebugD,
            zone: MarginZone::FreeFlow,
            code: kept,
            span,
            listing_control: None,
        });
        return true;
    }
    if trimmed_clean.starts_with('$') {
        if let Some(dollar_body) = extract_inline_vendor_directive(trimmed_clean) {
            out.push(NormalizedLine {
                line_no,
                sequence: String::new(),
                indicator: LineIndicator::VendorDirectiveDollar,
                zone: MarginZone::FreeFlow,
                code: String::from(dollar_body),
                span,
                listing_control: None,
            });
        } else {
            let mut words = trimmed_clean.split_whitespace();
            let first = words.next().unwrap_or("$");
            let snippet = if first == "$" {
                words.next().map_or("$", |second| {
                    let prefix_len = trimmed_clean
                        .find(second)
                        .map_or(1, |idx| idx + second.len());
                    trimmed_clean.get(..prefix_len).unwrap_or("$")
                })
            } else {
                first
            };
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::ColumnOverflow,
                Some(span),
                format!("ignoring invalid directive: '{snippet}'"),
            ));
        }
        return true;
    }
    false
}

/// Joins free-format `"..."-` / `'...'-` literal continuation lines and checks `max_lit_len`.
///
/// # Arguments
///
/// * `clean` - Comment-stripped free-format line.
/// * `loc` - `(line_no, span)` pair.
/// * `lit_ctx` - `(max_lit_len, dash_span)` pair.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`].
pub(super) fn try_join_free_continuation(
    clean: &str,
    loc: (u32, SourceSpan),
    lit_ctx: (usize, &mut Option<SourceSpan>),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) -> bool {
    let (line_no, span) = loc;
    let (max_lit_len, dash_span) = lit_ctx;
    let Some(prev) = out
        .iter_mut()
        .rev()
        .find(|l| l.indicator != LineIndicator::VendorDirectiveDollar && !l.code.trim().is_empty())
    else {
        return false;
    };
    let (Some((prefix, quote_ch)), Some(cont_tail)) = (
        strip_free_continuation_marker(&prev.code),
        clean
            .trim_start()
            .strip_prefix(|c: char| c == DQ || c == SQ),
    ) else {
        return false;
    };
    if !clean.trim_start().starts_with(quote_ch) {
        return false;
    }
    let open_pos = prefix.rfind(quote_ch).map_or(0, |p| p + 1);
    let prev_lit_len = prefix.len().saturating_sub(open_pos);
    let tail_body_len = strip_free_continuation_marker(cont_tail).map_or_else(
        || cont_tail.trim_end().len().saturating_sub(1),
        |(s, _)| s.len(),
    );
    let new_lit_len = prev_lit_len.saturating_add(tail_body_len);
    if prev_lit_len <= max_lit_len && new_lit_len > max_lit_len {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0002Lexical,
            Some(dash_span.unwrap_or(span)),
            format!("alphanumeric literal length {new_lit_len} exceeds maximum {max_lit_len}"),
        ));
        let room = max_lit_len.saturating_sub(prev_lit_len);
        let closing_sfx = if strip_free_continuation_marker(cont_tail).is_some() {
            format!("{quote_ch}-")
        } else {
            String::from(quote_ch)
        };
        prev.code = format!("{prefix}{}{closing_sfx}", " ".repeat(room));
    } else {
        prev.code = format!("{prefix}{cont_tail}");
    }
    *dash_span = strip_free_continuation_marker(&prev.code).map(|_| span);
    out.push(NormalizedLine {
        line_no,
        sequence: String::new(),
        indicator: LineIndicator::ContinuationHyphen,
        zone: MarginZone::FreeFlow,
        code: String::new(),
        span,
        listing_control: None,
    });
    true
}

/// Checks if a free-format line ends with `"..."-` or `'...'-` string continuation syntax.
///
/// # Arguments
///
/// * `code` - Trimmed/uncommented free-format line.
#[must_use]
pub(super) fn strip_free_continuation_marker(code: &str) -> Option<(&str, char)> {
    let without_dash = code.trim_end().strip_suffix('-')?;
    if let Some(stem) = without_dash.strip_suffix(DQ) {
        return Some((stem, DQ));
    }
    if let Some(stem) = without_dash.strip_suffix(SQ) {
        return Some((stem, SQ));
    }
    None
}

/// Strips inline `*>` floating comments occurring outside string literals.
///
/// # Arguments
///
/// * `text` - Source code slice.
#[must_use]
pub fn strip_floating_comment(text: &str) -> String {
    strip_floating_comment_with_opts(text, AcuCommentMode::Disabled)
}

/// Strips inline `*>` (and `|` when `acu == AcuCommentMode::Enabled`) floating comments outside quotes.
///
/// # Arguments
///
/// * `text` - Source code slice.
/// * `acu` - Whether ACUCOBOL `|` inline comments are enabled.
#[must_use]
pub(super) fn strip_floating_comment_with_opts(text: &str, acu: AcuCommentMode) -> String {
    let mut active_quote: Option<char> = None;
    let bytes = text.as_bytes();
    for (idx, ch) in text.char_indices() {
        if let Some(q) = active_quote {
            if ch == q {
                active_quote = None;
            }
        } else if ch == DQ || ch == SQ {
            active_quote = Some(ch);
        } else if (ch == '*' && bytes.get(idx + 1) == Some(&b'>'))
            || (acu == AcuCommentMode::Enabled && ch == '|')
        {
            return String::from(text.get(..idx).unwrap_or(text));
        }
    }
    String::from(text)
}

/// Returns `Some('"' | ''')` if `code` ends inside an unclosed string literal.
///
/// # Arguments
///
/// * `code` - Active code fragment.
#[must_use]
pub(super) fn unclosed_quote_delimiter(code: &str) -> Option<char> {
    let mut active: Option<char> = None;
    for ch in code.chars() {
        if let Some(q) = active {
            if ch == q {
                active = None;
            }
        } else if ch == DQ || ch == SQ {
            active = Some(ch);
        }
    }
    active
}

/// Checks chronological COBOL standard era boundaries on column-7 `*`/`/`/`D` indicators (`>= COBOL-74`),
/// floating `*>` comments (`>= COBOL-2002`), and format-phase `>>` compiler directives (`>= COBOL-2002`).
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `snap` - `(active_format, prev_out_len, prev_diag_len)` snapshot prior to processing `expanded`.
/// * `out` - Accumulated [`NormalizedLine`] vector.
/// * `span` - Source span of `expanded`.
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `sink` - [`DiagnosticSink`] receiving [`DiagnosticCode::E0009DialectUnconformable`] errors.
pub(super) fn check_format_line_era_gates(
    expanded: &str,
    snap: (ActiveRefFormat, usize, usize),
    out: &[NormalizedLine],
    span: SourceSpan,
    dialect_cfg: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    let (active_format, prev_out_len, prev_diag_len) = snap;
    let emitted = out.get(prev_out_len..).unwrap_or(&[]);
    if !dialect_cfg.is_strict_standard_cobol() || dialect_cfg.is_cobc_flavor() {
        return;
    }
    let label = dialect_cfg.base_dialect.display_label();
    let is_fixed_like = matches!(
        active_format,
        ActiveRefFormat::Fixed { .. } | ActiveRefFormat::Variable
    );
    let body_for_scan: String = if is_fixed_like {
        let ind = expanded.chars().nth(6).unwrap_or(' ');
        if matches!(ind, '*' | '/') {
            String::new()
        } else {
            expanded.chars().skip(7).collect()
        }
    } else {
        String::from(expanded)
    };
    let trimmed_after_seq: String = if is_fixed_like {
        expanded.chars().skip(6).collect()
    } else {
        String::from(expanded)
    };
    let is_chev_line =
        trimmed_after_seq.trim_start().starts_with(">>") || expanded.trim_start().starts_with(">>");

    if matches!(
        dialect_cfg.base_dialect,
        Dialect::Cobol60
            | Dialect::Cobol61
            | Dialect::Cobol61Extended
            | Dialect::Cobol65
            | Dialect::Cobol68
    ) && !is_chev_line
        && emitted.iter().any(|l| {
            matches!(
                l.indicator,
                LineIndicator::CommentAsterisk
                    | LineIndicator::CommentSlashPageEject
                    | LineIndicator::DebugD
            )
        })
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!("column-7 comment/debugging indicator does not conform to {label}"),
        ));
    }

    if !is_chev_line && emitted.iter().any(|l| l.indicator == LineIndicator::DebugD) {
        check_debug_d_line_era_gate(span, label, dialect_cfg, sink);
    }

    if !dialect_cfg.base_dialect.is_cobol85_or_earlier() {
        return;
    }

    let has_floating_star_gt =
        trimmed_after_seq.trim_start().starts_with("*>") || has_unquoted_star_gt(&body_for_scan);
    if has_floating_star_gt {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!("floating `*>` comment does not conform to {label}"),
        ));
    }

    let delegated_to_cdf = emitted
        .iter()
        .any(|l| l.code.trim_start().starts_with(">>"));
    let already_rejected = sink
        .diagnostics()
        .get(prev_diag_len..)
        .unwrap_or(&[])
        .iter()
        .any(|d| d.code == DiagnosticCode::E0009DialectUnconformable);
    if is_chev_line && !delegated_to_cdf && !already_rejected {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!("compiler directive `>>` does not conform to {label}"),
        ));
    }
}

/// Emits `Obsolete` (`COBOL-85`) or `Unconformable` (`COBOL-2002`+) diagnostics on fixed-format column-7 `D` lines.
///
/// # Arguments
///
/// * `span` - Line source span.
/// * `label` - Human-readable standard label.
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `sink` - [`DiagnosticSink`] receiving obsolete/unconformable diagnostics.
pub(super) fn check_debug_d_line_era_gate(
    span: SourceSpan,
    label: &str,
    dialect_cfg: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if matches!(
        dialect_cfg.base_dialect,
        Dialect::Cobol60
            | Dialect::Cobol61
            | Dialect::Cobol61Extended
            | Dialect::Cobol65
            | Dialect::Cobol68
    ) {
        return;
    }
    match dialect_cfg
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::DebuggingLine)
        .copied()
    {
        Some(FeatureDisposition::Obsolete) => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                format!("debugging line indicator 'D' is obsolete in {label}"),
            ));
        }
        Some(FeatureDisposition::Unconformable | FeatureDisposition::Error) => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!("column-7 debugging indicator 'D' does not conform to {label}"),
            ));
        }
        _ => {}
    }
}

/// Returns `true` if `text` contains an inline `*>` floating-comment opener outside string literals.
///
/// # Arguments
///
/// * `text` - Source code slice to inspect.
#[must_use]
pub(super) fn has_unquoted_star_gt(text: &str) -> bool {
    let mut active_quote: Option<char> = None;
    let bytes = text.as_bytes();
    for (idx, ch) in text.char_indices() {
        if let Some(q) = active_quote {
            if ch == q {
                active_quote = None;
            }
        } else if ch == DQ || ch == SQ {
            active_quote = Some(ch);
        } else if ch == '*' && bytes.get(idx + 1) == Some(&b'>') {
            return true;
        }
    }
    false
}
