//! Fixed, Free, Variable, COBOLX, X/Open, Terminal, and Auto reference-format line normalizer.

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, SourceFormat, SourceSpan,
};
use coblang_diag::dialect_conf::SourceFormatVariant;
use coblang_diag::{
    AreaCheckMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    ExplicitSyntaxRelaxation, FeatureDisposition, RelaxedSyntaxMode, SourceFile, WarningGroup,
};

/// Tab byte (`0x09`).
const TAB_CHAR: char = '\u{0009}';
/// Double-quote character (`0x22`).
const DQ: char = '"';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';
/// Maximum physical byte length of a fixed-format source line before truncation (`512`).
const MAX_FIXED_LINE_BYTES: usize = 512;
/// Maximum invalid-indicator format errors reported per file before suppression (`5`).
const MAX_FORMAT_ERRORS_PER_FILE: u8 = 5;

/// Classification of the COBOL indicator area on a source line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineIndicator {
    /// Blank `' '` normal source line.
    NormalSpace,
    /// `'*'` comment line.
    CommentAsterisk,
    /// `'/'` page-eject comment line.
    CommentSlashPageEject,
    /// `'D'`, `'d'`, or `"\D"` debugging line.
    DebugD,
    /// `'-'` continuation line.
    ContinuationHyphen,
    /// `*>` (or ACU `|`) floating inline/full-line comment.
    FloatingComment,
    /// `'$'` vendor directive line (`$SET`, `$DISPLAY`, `$XFD`).
    VendorDirectiveDollar,
}

/// Syntactic margin area of a COBOL line or token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarginZone {
    /// Fixed-form columns 1–6 sequence number area.
    SequenceArea,
    /// Fixed-form column 7 indicator area.
    IndicatorArea,
    /// Fixed-form columns 8–11 (or Terminal cols 1–4 / COBOLX cols 2–5) Area A.
    AreaA,
    /// Fixed-form columns 12+ (or Terminal cols 5+ / COBOLX cols 6+) Area B.
    AreaB,
    /// Fixed-form columns 73+ program identification area.
    IdentificationArea,
    /// Free-form unconstrained code flow.
    FreeFlow,
}

/// Policy controlling whether debugging indicator lines are compiled or stripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugLinePolicy {
    /// Treat debugging lines as comments (`default`).
    StripDebugLines,
    /// Compile debugging lines as normal code (`-fdebugging-line` / `WITH DEBUGGING MODE`).
    CompileDebugLines,
}

/// Print-listing pagination, visibility, or title directive attached to a [`NormalizedLine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingControl {
    /// Force a page break (`EJECT`, `>>PAGE`, or `'/'` indicator).
    PageEject,
    /// Emit `1`, `2`, or `3` blank lines in the compiler listing (`SKIP1` / `SKIP2` / `SKIP3`).
    SkipLines(u8),
    /// Update the active listing subtitle and eject page (`TITLE "text"`).
    Title(String),
    /// Enable source output in the compiler listing (`*CONTROL SOURCE` / `>>LISTING ON`).
    SourceOn,
    /// Suppress source output in the compiler listing (`*CONTROL NOSOURCE` / `>>LISTING OFF`).
    SourceOff,
}

/// Logical COBOL line after tab expansion, margin slicing, and continuation joining.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedLine {
    /// 1-based physical line number of the starting line.
    pub line_no: u32,
    /// Sequence area text (columns 1–6 in fixed form, empty in free/col-1 formats).
    pub sequence: String,
    /// Resolved line indicator.
    pub indicator: LineIndicator,
    /// Starting margin zone of `code` (`AreaA`, `AreaB`, or `FreeFlow`).
    pub zone: MarginZone,
    /// Code payload with sequence/identification columns and inline comments stripped.
    pub code: String,
    /// Byte span in the originating [`SourceFile`].
    pub span: SourceSpan,
    /// Optional listing control action (`TITLE`, `SKIP1..3`, `EJECT`, `*CONTROL`, `>>LISTING`).
    pub listing_control: Option<ListingControl>,
}

/// Micro Focus column-1 `*` / `/` comment mode in fixed format (`-fmfcomment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MfCol1Comment {
    /// Standard fixed format: column 1 belongs to sequence area.
    Disabled,
    /// Micro Focus extension: `*` or `/` at column 1 comments out the fixed-format line.
    Enabled,
}

/// ACUCOBOL `$` comment indicator and `|` floating comment mode (`-facucomment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcuCommentMode {
    /// Standard mode: `$` introduces vendor directives and `|` is not a comment.
    Disabled,
    /// ACUCOBOL mode: `$` in indicator column is a comment and `|` starts an inline comment.
    Enabled,
}

