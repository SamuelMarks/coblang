//! Cohesive `fixed_var` submodule for `format`.

use super::directives::parse_star_control_comment;
use super::free_auto::{strip_floating_comment_with_opts, unclosed_quote_delimiter};
use super::{
    AcuCommentMode, CommentOptions, DQ, DanglingTextCheck, DebugLinePolicy, LineIndicator,
    ListingControl, MAX_FORMAT_ERRORS_PER_FILE, MarginZone, MfCol1Comment, NormalizedLine, SQ,
};
use coblang_common::{Dialect, SourceSpan};
use coblang_diag::{
    AreaCheckMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition,
    WarningGroup,
};

/// Returns `true` when `upper` is a COBOL `END-*` statement scope terminator forbidden in Area A.
///
/// # Arguments
///
/// * `upper` - Uppercase leading token on the line.
#[must_use]
pub(super) fn is_end_scope_terminator(upper: &str) -> bool {
    matches!(
        upper,
        "END-ACCEPT"
            | "END-ADD"
            | "END-CALL"
            | "END-CHAIN"
            | "END-COMPUTE"
            | "END-DELETE"
            | "END-DISPLAY"
            | "END-DIVIDE"
            | "END-EVALUATE"
            | "END-EXEC"
            | "END-IF"
            | "END-INVOKE"
            | "END-JSON"
            | "END-MULTIPLY"
            | "END-PERFORM"
            | "END-READ"
            | "END-RECEIVE"
            | "END-RETURN"
            | "END-REWRITE"
            | "END-SEARCH"
            | "END-SEND"
            | "END-START"
            | "END-STRING"
            | "END-SUBTRACT"
            | "END-SYNC"
            | "END-TRY"
            | "END-UNSTRING"
            | "END-WAIT"
            | "END-WRITE"
            | "END-XML"
    )
}

/// Returns `true` when `upper` is a COBOL `PROCEDURE DIVISION` statement verb forbidden in Area A.
///
/// # Arguments
///
/// * `upper` - Uppercase leading token on the line.
#[must_use]
pub(super) fn is_procedure_statement_verb(upper: &str) -> bool {
    matches!(
        upper,
        "ACCEPT"
            | "ADD"
            | "CALL"
            | "CANCEL"
            | "CLOSE"
            | "COMPUTE"
            | "CONTINUE"
            | "DELETE"
            | "DISPLAY"
            | "DIVIDE"
            | "EVALUATE"
            | "EXIT"
            | "GOBACK"
            | "GO"
            | "IF"
            | "INITIALIZE"
            | "INSPECT"
            | "MERGE"
            | "MOVE"
            | "MULTIPLY"
            | "OPEN"
            | "PERFORM"
            | "READ"
            | "RELEASE"
            | "RETURN"
            | "REWRITE"
            | "SEARCH"
            | "SET"
            | "SORT"
            | "START"
            | "STOP"
            | "STRING"
            | "SUBTRACT"
            | "UNSTRING"
            | "WRITE"
    )
}

/// Emits a warning or error for an Area A / Area B placement violation according to `mode`.
///
/// # Arguments
///
/// * `mode` - Active [`AreaCheckMode`] (`Warn` or `Error`).
/// * `span` - Violating line [`SourceSpan`].
/// * `message` - Diagnostic message body.
/// * `sink` - [`DiagnosticSink`] receiving the diagnostic.
pub(super) fn emit_area_check_diagnostic(
    mode: AreaCheckMode,
    span: SourceSpan,
    message: String,
    sink: &mut DiagnosticSink,
) {
    if mode == AreaCheckMode::Error {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            message,
        ));
    } else {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0005SourceLayout,
            WarningGroup::ColumnOverflow,
            Some(span),
            message,
        ));
    }
}

