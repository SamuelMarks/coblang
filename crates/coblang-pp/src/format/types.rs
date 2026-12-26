//! Cohesive `types` submodule for `format`.

use super::directives::{
    check_fixed_area_placement, detect_areacheck_directive, detect_inline_format_directive,
    detect_push_pop_source_format, expand_tabs_with_stops, has_fixed_sequence_digits,
    parse_standalone_listing_directive, try_consume_set_sourceformat, try_consume_source_directive,
};
use super::fixed_var::process_fixed_line;
use super::free_auto::{
    check_format_line_era_gates, process_cobolx_line, process_free_line, process_terminal_line,
    try_process_auto_col7_indicator, unclosed_quote_delimiter,
};
use super::{
    ActiveRefFormat, AcuCommentMode, AutoDetectProfile, BlockCommentState, CommentOptions,
    DanglingTextCheck, DebugLinePolicy, DivPhase, FormatMetaState, FormatStackOp, LineIndicator,
    MAX_FIXED_LINE_BYTES, MarginZone, MfCol1Comment, NormalizedLine, PrevQuoteState,
};
use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, SourceFormat, SourceSpan,
};
use coblang_diag::dialect_conf::SourceFormatVariant;
use coblang_diag::{
    AreaCheckMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition,
    RelaxedSyntaxMode, SourceFile, WarningGroup,
};

/// Normalizes a [`SourceFile`] into [`NormalizedLine`] records, resolving continuations and format switches.
///
/// # Arguments
///
/// * `file` - Registered [`SourceFile`] to normalize.
/// * `initial_format` - Requested [`SourceFormat`] (`Fixed`, `Free`, or `Auto`).
/// * `dialect_cfg` - Active [`DialectConfig`] providing `tab_width` and `text_column`.
/// * `debug_policy` - Policy governing debugging indicator lines.
/// * `expansion_id` - Active [`ExpansionId`] (`ExpansionId::ROOT` for primary files).
/// * `sink` - [`DiagnosticSink`] receiving sequence/margin/continuation diagnostics.
#[must_use]
pub fn normalize_file(
    file: &SourceFile,
    initial_format: SourceFormat,
    dialect_cfg: &DialectConfig,
    debug_policy: DebugLinePolicy,
    expansion_id: ExpansionId,
    sink: &mut DiagnosticSink,
) -> Vec<NormalizedLine> {
    normalize_text(
        file.id(),
        file.content(),
        initial_format,
        dialect_cfg,
        debug_policy,
        expansion_id,
        sink,
    )
}

/// Resolves initial [`ActiveRefFormat`] from `initial_format` and `dialect_cfg`.
///
/// # Arguments
///
/// * `content` - Raw UTF-8 source text.
/// * `initial_format` - CLI/caller [`SourceFormat`].
/// * `dialect_cfg` - Active [`DialectConfig`].
#[must_use]
pub(super) fn resolve_initial_ref_format(
    content: &str,
    initial_format: SourceFormat,
    dialect_cfg: &DialectConfig,
) -> ActiveRefFormat {
    let default_right = dialect_cfg.text_column as usize;
    let free_for_dialect = if matches!(
        dialect_cfg.base_dialect,
        Dialect::MicroFocus | Dialect::XOpen
    ) {
        ActiveRefFormat::XOpenFree
    } else {
        ActiveRefFormat::IsoFree
    };
    match dialect_cfg.format_variant {
        SourceFormatVariant::Fixed | SourceFormatVariant::Cobol85 | SourceFormatVariant::Crt => {
            ActiveRefFormat::Fixed {
                right_margin: default_right,
            }
        }
        SourceFormatVariant::XCard => ActiveRefFormat::Fixed { right_margin: 255 },
        SourceFormatVariant::Variable => ActiveRefFormat::Variable,
        SourceFormatVariant::IsoFree => free_for_dialect,
        SourceFormatVariant::XOpen => ActiveRefFormat::XOpenFree,
        SourceFormatVariant::CobolX => ActiveRefFormat::CobolX,
        SourceFormatVariant::Terminal => ActiveRefFormat::Terminal,
        SourceFormatVariant::Auto => {
            detect_initial_format(content, default_right, AutoDetectProfile::GnuStrict)
        }
        SourceFormatVariant::Default => {
            match dialect_cfg.source_format_override.unwrap_or(initial_format) {
                SourceFormat::Fixed => ActiveRefFormat::Fixed {
                    right_margin: default_right,
                },
                SourceFormat::Free => free_for_dialect,
                SourceFormat::Auto => {
                    detect_initial_format(content, default_right, AutoDetectProfile::GcobolExtended)
                }
            }
        }
    }
}