/// Vendor comment extension toggles resolved from [`DialectConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CommentOptions {
    /// Micro Focus column-1 `*` / `/` comment toggle.
    mf_col1: MfCol1Comment,
    /// ACUCOBOL `$` and `|` comment toggle.
    acu: AcuCommentMode,
}

/// Heuristic profile used when auto-detecting source reference format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoDetectProfile {
    /// GCC `gcobol` Extended Reference Format unless columns 1–6 hold sequence digits.
    GcobolExtended,
    /// `GnuCOBOL` `-fformat=auto` (`Fixed` when indented `>= 6` cols, `IsoFree` otherwise).
    GnuStrict,
}

/// Active reference-format layout rules during line normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveRefFormat {
    /// Fixed format (`FIXED`, `COBOL85`, `XCARD`, `CRT`) bounded by `right_margin`.
    Fixed {
        /// 1-based rightmost program-text column (default `72`, `255` for `XCARD`).
        right_margin: usize,
    },
    /// Fixed cols 1–6 sequence + col 7 indicator with unconstrained Area B (`VARIABLE`).
    Variable,
    /// ISO 2002+ free format (`FREE` in non-MF dialects): only `*>` comments and `>>D`.
    IsoFree,
    /// X/Open & Micro Focus free format (`XOPEN` or `MF` free): col-1 `*`, `/`, `D `, `$`.
    XOpenFree,
    /// GCOS `COBOLX` format: col-1 indicator, Area A cols 2–5, Area B cols 6+, unpadded `-`.
    CobolX,
    /// ACUCOBOL `TERMINAL` format: col-1 `*`/`/`, `\D` 2-col debug, unpadded `-`, Area A cols 1–4.
    Terminal,
    /// GCC `gcobol` Extended Reference Format (unbounded free flow + col-7 `      *`/`/`/`-`/`D`).
    AutoExtended,
}

/// Whether the scanner is currently inside a `*<< ... *>>` multi-line comment block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockCommentState {
    /// Outside any `*<< ... *>>` block comment.
    Outside,
    /// Inside an open `*<< ... *>>` block comment.
    Inside,
}

/// Stack operation parsed from `>>PUSH SOURCE FORMAT` or `>>POP SOURCE FORMAT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatStackOp {
    /// Save the active source format onto the stack.
    Push,
    /// Restore the most recently pushed source format.
    Pop,
}

/// Policy controlling right-margin dangling-text warnings on fixed-format lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DanglingTextCheck {
    /// Do not warn on characters beyond the right margin (`VARIABLE` format).
    Disabled,
    /// Emit `W0005SourceLayout` on non-comment characters past column `72`.
    Enabled,
}

/// Mutable format, block-comment, and Area-check state across a single file scan.
struct FormatMetaState {
    /// Currently active reference format.
    active_format: ActiveRefFormat,
    /// Stack of saved formats for `>>PUSH SOURCE FORMAT` / `>>POP SOURCE FORMAT`.
    format_stack: Vec<ActiveRefFormat>,
    /// Active Area A / Area B enforcement mode (mutable via `$SET [NO]AREACHECK`).
    active_area_check: AreaCheckMode,
    /// Area check mode used whenever `$SET AREACHECK` enables checking.
    enabled_area_check: AreaCheckMode,
    /// Multi-line `*<< ... *>>` block comment state.
    block_comment: BlockCommentState,
    /// Count of invalid-indicator format errors emitted in this file (capped at `5`).
    format_error_count: u8,
}

/// Whether the previous active code line left an unclosed string quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrevQuoteState {
    /// Previous line closed all string quotes.
    Closed,
    /// Previous line ended inside an unclosed string literal.
    Unclosed,
}