/// Handles leading `*>` floating comments, `mfcomment` col-1 `*`/`/`, or `>>` directives.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `min_floating_col` - Minimum 0-based column where `*>` begins a floating comment (`6` in fixed, `0` in col-1 formats).
/// * `loc` - `(line_no, span)` pair.
/// * `opts` - `(comment_opts, debug_policy)` pair.
/// * `out` - Output [`NormalizedLine`] buffer.
pub(super) fn try_process_fixed_prefix_line(
    expanded: &str,
    min_floating_col: usize,
    loc: (u32, SourceSpan),
    opts: (CommentOptions, DebugLinePolicy),
    out: &mut Vec<NormalizedLine>,
) -> bool {
    let (line_no, span) = loc;
    let (comment_opts, debug_policy) = opts;
    if comment_opts.mf_col1 == MfCol1Comment::Enabled
        && (expanded.starts_with('*') || expanded.starts_with('/'))
    {
        let indicator = if expanded.starts_with('/') {
            LineIndicator::CommentSlashPageEject
        } else {
            LineIndicator::CommentAsterisk
        };
        let listing_control = if indicator == LineIndicator::CommentSlashPageEject {
            Some(ListingControl::PageEject)
        } else {
            parse_star_control_comment(expanded.get(1..).unwrap_or(""))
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
        return true;
    }
    let after_seq: String = expanded.chars().skip(min_floating_col).collect();
    if after_seq.trim_start().starts_with("*>") {
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::FloatingComment,
            zone: MarginZone::IndicatorArea,
            code: String::new(),
            span,
            listing_control: None,
        });
        return true;
    }
    let after_seq_trimmed = after_seq.trim_start();
    let trimmed = expanded.trim_start();
    let chevron_src = if after_seq_trimmed.starts_with(">>") {
        Some(after_seq_trimmed)
    } else if trimmed.starts_with(">>") {
        Some(trimmed)
    } else {
        None
    };
    if let Some(chev) = chevron_src {
        let is_debug_d = chev.get(2..3).is_some_and(|c| c.eq_ignore_ascii_case("D"))
            && chev
                .get(3..4)
                .is_none_or(|c| c.starts_with(char::is_whitespace));
        let (indicator, code_body) = if is_debug_d {
            let body = match debug_policy {
                DebugLinePolicy::StripDebugLines => String::new(),
                DebugLinePolicy::CompileDebugLines => {
                    strip_floating_comment_with_opts(chev.get(3..).unwrap_or(""), comment_opts.acu)
                }
            };
            (LineIndicator::DebugD, body)
        } else {
            (
                LineIndicator::NormalSpace,
                strip_floating_comment_with_opts(chev, comment_opts.acu),
            )
        };
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator,
            zone: MarginZone::AreaA,
            code: code_body,
            span,
            listing_control: None,
        });
        return true;
    }
    false
}

/// Emits `W0005SourceLayout` if columns 1–6 contain non-numeric sequence characters.
///
/// # Arguments
///
/// * `seq` - Columns 1–6 text.
/// * `span` - [`SourceSpan`] of the line.
/// * `sink` - [`DiagnosticSink`] receiving layout warnings.
pub(super) fn check_fixed_sequence_area(seq: &str, span: SourceSpan, sink: &mut DiagnosticSink) {
    if !seq.trim().is_empty() && !seq.chars().all(|c| c.is_ascii_digit() || c == ' ') {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0005SourceLayout,
            WarningGroup::Sequence,
            Some(span),
            format!("non-numeric sequence number `{}`", seq.trim()),
        ));
    }
}

/// Checks for non-comment text beyond `right_margin` (`column 72`) on a fixed-format code line.
///
/// # Arguments
///
/// * `chars` - Full character vector of the tab-expanded line.
/// * `right_margin` - Program-text right margin (`72`).
/// * `raw_body` - Columns `8..=right_margin` slice before stripping floating comments.
/// * `acu` - Active [`AcuCommentMode`].
/// * `span` - Line [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`] receiving `-Wextra` dangling-text warnings.
pub(super) fn check_fixed_dangling_text(
    chars: &[char],
    right_margin: usize,
    raw_body: &str,
    acu: AcuCommentMode,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if chars.len() <= right_margin {
        return;
    }
    if strip_floating_comment_with_opts(raw_body, acu).len() < raw_body.len() {
        return;
    }
    let tail: String = chars.get(right_margin..).unwrap_or(&[]).iter().collect();
    let tail_trimmed = tail.trim();
    if tail_trimmed.is_empty()
        || tail_trimmed.starts_with("*>")
        || (acu == AcuCommentMode::Enabled && tail_trimmed.starts_with('|'))
    {
        return;
    }
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0005SourceLayout,
        WarningGroup::DialectExtension,
        Some(span),
        format!("source text after program-text area (column {right_margin})"),
    ));
}