/// Resolves [`CommentOptions`] (`mfcomment` and `acucomment`) from `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Active [`DialectConfig`].
#[must_use]
pub(super) fn resolve_comment_options(dialect_cfg: &DialectConfig) -> CommentOptions {
    let is_enabled = |key: coblang_diag::FeatureRuleKey| {
        dialect_cfg.feature_rules.get(&key).is_some_and(|d| {
            matches!(
                d,
                FeatureDisposition::Ok | FeatureDisposition::Warning | FeatureDisposition::Archaic
            )
        })
    };
    CommentOptions {
        mf_col1: if is_enabled(coblang_diag::FeatureRuleKey::Mfcomment) {
            MfCol1Comment::Enabled
        } else {
            MfCol1Comment::Disabled
        },
        acu: if is_enabled(coblang_diag::FeatureRuleKey::Acucomment) {
            AcuCommentMode::Enabled
        } else {
            AcuCommentMode::Disabled
        },
    }
}

/// Normalizes raw `content` associated with `file_id` into [`NormalizedLine`] records.
///
/// # Arguments
///
/// * `file_id` - Owning [`FileId`] in `SourceMap`.
/// * `content` - Raw UTF-8 source text.
/// * `initial_format` - Requested [`SourceFormat`] (`Fixed`, `Free`, or `Auto`).
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `debug_policy` - Policy governing debugging indicator lines.
/// * `expansion_id` - Active [`ExpansionId`].
/// * `sink` - [`DiagnosticSink`] receiving layout diagnostics.
#[must_use]
pub fn normalize_text(
    file_id: FileId,
    content: &str,
    initial_format: SourceFormat,
    dialect_cfg: &DialectConfig,
    debug_policy: DebugLinePolicy,
    expansion_id: ExpansionId,
    sink: &mut DiagnosticSink,
) -> Vec<NormalizedLine> {
    let default_right_col = dialect_cfg.text_column as usize;
    let enabled_area_check = if dialect_cfg.format_variant == SourceFormatVariant::Cobol85
        || dialect_cfg.relaxed_syntax == RelaxedSyntaxMode::Strict
    {
        AreaCheckMode::Error
    } else {
        AreaCheckMode::Warn
    };
    let mut meta = FormatMetaState {
        active_format: resolve_initial_ref_format(content, initial_format, dialect_cfg),
        format_stack: Vec::new(),
        active_area_check: dialect_cfg.area_check,
        enabled_area_check,
        block_comment: BlockCommentState::Outside,
        format_error_count: 0,
    };
    let comment_opts = resolve_comment_options(dialect_cfg);

    let mut out: Vec<NormalizedLine> = Vec::new();
    let mut byte_cursor: u32 = 0;
    let mut active_debug = debug_policy;
    let mut prev_was_debugging = false;
    let mut div_phase = DivPhase::Ident;
    let mut fixed_cont_state: (usize, usize) = (0, 0);
    let mut free_dash_span: Option<SourceSpan> = None;

    for (idx, raw_segment) in content.split_terminator('\u{000a}').enumerate() {
        let seg_len = u32::try_from(raw_segment.len()).unwrap_or(u32::MAX);
        let raw_clean = raw_segment.strip_suffix('\u{000d}').unwrap_or(raw_segment);
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let line_span = SourceSpan::new(
            file_id,
            ByteOffset::new(byte_cursor),
            ByteLength::new(u32::try_from(raw_clean.len()).unwrap_or(0)),
            expansion_id,
        );
        byte_cursor = byte_cursor.saturating_add(seg_len).saturating_add(1);

        let clean_line = enforce_line_byte_limit(raw_clean, line_span, sink);
        if try_consume_conflict_marker(clean_line, (line_no, line_span), &mut out, sink) {
            continue;
        }
        let expanded =
            expand_tabs_with_stops(clean_line, dialect_cfg.tab_width, &dialect_cfg.tab_stops);
        let gate_snap = (meta.active_format, out.len(), sink.diagnostics().len());
        let was_in_block = meta.block_comment == BlockCommentState::Inside;

        if try_consume_format_meta_line(
            &expanded,
            (line_no, line_span),
            (default_right_col, dialect_cfg, comment_opts),
            &mut meta,
            &mut out,
            sink,
        ) {
            if !was_in_block {
                check_format_line_era_gates(
                    &expanded,
                    gate_snap,
                    &out,
                    line_span,
                    dialect_cfg,
                    sink,
                );
            }
            continue;
        }

        let prev_quote = check_prev_fixed_quote(div_phase, meta.active_format, dialect_cfg, &out);
        let prev_code_idx = last_nonblank_code_index(&out);
        dispatch_line_by_format(
            &expanded,
            (line_no, line_span),
            (&mut meta, dialect_cfg, comment_opts, active_debug),
            (&mut fixed_cont_state, &mut free_dash_span),
            &mut out,
            sink,
        );
        check_format_line_era_gates(&expanded, gate_snap, &out, line_span, dialect_cfg, sink);

        let current_code_idx = last_nonblank_code_index(&out);
        if let Some(last) = current_code_idx
            .filter(|_| current_code_idx != prev_code_idx)
            .and_then(|idx_last| out.get(idx_last))
        {
            post_process_normalized_tail(
                last,
                prev_quote,
                meta.active_format,
                debug_policy,
                (&mut active_debug, &mut prev_was_debugging),
                &mut div_phase,
                (meta.active_area_check, sink),
            );
        }
    }

    if !content.is_empty() && !content.ends_with('\u{000a}') {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0005SourceLayout,
            WarningGroup::Sequence,
            out.last().map(|l| l.span),
            String::from("line not terminated by a newline"),
        ));
    }
    out
}