/// Active COBOL division phase tracked during Area A / Area B checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DivPhase {
    /// Inside `CONTROL DIVISION` (`SUBSTITUTION` / `DEFAULT SECTION`).
    Control,
    /// Inside `IDENTIFICATION DIVISION` header area.
    Ident,
    /// Inside an `IDENTIFICATION DIVISION` comment-entry paragraph (`AUTHOR.` / `SECURITY.` / `REMARKS.`).
    IdentComment,
    /// Inside `ENVIRONMENT DIVISION` (`SELECT` checked).
    Env,
    /// Inside `DATA DIVISION` (`01` / `77` checked).
    Data,
    /// Inside `PROCEDURE DIVISION` (statements checked).
    Procedure,
}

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
fn resolve_initial_ref_format(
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
fn resolve_comment_options(dialect_cfg: &DialectConfig) -> CommentOptions {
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
fn enforce_line_byte_limit<'a>(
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
fn last_nonblank_code_index(out: &[NormalizedLine]) -> Option<usize> {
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
fn try_consume_conflict_marker(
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
fn try_consume_format_meta_line(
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
fn check_prev_fixed_quote(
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
fn is_fixed_line_in_note_commentary(out: &[NormalizedLine]) -> bool {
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
fn starts_with_note_verb(code: &str) -> bool {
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
fn dispatch_line_by_format(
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
fn post_process_normalized_tail(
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
fn try_consume_block_comment(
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
fn update_active_debug_policy(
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
fn detect_initial_format(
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

/// Returns `true` if columns 1–6 contain sequence digits followed by a valid column-7 indicator.
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
#[must_use]
fn has_fixed_sequence_digits(expanded: &str) -> bool {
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
fn detect_push_pop_source_format(trimmed_lead: &str) -> Option<FormatStackOp> {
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
fn extract_dollar_set_payload(expanded_line: &str) -> Option<&str> {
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
fn detect_areacheck_directive(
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
fn extract_set_directive_payload(expanded_line: &str) -> Option<&str> {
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
fn try_consume_set_sourceformat(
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

/// Outcome of validating a `$SET SOURCEFORMAT` / `>>SET SOURCEFORMAT` argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceFormatArgStatus {
    /// Argument was consumed cleanly (valid or diagnosed unknown option).
    Consumed,
    /// Argument had a mismatched or unterminated quote delimiter.
    UnclosedLiteral,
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
fn apply_parsed_sourceformat_arg(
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
fn try_consume_source_directive(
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
fn detect_inline_format_directive(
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
fn map_format_keyword(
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
fn parse_standalone_listing_directive(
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
fn extract_directive_body_for_format(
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
fn parse_title_directive(trimmed: &str) -> Option<ListingControl> {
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
fn is_cbl_or_control_header(after_star: &str) -> bool {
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
fn parse_star_control_comment(comment_after_star: &str) -> Option<ListingControl> {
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
fn expand_tabs_with_stops(line: &str, tab_width: u8, tab_stops: &[u8]) -> String {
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
fn next_tab_column(col: usize, step: usize, tab_stops: &[u8]) -> usize {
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
fn check_fixed_area_placement(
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
fn check_procedure_area_a(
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

/// Returns `true` when `upper` is a COBOL `END-*` statement scope terminator forbidden in Area A.
///
/// # Arguments
///
/// * `upper` - Uppercase leading token on the line.
#[must_use]
fn is_end_scope_terminator(upper: &str) -> bool {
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
fn is_procedure_statement_verb(upper: &str) -> bool {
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
fn emit_area_check_diagnostic(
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
fn try_process_fixed_prefix_line(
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
fn check_fixed_sequence_area(seq: &str, span: SourceSpan, sink: &mut DiagnosticSink) {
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
fn check_fixed_dangling_text(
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
fn process_fixed_line(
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
fn classify_fixed_indicator(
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
fn push_indicator_only_line(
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
fn dispatch_fixed_indicator(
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
fn push_fixed_code_line(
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
fn starts_with_vendor_directive_keyword(after_dollar: &str) -> bool {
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
fn extract_inline_vendor_directive(code_body: &str) -> Option<&str> {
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
fn apply_fixed_continuation(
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
fn emit_word_continuation_warning(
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
fn apply_unpadded_continuation(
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

/// Normalizes a single GCOS `COBOLX` source line (column-1 indicator, Area A cols 2–5, Area B cols 6+).
///
/// # Arguments
///
/// * `expanded` - Tab-expanded source line.
/// * `loc` - `(line_no, span)` pair.
/// * `opts` - `(comment_opts, debug_policy)` pair.
/// * `out` - Output [`NormalizedLine`] buffer.
/// * `sink` - [`DiagnosticSink`].
fn process_cobolx_line(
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
fn process_terminal_line(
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
fn try_process_auto_col7_indicator(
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
fn process_free_line(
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
fn try_process_free_directive(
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
fn try_join_free_continuation(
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
fn strip_free_continuation_marker(code: &str) -> Option<(&str, char)> {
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
fn strip_floating_comment_with_opts(text: &str, acu: AcuCommentMode) -> String {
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
fn unclosed_quote_delimiter(code: &str) -> Option<char> {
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
fn check_format_line_era_gates(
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
fn check_debug_d_line_era_gate(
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
fn has_unquoted_star_gt(text: &str) -> bool {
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