/// Slices a single fixed/variable-format line and resolves `'-'` continuations.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded line.
/// * `loc` - `(line_no, span)` pair.
/// * `bounds` - `(right_margin, check_dangling)` pair.
/// * `ctx` - `(dialect_cfg, comment_opts, debug_policy, format_error_count)` tuple.
/// * `cont_state` - Mutable `(last_phys_cols, continuation_count)` state.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - Diagnostic sink.
pub(super) fn process_fixed_line(
    expanded: &str,
    loc: (u32, SourceSpan),
    bounds: (usize, DanglingTextCheck),
    ctx: (&DialectConfig, CommentOptions, DebugLinePolicy, &mut u8),
    cont_state: &mut (usize, usize),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) {
    let (line_no, span) = loc;
    let (right_margin, check_dangling) = bounds;
    let (dialect_cfg, comment_opts, debug_policy, format_errors) = ctx;
    if try_process_fixed_prefix_line(expanded, 6, loc, (comment_opts, debug_policy), out) {
        return;
    }
    let chars: Vec<char> = expanded.chars().collect();
    let seq: String = chars.iter().take(6).collect();
    check_fixed_sequence_area(&seq, span, sink);

    let Some(&ind_ch) = chars.get(6) else {
        out.push(NormalizedLine {
            line_no,
            sequence: seq,
            indicator: LineIndicator::NormalSpace,
            zone: MarginZone::SequenceArea,
            code: String::new(),
            span,
            listing_control: None,
        });
        return;
    };

    let body_end = if ind_ch == '$' {
        chars.len()
    } else {
        chars.len().min(right_margin)
    };
    let raw_body: String = chars.get(7..body_end).unwrap_or(&[]).iter().collect();
    let Some(indicator) = classify_fixed_indicator(
        ind_ch,
        &raw_body,
        comment_opts.acu,
        format_errors,
        span,
        sink,
    ) else {
        return;
    };

    dispatch_fixed_indicator(
        indicator,
        (line_no, span, seq),
        (&chars, &raw_body, right_margin, check_dangling),
        (dialect_cfg, comment_opts, debug_policy),
        cont_state,
        out,
        sink,
    );
}

/// Classifies a fixed-format column-7 indicator character, emitting capped format errors when invalid.
///
/// # Arguments
///
/// * `ind_ch` - Character at column 7.
/// * `raw_body` - Columns `8..` slice following the indicator column.
/// * `acu` - Active [`AcuCommentMode`].
/// * `format_errors` - Mutable counter of format errors emitted in the current file.
/// * `span` - Line [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn classify_fixed_indicator(
    ind_ch: char,
    raw_body: &str,
    acu: AcuCommentMode,
    format_errors: &mut u8,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> Option<LineIndicator> {
    match ind_ch {
        ' ' => Some(LineIndicator::NormalSpace),
        '*' => Some(LineIndicator::CommentAsterisk),
        '/' => Some(LineIndicator::CommentSlashPageEject),
        'D' | 'd' => Some(LineIndicator::DebugD),
        '-' => Some(LineIndicator::ContinuationHyphen),
        '$' if acu == AcuCommentMode::Enabled => Some(LineIndicator::CommentAsterisk),
        '$' if starts_with_vendor_directive_keyword(raw_body) => {
            Some(LineIndicator::VendorDirectiveDollar)
        }
        other => {
            if *format_errors < MAX_FORMAT_ERRORS_PER_FILE {
                *format_errors += 1;
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    format!("invalid indicator '{other}' at column 7"),
                ));
                if *format_errors == MAX_FORMAT_ERRORS_PER_FILE {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0001Preprocessor,
                        None,
                        String::from(
                            "too many format errors in file, skip output of further errors",
                        ),
                    ));
                }
            }
            None
        }
    }
}