/// Truncates physical source lines exceeding `512` bytes and emits a truncation warning.
///
/// # Arguments
///
/// * `raw_clean` - CR/LF-stripped physical source line.
/// * `span` - Line [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`] receiving overflow warnings.
pub(super) fn enforce_line_byte_limit<'a>(
    raw_clean: &'a str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> &'a str {
    if raw_clean.len() > MAX_FIXED_LINE_BYTES {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0005SourceLayout,
            WarningGroup::Others,
            Some(span),
            format!("source text exceeds {MAX_FIXED_LINE_BYTES} bytes, will be truncated"),
        ));
        let boundary = raw_clean.floor_char_boundary(MAX_FIXED_LINE_BYTES);
        return raw_clean.get(..boundary).unwrap_or(raw_clean);
    }
    raw_clean
}

/// Returns the index of the most recent [`NormalizedLine`] containing non-whitespace COBOL code.
///
/// # Arguments
///
/// * `out` - Normalized line slice.
#[must_use]
pub(super) fn last_nonblank_code_index(out: &[NormalizedLine]) -> Option<usize> {
    out.iter().rposition(|l| {
        l.indicator != LineIndicator::VendorDirectiveDollar && !l.code.trim().is_empty()
    })
}

/// Detects column-1 VCS conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`) and emits an error.
///
/// # Arguments
///
/// * `clean_line` - CR/LF-stripped physical source line.
/// * `loc` - `(line_no, line_span)` pair.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`] receiving conflict-marker errors.
pub(super) fn try_consume_conflict_marker(
    clean_line: &str,
    loc: (u32, SourceSpan),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) -> bool {
    let is_marker = (clean_line.starts_with("<<<<<<<")
        || clean_line.starts_with("=======")
        || clean_line.starts_with(">>>>>>>"))
        && clean_line
            .as_bytes()
            .get(7)
            .is_none_or(u8::is_ascii_whitespace);
    if !is_marker {
        return false;
    }
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(loc.1),
        String::from("version control conflict marker in file"),
    ));
    out.push(NormalizedLine {
        line_no: loc.0,
        sequence: String::new(),
        indicator: LineIndicator::NormalSpace,
        zone: MarginZone::FreeFlow,
        code: String::new(),
        span: loc.1,
        listing_control: None,
    });
    true
}

/// Consumes block comments, `>>PUSH/POP`, `>>SOURCE`, `$SET`/`>>SET SOURCEFORMAT`, `AREACHECK`, and listing directives.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded line.
/// * `loc` - `(line_no, line_span)` pair.
/// * `ctx` - `(default_right_col, dialect_cfg, comment_opts)` tuple.
/// * `meta` - Mutable [`FormatMetaState`].
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`] receiving directive validation diagnostics.
pub(super) fn try_consume_format_meta_line(
    expanded: &str,
    loc: (u32, SourceSpan),
    ctx: (usize, &DialectConfig, CommentOptions),
    meta: &mut FormatMetaState,
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) -> bool {
    let (default_right_col, dialect_cfg, comment_opts) = ctx;
    let trimmed_lead = expanded.trim_start();
    let was_outside_block = meta.block_comment == BlockCommentState::Outside;
    if try_consume_block_comment(trimmed_lead, loc, &mut meta.block_comment, out) {
        if was_outside_block && dialect_cfg.is_strict_standard_cobol() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(loc.1),
                format!(
                    "`*<< ... *>>` block comment does not conform to {}",
                    dialect_cfg.base_dialect.display_label()
                ),
            ));
        }
        return true;
    }
    if let Some(stack_op) = detect_push_pop_source_format(trimmed_lead) {
        match stack_op {
            FormatStackOp::Push => meta.format_stack.push(meta.active_format),
            FormatStackOp::Pop => {
                if let Some(prev_fmt) = meta.format_stack.pop() {
                    meta.active_format = prev_fmt;
                }
            }
        }
        return true;
    }
    if let Some(area_override) = detect_areacheck_directive(expanded, meta.enabled_area_check) {
        meta.active_area_check = area_override;
        return true;
    }
    if try_consume_set_sourceformat(
        expanded,
        loc,
        (default_right_col, dialect_cfg),
        meta,
        out,
        sink,
    ) {
        return true;
    }
    if try_consume_source_directive(
        expanded,
        loc,
        (default_right_col, dialect_cfg),
        meta,
        out,
        sink,
    ) {
        return true;
    }
    if let Some((switched, area_override)) =
        detect_inline_format_directive(expanded, default_right_col, dialect_cfg)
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
        return true;
    }
    if let Some(ctrl) =
        parse_standalone_listing_directive(expanded, meta.active_format, comment_opts)
    {
        out.push(NormalizedLine {
            line_no: loc.0,
            sequence: String::new(),
            indicator: LineIndicator::CommentSlashPageEject,
            zone: MarginZone::IndicatorArea,
            code: String::new(),
            span: loc.1,
            listing_control: Some(ctrl),
        });
        return true;
    }
    false
}

/// Checks whether the preceding non-empty fixed/col-1 line outside `IDENTIFICATION DIVISION`
/// and `COBOL-60`..=`COBOL-68` `NOTE` commentary left an unclosed quote.
///
/// # Arguments
///
/// * `div_phase` - Current [`DivPhase`].
/// * `active_format` - Active [`ActiveRefFormat`].
/// * `dialect_cfg` - Active [`DialectConfig`].
/// * `out` - Already normalized lines.
#[must_use]
pub(super) fn check_prev_fixed_quote(
    div_phase: DivPhase,
    active_format: ActiveRefFormat,
    dialect_cfg: &DialectConfig,
    out: &[NormalizedLine],
) -> PrevQuoteState {
    if !matches!(div_phase, DivPhase::Ident | DivPhase::IdentComment)
        && matches!(
            active_format,
            ActiveRefFormat::Fixed { .. }
                | ActiveRefFormat::Variable
                | ActiveRefFormat::CobolX
                | ActiveRefFormat::Terminal
        )
        && out
            .iter()
            .rev()
            .find(|l| {
                l.indicator != LineIndicator::VendorDirectiveDollar && !l.code.trim().is_empty()
            })
            .is_some_and(|prev| {
                !(div_phase == DivPhase::Procedure
                    && dialect_cfg.reserved_words.contains("NOTE")
                    && is_fixed_line_in_note_commentary(out))
                    && unclosed_quote_delimiter(&prev.code).is_some()
            })
    {
        PrevQuoteState::Unclosed
    } else {
        PrevQuoteState::Closed
    }
}

/// Checks whether the trailing non-empty code line in `out` lies inside a fixed-format `NOTE` sentence or paragraph.
///
/// # Arguments
///
/// * `out` - Already normalized lines up to the previous line.
#[must_use]
pub(super) fn is_fixed_line_in_note_commentary(out: &[NormalizedLine]) -> bool {
    let non_empty: Vec<&NormalizedLine> =
        out.iter().filter(|l| !l.code.trim().is_empty()).collect();
    if non_empty
        .last()
        .is_some_and(|last| starts_with_note_verb(&last.code))
    {
        return true;
    }
    if let Some(area_a_pos) = non_empty.iter().rposition(|l| l.zone == MarginZone::AreaA) {
        let hdr = non_empty.get(area_a_pos).map_or("", |l| l.code.as_str());
        let is_para_hdr = !hdr.to_ascii_uppercase().contains("SECTION")
            && !hdr.to_ascii_uppercase().contains("DIVISION");
        if is_para_hdr
            && non_empty
                .get(area_a_pos + 1)
                .is_some_and(|first_body| starts_with_note_verb(&first_body.code))
        {
            return true;
        }
    }
    for &line in non_empty.iter().rev().skip(1) {
        if line.zone == MarginZone::AreaA || line.code.trim_end().ends_with('.') {
            break;
        }
        if starts_with_note_verb(&line.code) {
            return true;
        }
    }
    false
}

/// Returns `true` when `code` begins with the standalone keyword `NOTE`.
///
/// # Arguments
///
/// * `code` - Normalized line code slice.
#[must_use]
pub(super) fn starts_with_note_verb(code: &str) -> bool {
    let trimmed = code.trim_start();
    trimmed
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("NOTE"))
        && trimmed
            .get(4..5)
            .is_none_or(|c| c.starts_with(char::is_whitespace) || c == ".")
}

/// Dispatches a non-meta line to its active reference-format normalizer.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `loc` - `(line_no, line_span)` pair.
/// * `env` - `(meta, dialect_cfg, comment_opts, active_debug)` tuple.
/// * `cont` - `(fixed_cont_state, free_dash_span)` continuation state.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`] receiving layout diagnostics.
pub(super) fn dispatch_line_by_format(
    expanded: &str,
    loc: (u32, SourceSpan),
    env: (
        &mut FormatMetaState,
        &DialectConfig,
        CommentOptions,
        DebugLinePolicy,
    ),
    cont: (&mut (usize, usize), &mut Option<SourceSpan>),
    out: &mut Vec<NormalizedLine>,
    sink: &mut DiagnosticSink,
) {
    let (meta, dialect_cfg, comment_opts, active_debug) = env;
    let (fixed_cont_state, free_dash_span) = cont;
    let max_lit_len = dialect_cfg.max_literal_length as usize;
    match meta.active_format {
        ActiveRefFormat::Fixed { right_margin } => {
            process_fixed_line(
                expanded,
                loc,
                (right_margin, DanglingTextCheck::Enabled),
                (
                    dialect_cfg,
                    comment_opts,
                    active_debug,
                    &mut meta.format_error_count,
                ),
                fixed_cont_state,
                out,
                sink,
            );
        }
        ActiveRefFormat::Variable => {
            process_fixed_line(
                expanded,
                loc,
                (usize::MAX, DanglingTextCheck::Disabled),
                (
                    dialect_cfg,
                    comment_opts,
                    active_debug,
                    &mut meta.format_error_count,
                ),
                fixed_cont_state,
                out,
                sink,
            );
        }
        ActiveRefFormat::CobolX => {
            process_cobolx_line(expanded, loc, (comment_opts, active_debug), out, sink);
        }
        ActiveRefFormat::Terminal => {
            process_terminal_line(expanded, loc, (comment_opts, active_debug), out, sink);
        }
        ActiveRefFormat::AutoExtended => {
            if !try_process_auto_col7_indicator(
                expanded,
                loc,
                (comment_opts, active_debug),
                fixed_cont_state,
                out,
                sink,
            ) {
                process_free_line(
                    expanded,
                    loc,
                    (ActiveRefFormat::AutoExtended, comment_opts, active_debug),
                    (max_lit_len, free_dash_span),
                    out,
                    sink,
                );
                fixed_cont_state.0 = expanded.chars().count().saturating_sub(7);
            }
        }
        ActiveRefFormat::IsoFree | ActiveRefFormat::XOpenFree => {
            process_free_line(
                expanded,
                loc,
                (meta.active_format, comment_opts, active_debug),
                (max_lit_len, free_dash_span),
                out,
                sink,
            );
        }
    }
}