/// Appends a comment/continuation/stripped-debug [`NormalizedLine`] carrying empty `code`.
///
/// # Arguments
///
/// * `hdr` - `(line_no, span, sequence)` tuple.
/// * `indicator` - [`LineIndicator`] of the line.
/// * `zone` - [`MarginZone`] of the line.
/// * `listing_control` - Optional [`ListingControl`] metadata.
/// * `out` - Output [`NormalizedLine`] buffer.
pub(super) fn push_indicator_only_line(
    hdr: (u32, SourceSpan, String),
    indicator: LineIndicator,
    zone: MarginZone,
    listing_control: Option<ListingControl>,
    out: &mut Vec<NormalizedLine>,
) {
    out.push(NormalizedLine {
        line_no: hdr.0,
        sequence: hdr.2,
        indicator,
        zone,
        code: String::new(),
        span: hdr.1,
        listing_control,
    });
}

/// Dispatches a classified fixed-format line (`*`, `/`, `D`, `$`, `-`, or `' '`) into `out`.
///
/// # Arguments
///
/// * `indicator` - Validated [`LineIndicator`].
/// * `hdr` - `(line_no, span, sequence)` tuple.
/// * `body_ctx` - `(chars, raw_body, right_margin, check_dangling)` tuple.
/// * `opts` - `(dialect_cfg, comment_opts, debug_policy)` tuple.
/// * `cont_state` - Mutable `(last_phys_cols, continuation_count)` state.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`].
pub(super) fn dispatch_fixed_indicator(
    indicator: LineIndicator,
    hdr: (u32, SourceSpan, String),
    body_ctx: (&[char], &str, usize, DanglingTextCheck),
    opts: (&DialectConfig, CommentOptions, DebugLinePolicy),
    cont_state: &mut (usize, usize),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) {
    let (line_no, span, seq) = hdr;
    let (chars, raw_body, right_margin, check_dangling) = body_ctx;
    let (dialect_cfg, comment_opts, debug_policy) = opts;

    if matches!(
        indicator,
        LineIndicator::CommentAsterisk | LineIndicator::CommentSlashPageEject
    ) {
        let ctrl = if indicator == LineIndicator::CommentSlashPageEject {
            Some(ListingControl::PageEject)
        } else {
            parse_star_control_comment(raw_body)
        };
        push_indicator_only_line(
            (line_no, span, seq),
            indicator,
            MarginZone::IndicatorArea,
            ctrl,
            out,
        );
        return;
    }

    if check_dangling == DanglingTextCheck::Enabled
        && indicator != LineIndicator::VendorDirectiveDollar
    {
        check_fixed_dangling_text(chars, right_margin, raw_body, comment_opts.acu, span, sink);
    }

    match indicator {
        LineIndicator::ContinuationHyphen => {
            let pad_limit = if right_margin == usize::MAX {
                250
            } else {
                right_margin
            };
            apply_fixed_continuation(
                raw_body,
                pad_limit,
                span,
                (Some(dialect_cfg), comment_opts.acu),
                cont_state,
                out,
                sink,
            );
            push_indicator_only_line(
                (line_no, span, seq),
                indicator,
                MarginZone::AreaB,
                None,
                out,
            );
        }
        LineIndicator::VendorDirectiveDollar => {
            let code_body = strip_floating_comment_with_opts(raw_body, comment_opts.acu);
            out.push(NormalizedLine {
                line_no,
                sequence: seq,
                indicator,
                zone: MarginZone::AreaA,
                code: code_body,
                span,
                listing_control: None,
            });
        }
        LineIndicator::DebugD if debug_policy == DebugLinePolicy::StripDebugLines => {
            push_indicator_only_line(
                (line_no, span, seq),
                indicator,
                MarginZone::IndicatorArea,
                None,
                out,
            );
        }
        _ => {
            push_fixed_code_line(
                (line_no, span, seq),
                indicator,
                raw_body,
                comment_opts.acu,
                cont_state,
                out,
            );
        }
    }
}