/// Emits unclosed-literal continuation errors, updates debug mode, and checks Area A/B placement.
///
/// # Arguments
///
/// * `last` - Newly pushed non-blank [`NormalizedLine`].
/// * `prev_quote` - Whether the preceding line left an unclosed string quote.
/// * `active_format` - Active [`ActiveRefFormat`].
/// * `debug_policy` - Base [`DebugLinePolicy`].
/// * `debug_state` - Mutable `(active_debug, prev_was_debugging)` state.
/// * `div_phase` - Mutable [`DivPhase`] tracker.
/// * `area_and_sink` - `(area_check_mode, sink)` pair.
pub(super) fn post_process_normalized_tail(
    last: &NormalizedLine,
    prev_quote: PrevQuoteState,
    active_format: ActiveRefFormat,
    debug_policy: DebugLinePolicy,
    debug_state: (&mut DebugLinePolicy, &mut bool),
    div_phase: &mut DivPhase,
    area_and_sink: (AreaCheckMode, &mut DiagnosticSink),
) {
    let (active_debug, prev_was_debugging) = debug_state;
    let (area_check, sink) = area_and_sink;
    if prev_quote == PrevQuoteState::Unclosed {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(last.span),
            String::from("continuation character `-` expected in column 7"),
        ));
    }
    update_active_debug_policy(&last.code, debug_policy, active_debug, prev_was_debugging);
    if matches!(
        active_format,
        ActiveRefFormat::Fixed { .. }
            | ActiveRefFormat::Variable
            | ActiveRefFormat::CobolX
            | ActiveRefFormat::Terminal
    ) {
        check_fixed_area_placement(
            last.zone, &last.code, div_phase, area_check, last.span, sink,
        );
    }
}

/// Consumes a `*<< ... *>>` block-comment line when active or starting, returning `true` if consumed.
///
/// # Arguments
///
/// * `trimmed_lead` - Leading-whitespace-trimmed line slice.
/// * `loc` - `(line_no, line_span)` pair.
/// * `block_comment` - Mutable multi-line block comment state.
/// * `out` - Output [`NormalizedLine`] buffer.
pub(super) fn try_consume_block_comment(
    trimmed_lead: &str,
    loc: (u32, SourceSpan),
    block_comment: &mut BlockCommentState,
    out: &mut Vec<NormalizedLine>,
) -> bool {
    let (line_no, line_span) = loc;
    if *block_comment == BlockCommentState::Inside {
        if trimmed_lead.starts_with("*>>") {
            *block_comment = BlockCommentState::Outside;
        }
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::FloatingComment,
            zone: MarginZone::FreeFlow,
            code: String::new(),
            span: line_span,
            listing_control: None,
        });
        return true;
    }
    if let Some(after_open) = trimmed_lead.strip_prefix("*<<") {
        if !after_open.contains("*>>") {
            *block_comment = BlockCommentState::Inside;
        }
        out.push(NormalizedLine {
            line_no,
            sequence: String::new(),
            indicator: LineIndicator::FloatingComment,
            zone: MarginZone::FreeFlow,
            code: String::new(),
            span: line_span,
            listing_control: None,
        });
        return true;
    }
    false
}