/// Emits a normal or compiled-debug fixed-format code line (or Area A/B `$` vendor directive).
///
/// # Arguments
///
/// * `hdr` - `(line_no, span, sequence)` tuple.
/// * `indicator` - [`LineIndicator`] (`NormalSpace` or `DebugD`).
/// * `raw_body` - Columns `8..=right_margin` text before comment stripping.
/// * `acu` - Active [`AcuCommentMode`].
/// * `cont_state` - Mutable `(last_phys_cols, continuation_count)` state.
/// * `out` - Output [`NormalizedLine`] buffer.
pub(super) fn push_fixed_code_line(
    hdr: (u32, SourceSpan, String),
    indicator: LineIndicator,
    raw_body: &str,
    acu: AcuCommentMode,
    cont_state: &mut (usize, usize),
    out: &mut Vec<NormalizedLine>,
) {
    let (line_no, span, seq) = hdr;
    let code_body = strip_floating_comment_with_opts(raw_body, acu);
    if acu == AcuCommentMode::Disabled
        && let Some(dollar_rest) = extract_inline_vendor_directive(&code_body)
    {
        out.push(NormalizedLine {
            line_no,
            sequence: seq,
            indicator: LineIndicator::VendorDirectiveDollar,
            zone: MarginZone::AreaA,
            code: String::from(dollar_rest),
            span,
            listing_control: None,
        });
        return;
    }
    if !code_body.trim().is_empty() {
        *cont_state = (code_body.chars().count(), 0);
    }
    let zone = if code_body.chars().take(4).any(|c| c != ' ') {
        MarginZone::AreaA
    } else {
        MarginZone::AreaB
    };
    out.push(NormalizedLine {
        line_no,
        sequence: seq,
        indicator,
        zone,
        code: code_body,
        span,
        listing_control: None,
    });
}

/// Returns `true` if `after_dollar` immediately starts a `$SET`/`$DISPLAY`/`$XFD`/`$IF` vendor keyword.
///
/// # Arguments
///
/// * `after_dollar` - Text immediately following `'$'` without leading whitespace.
#[must_use]
pub(super) fn starts_with_vendor_directive_keyword(after_dollar: &str) -> bool {
    let kw_len = after_dollar
        .find(|c: char| !c.is_ascii_alphabetic() && c != '-')
        .unwrap_or(after_dollar.len());
    let kw = after_dollar.get(..kw_len).unwrap_or("");
    matches!(
        kw.to_ascii_uppercase().as_str(),
        "SET" | "DISPLAY" | "XFD" | "IF" | "ELSE" | "ELIF" | "END" | "REGION" | "END-REGION"
    )
}

/// Recognizes `$SET`, `$DISPLAY`, `$XFD`, `$IF`, `$ELSE`, `$ELIF`, and `$END` written in Area A/B.
///
/// # Arguments
///
/// * `code_body` - Uncommented code slice starting at column 8 (or free-form start).
#[must_use]
pub(super) fn extract_inline_vendor_directive(code_body: &str) -> Option<&str> {
    let after_dollar = code_body.trim_start().strip_prefix('$')?;
    starts_with_vendor_directive_keyword(after_dollar).then_some(after_dollar)
}