/// Updates `active_debug` when a unit header or `DEBUGGING MODE` clause appears across lines.
///
/// # Arguments
///
/// * `code` - Normalized non-comment code text on the line.
/// * `base_policy` - Initial CLI [`DebugLinePolicy`].
/// * `active_debug` - Mutable per-unit active [`DebugLinePolicy`].
/// * `prev_was_debugging` - Tracks whether the immediately preceding word was `"DEBUGGING"`.
pub(super) fn update_active_debug_policy(
    code: &str,
    base_policy: DebugLinePolicy,
    active_debug: &mut DebugLinePolicy,
    prev_was_debugging: &mut bool,
) {
    let words: Vec<String> = code
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, '.' | ',' | ';'))
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    for w in &words {
        if matches!(w.as_str(), "PROGRAM-ID" | "FUNCTION-ID" | "CLASS-ID") {
            *active_debug = base_policy;
            *prev_was_debugging = false;
        } else if *prev_was_debugging && w == "MODE" {
            *active_debug = DebugLinePolicy::CompileDebugLines;
            *prev_was_debugging = false;
        } else {
            *prev_was_debugging = w == "DEBUGGING";
        }
    }
}

/// Auto-detects initial [`ActiveRefFormat`] from the first informative line of `content`.
///
/// # Arguments
///
/// * `content` - Full source file text.
/// * `default_right` - Default fixed-format right margin (`72`).
/// * `profile` - [`AutoDetectProfile`] (`GcobolExtended` vs `GnuStrict`).
#[must_use]
pub(super) fn detect_initial_format(
    content: &str,
    default_right: usize,
    profile: AutoDetectProfile,
) -> ActiveRefFormat {
    for raw in content.lines() {
        let expanded = expand_tabs_with_stops(raw, 8, &[]);
        let trimmed = expanded.trim();
        if trimmed.is_empty() || trimmed.starts_with("*>") || matches!(trimmed, "[" | "]") {
            continue;
        }
        let leading_spaces = expanded.chars().take_while(|&c| c == ' ').count();
        if leading_spaces >= 6 && trimmed.starts_with(">>") {
            continue;
        }
        if has_fixed_sequence_digits(&expanded) {
            return ActiveRefFormat::Fixed {
                right_margin: default_right,
            };
        }
        if leading_spaces < 6 {
            let char_len = expanded.chars().count();
            let has_fixed_body = char_len <= 6
                && content.lines().any(|nxt| {
                    let ex = expand_tabs_with_stops(nxt, 8, &[]);
                    let tr = ex.trim();
                    !tr.is_empty()
                        && !tr.starts_with("*>")
                        && !tr.starts_with(">>")
                        && ex.chars().take_while(|&c| c == ' ').count() >= 6
                });
            if has_fixed_body {
                return ActiveRefFormat::Fixed {
                    right_margin: default_right,
                };
            }
            return match profile {
                AutoDetectProfile::GnuStrict => ActiveRefFormat::IsoFree,
                AutoDetectProfile::GcobolExtended => ActiveRefFormat::AutoExtended,
            };
        }
        return match profile {
            AutoDetectProfile::GnuStrict => ActiveRefFormat::Fixed {
                right_margin: default_right,
            },
            AutoDetectProfile::GcobolExtended => ActiveRefFormat::AutoExtended,
        };
    }
    ActiveRefFormat::Fixed {
        right_margin: default_right,
    }
}