/// Joins a fixed-form `'-'` continuation line (`raw_cont_body`) onto the preceding active code line.
///
/// # Arguments
///
/// * `raw_cont_body` - Columns `8..=right_margin` text BEFORE comment stripping.
/// * `right_margin` - Fixed-form text ceiling (`72` or `250`).
/// * `span` - [`SourceSpan`] of the continuation line.
/// * `opts` - `(optional_dialect_cfg, acu_comment_mode)` pair (`Some` enables word-continuation diagnostics).
/// * `cont_state` - Mutable `(prev_phys_cols, continuation_count)` state.
/// * `out` - Output [`NormalizedLine`] slice.
/// * `sink` - [`DiagnosticSink`] receiving continuation diagnostics.
pub(super) fn apply_fixed_continuation(
    raw_cont_body: &str,
    right_margin: usize,
    span: SourceSpan,
    opts: (Option<&DialectConfig>, AcuCommentMode),
    cont_state: &mut (usize, usize),
    out: &mut [NormalizedLine],
    sink: &mut DiagnosticSink,
) {
    let (dialect_opt, acu) = opts;
    let Some(prev) = out
        .iter_mut()
        .rev()
        .find(|l| l.indicator != LineIndicator::VendorDirectiveDollar && !l.code.trim().is_empty())
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("continuation line `-` has no preceding statement line"),
        ));
        return;
    };

    let trimmed_raw = raw_cont_body.trim_start();
    if let Some(open_q) = unclosed_quote_delimiter(&prev.code) {
        let Some(after_q) = trimmed_raw.strip_prefix(open_q) else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                format!("continued string literal must begin with `{open_q}` in Area B"),
            ));
            return;
        };
        let target_width = right_margin.saturating_sub(7);
        for _ in cont_state.0..target_width {
            prev.code.push(' ');
        }
        prev.code.push_str(after_q);
        prev.code = strip_floating_comment_with_opts(&prev.code, acu);
        cont_state.0 = raw_cont_body.chars().count();
    } else if cont_state.0 == right_margin.saturating_sub(7)
        && ((prev.code.ends_with(DQ) && trimmed_raw.starts_with(r#""""#))
            || (prev.code.ends_with(SQ) && trimmed_raw.starts_with("''")))
    {
        prev.code.push_str(trimmed_raw.get(1..).unwrap_or(""));
        prev.code = strip_floating_comment_with_opts(&prev.code, acu);
        cont_state.0 = raw_cont_body.chars().count();
    } else {
        if let Some(dcfg) = dialect_opt {
            emit_word_continuation_warning(dcfg, span, sink);
        }
        let clean_cont = strip_floating_comment_with_opts(raw_cont_body, acu);
        let trimmed_prev = prev.code.trim_end().len();
        prev.code.truncate(trimmed_prev);
        prev.code.push_str(clean_cont.trim_start());
        cont_state.0 = clean_cont.chars().count();
    }
}

/// Emits a `word-continuation` warning when configured as `Archaic` or `Warning` in `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `span` - Continuation line [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn emit_word_continuation_warning(
    dialect_cfg: &DialectConfig,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let disp = dialect_cfg
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::WordContinuation)
        .copied()
        .unwrap_or(FeatureDisposition::Ok);
    match disp {
        FeatureDisposition::Archaic => {
            let std_label = match dialect_cfg.base_dialect {
                Dialect::Cobol2014 => "COBOL 2014",
                Dialect::Cobol2023 => "COBOL 2023",
                other => other.as_str(),
            };
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0001Archaic,
                WarningGroup::Obsolete,
                Some(span),
                format!("continuation of COBOL words is archaic in {std_label}"),
            ));
        }
        FeatureDisposition::Warning => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from("continuation of COBOL words used"),
            ));
        }
        _ => {}
    }
}

/// Joins a column-1 `'-'` continuation line in `COBOLX` or `TERMINAL` format without space padding.
///
/// # Arguments
///
/// * `raw_after_dash` - Text after column-1 `'-'` before comment stripping.
/// * `acu` - Active [`AcuCommentMode`].
/// * `span` - Continuation line [`SourceSpan`].
/// * `out` - Output [`NormalizedLine`] slice.
/// * `sink` - [`DiagnosticSink`].
pub(super) fn apply_unpadded_continuation(
    raw_after_dash: &str,
    acu: AcuCommentMode,
    span: SourceSpan,
    out: &mut [NormalizedLine],
    sink: &mut DiagnosticSink,
) {
    let Some(prev) = out
        .iter_mut()
        .rev()
        .find(|l| l.indicator != LineIndicator::VendorDirectiveDollar && !l.code.trim().is_empty())
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("continuation line `-` has no preceding statement line"),
        ));
        return;
    };
    let trimmed_raw = raw_after_dash.trim_start();
    if let Some(open_q) = unclosed_quote_delimiter(&prev.code) {
        let Some(after_q) = trimmed_raw.strip_prefix(open_q) else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                format!("continued string literal must begin with `{open_q}` in Area B"),
            ));
            return;
        };
        prev.code.push_str(after_q);
        prev.code = strip_floating_comment_with_opts(&prev.code, acu);
    } else {
        let clean = strip_floating_comment_with_opts(raw_after_dash, acu);
        let trimmed_prev = prev.code.trim_end().len();
        prev.code.truncate(trimmed_prev);
        prev.code.push_str(clean.trim_start());
    }
}
