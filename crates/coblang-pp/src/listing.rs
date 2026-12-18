//! `-E` preprocessed source emitter, `-t` / `-T` compiler listing formatter, and `-Xref` generator.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;

use coblang_common::FileId;
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SourceMap, WarningGroup};

use crate::format::{LineIndicator, ListingControl, MarginZone, NormalizedLine};
use crate::pseudo_text::{PpToken, PpTokenKind, SpacingHint};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Form-feed character (`0x0C`).
const FF: char = '\u{000c}';
/// Minimum positive `--tlines=N` page length before clamping (`20`).
pub const MIN_LISTING_LINES_PER_PAGE: u32 = 20;

/// Listing column width mode (`-t` narrow vs `-T` wide).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListingWidth {
    /// Standard 80-column listing (`-t`).
    Narrow80,
    /// Wide 120-column listing (`-T`).
    Wide120,
}

/// Whether a symbol cross-reference table is appended to the compiler listing (`-ftsymbols` / `-Xref`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListingSymbols {
    /// Omit symbol and cross-reference tables.
    OmitSymbols,
    /// Append symbol and cross-reference tables (`-ftsymbols` / `-Xref`).
    IncludeSymbols,
}

/// Whether page headers/banners are rendered in the compiler listing (`-fno-theader`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeaderVisibility {
    /// Render page banner headers.
    ShowHeader,
    /// Suppress page banner headers (`-fno-theader`).
    HideHeader,
}

/// Whether diagnostic messages are appended to the compiler listing (`-fno-tmessages`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageVisibility {
    /// Render diagnostic summary in listing.
    ShowMessages,
    /// Suppress diagnostic summary (`-fno-tmessages`).
    HideMessages,
}

/// Strongly-typed formatting options for `-t` / `-T` compiler source listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListingOptions {
    /// Column width mode (`-t` vs `-T`).
    pub width: ListingWidth,
    /// Lines per page before page break (`--tlines=N`, `0` disables pagination).
    pub lines_per_page: u32,
    /// Symbol and cross-reference table visibility.
    pub symbols: ListingSymbols,
    /// Page header visibility.
    pub header: HeaderVisibility,
    /// Diagnostic message visibility.
    pub messages: MessageVisibility,
}

impl Default for ListingOptions {
    /// Default `-t` narrow listing options (`55` lines/page, header & messages shown).
    fn default() -> Self {
        Self {
            width: ListingWidth::Narrow80,
            lines_per_page: 55,
            symbols: ListingSymbols::OmitSymbols,
            header: HeaderVisibility::ShowHeader,
            messages: MessageVisibility::ShowMessages,
        }
    }
}

/// Validates `--tlines=N` in `opts`, warning and clamping to [`MIN_LISTING_LINES_PER_PAGE`] when `1..20`.
///
/// # Arguments
///
/// * `opts` - Requested [`ListingOptions`].
/// * `sink` - [`DiagnosticSink`] receiving minimal-lines warnings.
#[must_use]
pub fn validate_listing_options(
    mut opts: ListingOptions,
    sink: &mut DiagnosticSink,
) -> ListingOptions {
    if opts.lines_per_page > 0 && opts.lines_per_page < MIN_LISTING_LINES_PER_PAGE {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            None,
            format!(
                "{} lines per listing page specified, using {MIN_LISTING_LINES_PER_PAGE}",
                opts.lines_per_page
            ),
        ));
        opts.lines_per_page = MIN_LISTING_LINES_PER_PAGE;
    }
    opts
}

/// Reconstructs clean preprocessed COBOL source text (`-E`) from expanded [`PpToken`]s.
///
/// # Arguments
///
/// * `source_path` - Display path emitted in the `#line 1 "..."` header comment.
/// * `tokens` - Final preprocessed [`PpToken`] stream.
#[must_use]
pub fn emit_preprocessed_source(source_path: &str, tokens: &[PpToken]) -> String {
    let mut out = format!("#line 1 \u{0022}{source_path}\u{0022}{LF}");
    let mut at_start = true;

    for tok in tokens {
        match tok.spacing {
            SpacingHint::Newline => {
                if !at_start {
                    out.push(LF);
                }
                match tok.zone {
                    MarginZone::AreaA => out.push_str("       "),
                    MarginZone::AreaB => out.push_str("           "),
                    MarginZone::FreeFlow
                    | MarginZone::SequenceArea
                    | MarginZone::IndicatorArea
                    | MarginZone::IdentificationArea => {}
                }
            }
            SpacingHint::Space => out.push(' '),
            SpacingHint::Tight => {}
        }
        out.push_str(&tok.text);
        at_start = false;
    }
    if !at_start {
        out.push(LF);
    }
    out
}

/// Whether source line output is currently enabled (`*CONTROL SOURCE` / `>>LISTING ON`) in [`ListingPager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceLineVisibility {
    /// Source lines are printed.
    Visible,
    /// Source lines are suppressed (`*CONTROL NOSOURCE` / `>>LISTING OFF`).
    Suppressed,
}

/// Stateful multi-page formatter for compiler source and cross-reference listings.
struct ListingPager<'a> {
    /// Display path of the primary source file.
    source_path: &'a str,
    /// Active [`ListingOptions`].
    opts: ListingOptions,
    /// Maximum source code columns per line (`65` or `105`).
    max_code_cols: usize,
    /// Current 1-based page number.
    page_no: u32,
    /// Number of body lines emitted on the current page.
    line_in_page: u32,
    /// Whether at least one page header has been emitted.
    started_any_page: bool,
    /// Whether a deferred page break is pending before the next visible line.
    pending_eject: bool,
    /// Active source line visibility state.
    source_visibility: SourceLineVisibility,
    /// Optional active `TITLE "..."` subtitle string.
    subtitle: Option<String>,
    /// Accumulated listing text.
    out: String,
}

/// Whether a page banner includes the `LINE    PG/LN  A...B...` source column ruler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageRulerMode {
    /// Omit source column ruler (used on symbol/message appendix pages).
    OmitRuler,
    /// Render source column ruler beneath the page title.
    IncludeRuler,
}

impl<'a> ListingPager<'a> {
    /// Creates a new [`ListingPager`] initialized with `initial_subtitle`.
    ///
    /// # Arguments
    ///
    /// * `source_path` - Display path of the primary source file.
    /// * `opts` - Active [`ListingOptions`].
    /// * `initial_subtitle` - Optional initial `TITLE "..."` subtitle.
    const fn new(
        source_path: &'a str,
        opts: ListingOptions,
        initial_subtitle: Option<String>,
    ) -> Self {
        let max_code_cols = match opts.width {
            ListingWidth::Narrow80 => 65_usize,
            ListingWidth::Wide120 => 105_usize,
        };
        Self {
            source_path,
            opts,
            max_code_cols,
            page_no: 1,
            line_in_page: 0,
            started_any_page: false,
            pending_eject: false,
            source_visibility: SourceLineVisibility::Visible,
            subtitle: initial_subtitle,
            out: String::new(),
        }
    }

    /// Emits a page banner and optional source column ruler according to `ruler_mode`.
    ///
    /// # Arguments
    ///
    /// * `ruler_mode` - Whether to print the `LINE    PG/LN  A...B...` source ruler.
    fn emit_page_header(&mut self, ruler_mode: PageRulerMode) {
        if self.started_any_page {
            self.page_no += 1;
            if self.opts.header == HeaderVisibility::ShowHeader {
                self.out.push(FF);
            }
        }
        self.started_any_page = true;
        self.line_in_page = 0;
        self.pending_eject = false;

        if self.opts.header == HeaderVisibility::ShowHeader {
            let _ignored = write!(
                self.out,
                "coblang 0.0.2           {:<24} Page {:04}{LF}",
                self.source_path, self.page_no
            );
            if let Some(sub) = &self.subtitle {
                let _ignored = write!(self.out, "{sub}{LF}");
            }
            self.out.push(LF);
            if ruler_mode == PageRulerMode::IncludeRuler {
                let dots = match self.opts.width {
                    ListingWidth::Narrow80 => {
                        "............................................................"
                    }
                    ListingWidth::Wide120 => {
                        "...................................................................................................."
                    }
                };
                let _ignored = write!(self.out, "LINE    PG/LN  A...B{dots}{LF}{LF}");
            }
        }
    }

    /// Appends one source-section line, starting a new page first if needed.
    ///
    /// # Arguments
    ///
    /// * `formatted` - Pre-formatted source line without trailing newline.
    fn push_source_row(&mut self, formatted: &str) {
        if !self.started_any_page
            || self.pending_eject
            || (self.opts.lines_per_page > 0 && self.line_in_page >= self.opts.lines_per_page)
        {
            self.emit_page_header(PageRulerMode::IncludeRuler);
        }
        self.out.push_str(formatted);
        self.out.push(LF);
        self.line_in_page += 1;
    }

    /// Starts a fresh non-ruler page (when headers are enabled) for trailing tables or messages.
    fn start_appendix_section(&mut self) {
        if !self.started_any_page || self.line_in_page > 0 {
            self.emit_page_header(PageRulerMode::OmitRuler);
        }
    }
}

/// Renders a formatted `-t` / `-T` compiler listing from `lines`, `expanded_tokens`, and `sink`.
///
/// # Arguments
///
/// * `source_path` - Source file path displayed in page headers.
/// * `lines` - Normalized lines of the root source file.
/// * `expanded_tokens` - Expanded tokens (used for `COPY` rendering and `-Xref` symbol tables).
/// * `sink` - Collected diagnostics.
/// * `opts` - [`ListingOptions`] controlling width, pagination, header, symbols, and messages.
#[must_use]
pub fn render_compiler_listing(
    source_path: &str,
    lines: &[NormalizedLine],
    expanded_tokens: &[PpToken],
    sink: &DiagnosticSink,
    opts: ListingOptions,
) -> String {
    render_compiler_listing_with_sources(source_path, lines, expanded_tokens, None, 8, sink, opts)
}

/// Renders a formatted `-t` / `-T` compiler listing using raw copybook source lines from `source_map` when available.
///
/// # Arguments
///
/// * `source_path` - Source file path displayed in page headers.
/// * `lines` - Normalized lines of the root source file.
/// * `expanded_tokens` - Expanded tokens (used for `COPY` ordering and `-Xref` symbol tables).
/// * `source_map` - Optional [`SourceMap`] providing raw copybook text for `000001C` rows.
/// * `tab_width` - Tab stop width used when expanding raw copybook lines (`8` by default).
/// * `sink` - Collected diagnostics.
/// * `opts` - [`ListingOptions`] controlling width, pagination, header, symbols, and messages.
#[must_use]
pub fn render_compiler_listing_with_sources(
    source_path: &str,
    lines: &[NormalizedLine],
    expanded_tokens: &[PpToken],
    source_map: Option<&SourceMap>,
    tab_width: u8,
    sink: &DiagnosticSink,
    opts: ListingOptions,
) -> String {
    let (initial_subtitle, first_idx) = consume_leading_title(lines);
    let mut pager = ListingPager::new(source_path, opts, initial_subtitle);
    let root_file_id = lines.first().map(|l| l.span.file_id);
    let mut copy_blocks = extract_copy_expansion_blocks(root_file_id, expanded_tokens);
    let mut copy_fids = extract_copy_expansion_file_ids(root_file_id, expanded_tokens);

    if lines.is_empty() && opts.header == HeaderVisibility::ShowHeader {
        pager.emit_page_header(PageRulerMode::IncludeRuler);
    } else if !lines.is_empty()
        && opts.header == HeaderVisibility::HideHeader
        && opts.messages == MessageVisibility::HideMessages
    {
        pager.out.push(LF);
    }

    let visible_slice = lines.get(first_idx..).unwrap_or(&[]);
    let mut line_no_subtract: u32 = 0;

    for (rel_idx, line) in visible_slice.iter().enumerate() {
        if apply_listing_control(line.listing_control.as_ref(), &mut pager) {
            continue;
        }
        if pager.source_visibility == SourceLineVisibility::Suppressed {
            if line_starts_copy(&line.code) {
                let _ignored = copy_blocks.pop_front();
                let _ignored = copy_fids.pop_front();
            }
            continue;
        }
        let disp_ln = line.line_no.saturating_sub(line_no_subtract).max(1);
        let row = format_normalized_source_row_with_ln(line, disp_ln, pager.max_code_cols);
        pager.push_source_row(&row);
        if line_starts_copy(&line.code) {
            let extra_copy_lines = count_multiline_copy_extra_lines(visible_slice, rel_idx);
            let used_raw = if let Some(sm) = source_map
                && let Some(cfid) = copy_fids.pop_front()
                && let Ok(sf) = sm.get_file(cfid)
            {
                let _ignored = copy_blocks.pop_front();
                emit_raw_copybook_rows(sf.content(), tab_width, &mut pager);
                true
            } else {
                false
            };
            if !used_raw && let Some(expanded_lines) = copy_blocks.pop_front() {
                for (cpy_idx, cpy_code) in expanded_lines.iter().enumerate() {
                    let cpy_ln = u32::try_from(cpy_idx + 1).unwrap_or(u32::MAX);
                    let trunc: String = cpy_code.chars().take(pager.max_code_cols).collect();
                    pager.push_source_row(&format!("{cpy_ln:06}C        {trunc}"));
                }
            }
            line_no_subtract = line_no_subtract.saturating_add(extra_copy_lines);
        }
    }

    if opts.symbols == ListingSymbols::IncludeSymbols {
        pager.start_appendix_section();
        render_xref_tables(expanded_tokens, &mut pager.out);
        pager.line_in_page += 1;
    }
    if opts.messages == MessageVisibility::ShowMessages {
        if opts.header == HeaderVisibility::ShowHeader && pager.line_in_page > 0 {
            pager.start_appendix_section();
        } else if !pager.out.is_empty() {
            pager.out.push(LF);
        }
        let _ignored = write!(
            pager.out,
            "{} warnings in compilation group{LF}{} errors in compilation group{LF}",
            sink.warning_count(),
            sink.error_count()
        );
    } else if !lines.is_empty()
        && opts.header == HeaderVisibility::HideHeader
        && opts.symbols == ListingSymbols::OmitSymbols
    {
        pager.out.push(LF);
        pager.out.push(LF);
    }
    pager.out
}

/// Extracts an initial `TITLE "..."` directive if it appears before any source/comment line.
///
/// # Arguments
///
/// * `lines` - Root [`NormalizedLine`] slice.
#[must_use]
fn consume_leading_title(lines: &[NormalizedLine]) -> (Option<String>, usize) {
    if let Some(first) = lines.first()
        && let Some(ListingControl::Title(t)) = &first.listing_control
    {
        return (Some(t.clone()), 1);
    }
    (None, 0)
}

/// Applies a [`ListingControl`] directive (`TITLE`, `EJECT`, `SKIP1..3`, `*CONTROL`, `>>LISTING`).
///
/// Returns `true` if the line itself is a pure listing directive and should not print as code.
///
/// # Arguments
///
/// * `ctrl` - Optional [`ListingControl`] attached to the line.
/// * `pager` - Mutable [`ListingPager`].
fn apply_listing_control(ctrl: Option<&ListingControl>, pager: &mut ListingPager<'_>) -> bool {
    let Some(action) = ctrl else {
        return false;
    };
    match action {
        ListingControl::SourceOff => {
            pager.source_visibility = SourceLineVisibility::Suppressed;
        }
        ListingControl::SourceOn => {
            pager.source_visibility = SourceLineVisibility::Visible;
        }
        ListingControl::Title(new_title) => {
            pager.subtitle = Some(new_title.clone());
            if pager.started_any_page {
                pager.pending_eject = true;
            }
        }
        ListingControl::PageEject => {
            if pager.source_visibility == SourceLineVisibility::Visible && pager.started_any_page {
                pager.pending_eject = true;
            }
        }
        ListingControl::SkipLines(count) => {
            if pager.source_visibility == SourceLineVisibility::Visible {
                for _ in 0..*count {
                    pager.push_source_row("");
                }
            }
        }
    }
    true
}

/// Formats one [`NormalizedLine`] into `000001  000100 <code>` listing columns using `disp_line_no`.
///
/// # Arguments
///
/// * `line` - Source [`NormalizedLine`].
/// * `disp_line_no` - Displayed 1-based line number.
/// * `max_code_cols` - Maximum visible code columns (`65` or `105`).
#[must_use]
fn format_normalized_source_row_with_ln(
    line: &NormalizedLine,
    disp_line_no: u32,
    max_code_cols: usize,
) -> String {
    let ind_char = match line.indicator {
        LineIndicator::NormalSpace => ' ',
        LineIndicator::CommentAsterisk | LineIndicator::FloatingComment => '*',
        LineIndicator::CommentSlashPageEject => '/',
        LineIndicator::DebugD => 'D',
        LineIndicator::ContinuationHyphen => '-',
        LineIndicator::VendorDirectiveDollar => '$',
    };
    let seq_col: String = line.sequence.chars().take(6).collect();
    let truncated: String = line.code.chars().take(max_code_cols).collect();
    if truncated.is_empty() && ind_char == ' ' && seq_col.trim().is_empty() {
        format!("{disp_line_no:06}")
    } else {
        format!("{disp_line_no:06}  {seq_col:<6}{ind_char}{truncated}")
    }
}

/// Emits raw copybook source lines (`000001C ...`) with tab expansion onto `pager`.
///
/// # Arguments
///
/// * `content` - Full copybook source text.
/// * `tab_width` - Tab stop width (`8` by default).
/// * `pager` - Destination [`ListingPager`].
fn emit_raw_copybook_rows(content: &str, tab_width: u8, pager: &mut ListingPager<'_>) {
    let tw = usize::from(tab_width.max(1));
    let max_total = pager.max_code_cols.saturating_add(7);
    for (idx, seg) in content.split_terminator(LF).enumerate() {
        let clean = seg.strip_suffix('\u{000d}').unwrap_or(seg);
        let mut expanded = String::with_capacity(clean.len());
        let mut col = 0_usize;
        for ch in clean.chars() {
            if ch == '\u{0009}' {
                let spaces = tw - (col % tw);
                for _ in 0..spaces {
                    expanded.push(' ');
                }
                col += spaces;
            } else {
                expanded.push(ch);
                col += 1;
            }
        }
        let cpy_ln = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        if expanded.trim().is_empty() {
            pager.push_source_row(&format!("{cpy_ln:06}C"));
        } else {
            let trunc: String = expanded.chars().take(max_total).collect();
            pager.push_source_row(&format!("{cpy_ln:06}C {trunc}"));
        }
    }
}

/// Counts continuation source lines belonging to a multiline `COPY` statement starting at `start_idx`.
///
/// # Arguments
///
/// * `lines` - Visible root [`NormalizedLine`] slice.
/// * `start_idx` - Index of the line where `COPY` begins.
#[must_use]
fn count_multiline_copy_extra_lines(lines: &[NormalizedLine], start_idx: usize) -> u32 {
    let mut in_pseudo = false;
    let mut in_quote: Option<u8> = None;
    let mut idx = start_idx;
    while let Some(line) = lines.get(idx) {
        if !matches!(
            line.indicator,
            LineIndicator::CommentAsterisk
                | LineIndicator::CommentSlashPageEject
                | LineIndicator::FloatingComment
        ) {
            let bytes = line.code.as_bytes();
            let mut b_idx = 0_usize;
            while let Some(&b) = bytes.get(b_idx) {
                if let Some(q) = in_quote {
                    if b == q {
                        in_quote = None;
                    }
                    b_idx += 1;
                    continue;
                }
                if !in_pseudo && (b == b'"' || b == b'\'') {
                    in_quote = Some(b);
                    b_idx += 1;
                    continue;
                }
                if b == b'=' && bytes.get(b_idx + 1) == Some(&b'=') {
                    in_pseudo = !in_pseudo;
                    b_idx += 2;
                    continue;
                }
                if !in_pseudo && b == b'.' {
                    return u32::try_from(idx.saturating_sub(start_idx)).unwrap_or(0);
                }
                b_idx += 1;
            }
        }
        idx += 1;
    }
    0
}

/// Extracts the ordered copybook [`FileId`]s corresponding to contiguous non-root [`PpToken`] runs.
///
/// # Arguments
///
/// * `root_file_id` - Primary [`FileId`], if known.
/// * `tokens` - Post-`COPY`/`REPLACE` [`PpToken`] slice.
#[must_use]
fn extract_copy_expansion_file_ids(
    root_file_id: Option<FileId>,
    tokens: &[PpToken],
) -> VecDeque<FileId> {
    let Some(root_id) = root_file_id else {
        return VecDeque::new();
    };
    let mut fids = VecDeque::new();
    let mut cur: Option<FileId> = None;
    for tok in tokens {
        if tok.span.file_id == root_id {
            cur = None;
        } else if cur != Some(tok.span.file_id) {
            fids.push_back(tok.span.file_id);
            cur = Some(tok.span.file_id);
        }
    }
    fids
}

/// Returns `true` if `code` contains a `COPY` statement header.
///
/// # Arguments
///
/// * `code` - Normalized line code slice.
#[must_use]
fn line_starts_copy(code: &str) -> bool {
    code.split_whitespace()
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("COPY"))
}

/// Groups contiguous non-root [`PpToken`] runs into formatted copybook expansion lines.
///
/// # Arguments
///
/// * `root_file_id` - Primary [`FileId`], if known.
/// * `tokens` - Post-`COPY`/`REPLACE` [`PpToken`] slice.
#[must_use]
fn extract_copy_expansion_blocks(
    root_file_id: Option<FileId>,
    tokens: &[PpToken],
) -> VecDeque<Vec<String>> {
    let Some(root_id) = root_file_id else {
        return VecDeque::new();
    };
    let mut blocks: VecDeque<Vec<String>> = VecDeque::new();
    let mut current_block: Vec<String> = Vec::new();
    let mut current_line = String::new();
    let mut current_copy_file: Option<FileId> = None;

    for tok in tokens {
        if tok.span.file_id != root_id {
            if let Some(prev_id) = current_copy_file
                && prev_id != tok.span.file_id
            {
                current_block.push(std::mem::take(&mut current_line));
                blocks.push_back(std::mem::take(&mut current_block));
            }
            current_copy_file = Some(tok.span.file_id);
            match tok.spacing {
                SpacingHint::Newline => {
                    if !current_line.is_empty() {
                        current_block.push(std::mem::take(&mut current_line));
                    }
                    if tok.zone == MarginZone::AreaB {
                        current_line.push_str("    ");
                    }
                }
                SpacingHint::Space if !current_line.is_empty() => current_line.push(' '),
                SpacingHint::Space | SpacingHint::Tight => {}
            }
            current_line.push_str(&tok.text);
        } else if current_copy_file.take().is_some() {
            current_block.push(std::mem::take(&mut current_line));
            blocks.push_back(std::mem::take(&mut current_block));
        }
    }
    if current_copy_file.is_some() {
        current_block.push(current_line);
        blocks.push_back(current_block);
    }
    blocks
}

/// Data item record collected for the `-ftsymbols` / `-Xref` listing table.
struct DataSymbolRow {
    /// Enclosing `DATA DIVISION` section (`WORKING-STORAGE SECTION`, `LINKAGE SECTION`, etc.).
    section: String,
    /// Level number (`01`..`49`, `66`, `77`, `78`, `88`).
    level: u8,
    /// Display identifier name.
    name: String,
    /// Optional `PICTURE` string.
    picture: String,
    /// Inferred storage size in bytes (`1` minimum for elementary items).
    size_bytes: u32,
    /// Logical logical line index where defined.
    def_line: u32,
    /// Ordered `(line, is_modified)` reference occurrences in `PROCEDURE DIVISION`.
    refs: Vec<(u32, bool)>,
}

/// Procedure/program label record collected for the `-Xref` label table.
struct LabelSymbolRow {
    /// `'E'` (`PROGRAM-ID`), `'S'` (`SECTION`), or `'P'` (paragraph).
    kind: char,
    /// Label identifier name.
    name: String,
    /// Logical line index where defined.
    def_line: u32,
    /// Ordered reference lines (`PERFORM` / `GO TO`).
    refs: Vec<u32>,
}

/// Active division while scanning `expanded_tokens` for `-Xref` symbol and label tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XrefScanDivision {
    /// Before `DATA` or `PROCEDURE DIVISION`.
    Other,
    /// Inside `DATA DIVISION`.
    Data,
    /// Inside `PROCEDURE DIVISION`.
    Procedure,
}

/// Builds and formats the `-ftsymbols` / `-Xref` data symbol and label cross-reference tables.
///
/// # Arguments
///
/// * `tokens` - Expanded [`PpToken`] stream.
/// * `out` - Output listing buffer.
fn render_xref_tables(tokens: &[PpToken], out: &mut String) {
    let (data_rows, label_rows) = collect_xref_rows(tokens);
    let _ignored = write!(
        out,
        "SYMBOL CROSS-REFERENCE ({} tokens){LF}{LF}",
        tokens.len()
    );
    let _ignored = write!(
        out,
        "SIZE  TYPE           LVL  NAME                           PICTURE{LF}"
    );
    let mut last_sec = "";
    for row in &data_rows {
        if !row.section.is_empty() && row.section != last_sec {
            let _ignored = write!(out, "{LF}      {}{LF}{LF}", row.section);
            last_sec = &row.section;
        }
        let cat = classify_symbol_type(row.level, &row.picture);
        let _ignored = write!(
            out,
            "{:05} {:<14} {:02}   {:<30} {}{LF}",
            row.size_bytes, cat, row.level, row.name, row.picture
        );
    }

    let _ignored = write!(
        out,
        "{LF}NAME                           DEFINED                REFERENCES{LF}{LF}"
    );
    for row in &data_rows {
        let mut refs_str = String::new();
        for &(rline, modified) in &row.refs {
            let prefix = if modified { "*" } else { " " };
            let _ignored = write!(refs_str, "{prefix}{rline:<7}");
        }
        if row.refs.is_empty() {
            let _ignored = write!(
                out,
                "{:<30} {:<22} unreferenced{LF}",
                row.name, row.def_line
            );
        } else {
            let _ignored = write!(
                out,
                "{:<30} {:<8}{refs_str} x{}{LF}",
                row.name,
                row.def_line,
                row.refs.len()
            );
        }
    }

    if !label_rows.is_empty() {
        let _ignored = write!(
            out,
            "{LF}LABEL                          DEFINED                REFERENCES{LF}{LF}"
        );
        for lrow in &label_rows {
            let mut refs_str = String::new();
            for &rline in &lrow.refs {
                let _ignored = write!(refs_str, " {rline:<7}");
            }
            let _ignored = write!(
                out,
                "{} {:<28} {:<8}{refs_str}{LF}",
                lrow.kind, lrow.name, lrow.def_line
            );
        }
    }
}

/// Infers human-readable listing symbol category (`GROUP`, `ALPHANUMERIC`, `NUMERIC`, etc.).
///
/// # Arguments
///
/// * `level` - COBOL level number.
/// * `pic` - Extracted `PICTURE` string (empty for group/condition items).
#[must_use]
fn classify_symbol_type(level: u8, pic: &str) -> &'static str {
    if level == 88 {
        return "CONDITION";
    }
    if level == 78 {
        return "CONSTANT";
    }
    if pic.is_empty() {
        return "GROUP";
    }
    let up = pic.to_ascii_uppercase();
    if up.contains('X') || up.contains('A') {
        "ALPHANUMERIC"
    } else if up.contains('Z') || up.contains('*') || up.contains(',') || up.contains('/') {
        "NUMERIC-EDITED"
    } else {
        "NUMERIC"
    }
}

/// Estimates elementary storage byte length from a `PICTURE` string (e.g. `X(10)` -> `10`).
///
/// # Arguments
///
/// * `pic` - Raw `PICTURE` string.
#[must_use]
fn estimate_pic_bytes(pic: &str) -> u32 {
    if pic.is_empty() {
        return 1;
    }
    let chars: Vec<char> = pic.chars().collect();
    let mut total = 0_u32;
    let mut i = 0_usize;
    while let Some(&ch) = chars.get(i) {
        if ch == '(' {
            let start = i + 1;
            let mut end = start;
            while chars.get(end).is_some_and(char::is_ascii_digit) {
                end += 1;
            }
            let num: String = chars.get(start..end).unwrap_or(&[]).iter().collect();
            let rep = num.parse::<u32>().unwrap_or(1);
            total = total.saturating_add(rep.saturating_sub(1));
            i = if chars.get(end) == Some(&')') {
                end + 1
            } else {
                end
            };
        } else {
            if !matches!(ch, 'S' | 's' | 'V' | 'v') {
                total = total.saturating_add(1);
            }
            i += 1;
        }
    }
    total.max(1)
}

/// Scans `tokens` to collect [`DataSymbolRow`] and [`LabelSymbolRow`] cross-reference entries.
///
/// # Arguments
///
/// * `tokens` - Expanded [`PpToken`] stream.
#[must_use]
fn collect_xref_rows(tokens: &[PpToken]) -> (Vec<DataSymbolRow>, Vec<LabelSymbolRow>) {
    let mut data_rows: Vec<DataSymbolRow> = Vec::new();
    let mut data_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut label_rows: Vec<LabelSymbolRow> = Vec::new();
    let mut label_index: BTreeMap<String, usize> = BTreeMap::new();

    let mut div = XrefScanDivision::Other;
    let mut current_sec = String::new();
    let mut logical_line = 0_u32;
    let mut i = 0_usize;

    while let Some(tok) = tokens.get(i) {
        if tok.spacing == SpacingHint::Newline || logical_line == 0 {
            logical_line += 1;
        }
        let up = tok.text.to_ascii_uppercase();
        let next_up = tokens
            .get(i + 1)
            .map_or_default(|t| t.text.to_ascii_uppercase());

        if next_up == "DIVISION" {
            div = match up.as_str() {
                "DATA" => XrefScanDivision::Data,
                "PROCEDURE" => XrefScanDivision::Procedure,
                _ => XrefScanDivision::Other,
            };
            i += 2;
            continue;
        }
        if up == "PROGRAM-ID" {
            i = record_program_id_label(tokens, i, logical_line, &mut label_rows, &mut label_index);
            continue;
        }
        match div {
            XrefScanDivision::Data => {
                i = scan_data_division_token(
                    (tok, tokens, i),
                    logical_line,
                    &mut current_sec,
                    &mut data_rows,
                    &mut data_index,
                );
            }
            XrefScanDivision::Procedure => {
                i = scan_procedure_division_token(
                    (tok, tokens, i),
                    logical_line,
                    (&mut data_rows, &data_index),
                    (&mut label_rows, &mut label_index),
                );
            }
            XrefScanDivision::Other => i += 1,
        }
    }
    (data_rows, label_rows)
}

/// Records `PROGRAM-ID. <name>` as an `'E'` entry label in `label_rows`.
///
/// # Arguments
///
/// * `tokens` - Full [`PpToken`] slice.
/// * `idx` - Index of `PROGRAM-ID`.
/// * `logical_line` - Current 1-based logical line number.
/// * `label_rows` - Output [`LabelSymbolRow`] vector.
/// * `label_index` - Uppercase label name -> index map.
fn record_program_id_label(
    tokens: &[PpToken],
    idx: usize,
    logical_line: u32,
    label_rows: &mut Vec<LabelSymbolRow>,
    label_index: &mut BTreeMap<String, usize>,
) -> usize {
    let mut cur = idx + 1;
    if tokens.get(cur).is_some_and(|t| t.text == ".") {
        cur += 1;
    }
    if let Some(name_tok) = tokens.get(cur).filter(|t| t.kind == PpTokenKind::Word) {
        let pos = label_rows.len();
        label_index.insert(name_tok.text.to_ascii_uppercase(), pos);
        label_rows.push(LabelSymbolRow {
            kind: 'E',
            name: name_tok.text.clone(),
            def_line: logical_line,
            refs: Vec::new(),
        });
        cur += 1;
    }
    cur
}

/// Scans one `DATA DIVISION` statement or section header at `idx`, returning the next index.
///
/// # Arguments
///
/// * `cursor` - `(current_token, tokens, idx)` tuple.
/// * `logical_line` - Current 1-based logical line number.
/// * `current_sec` - Mutable active `DATA DIVISION` section header string.
/// * `data_rows` - Output [`DataSymbolRow`] vector.
/// * `data_index` - Uppercase data name -> index map.
fn scan_data_division_token(
    cursor: (&PpToken, &[PpToken], usize),
    logical_line: u32,
    current_sec: &mut String,
    data_rows: &mut Vec<DataSymbolRow>,
    data_index: &mut BTreeMap<String, usize>,
) -> usize {
    let (tok, tokens, idx) = cursor;
    if tokens
        .get(idx + 1)
        .is_some_and(|n| n.text.eq_ignore_ascii_case("SECTION"))
    {
        *current_sec = format!("{} SECTION", tok.text.to_ascii_uppercase());
        return idx + 2;
    }
    let Ok(lvl) = tok.text.parse::<u8>() else {
        return idx + 1;
    };
    if !(matches!(lvl, 1..=49 | 66 | 77 | 78 | 88)) {
        return idx + 1;
    }
    let mut cur = idx + 1;
    let name = match tokens.get(cur) {
        Some(nt)
            if nt.kind == PpTokenKind::Word
                && !nt.text.eq_ignore_ascii_case("PIC")
                && !nt.text.eq_ignore_ascii_case("PICTURE") =>
        {
            cur += 1;
            nt.text.clone()
        }
        _ => String::from("FILLER"),
    };
    let mut pic = String::new();
    while let Some(ct) = tokens.get(cur) {
        if ct.text == "." {
            cur += 1;
            break;
        }
        if ct.text.eq_ignore_ascii_case("PIC") || ct.text.eq_ignore_ascii_case("PICTURE") {
            cur += 1;
            if tokens
                .get(cur)
                .is_some_and(|t| t.text.eq_ignore_ascii_case("IS"))
            {
                cur += 1;
            }
            while let Some(pt) = tokens.get(cur) {
                if pt.text == "."
                    || (pt.spacing != SpacingHint::Tight && !pic.is_empty() && pt.text != "(")
                {
                    break;
                }
                pic.push_str(&pt.text);
                cur += 1;
            }
            continue;
        }
        cur += 1;
    }
    if !name.eq_ignore_ascii_case("FILLER") {
        let row_idx = data_rows.len();
        data_index.insert(name.to_ascii_uppercase(), row_idx);
        data_rows.push(DataSymbolRow {
            section: current_sec.clone(),
            level: lvl,
            name,
            size_bytes: estimate_pic_bytes(&pic),
            picture: pic,
            def_line: logical_line,
            refs: Vec::new(),
        });
    }
    cur
}

/// Scans one `PROCEDURE DIVISION` token at `idx` to record label definitions and symbol references.
///
/// # Arguments
///
/// * `cursor` - `(current_token, tokens, idx)` tuple.
/// * `logical_line` - Current 1-based logical line number.
/// * `data_ctx` - `(data_rows, data_index)` pair.
/// * `label_ctx` - `(label_rows, label_index)` pair.
fn scan_procedure_division_token(
    cursor: (&PpToken, &[PpToken], usize),
    logical_line: u32,
    data_ctx: (&mut [DataSymbolRow], &BTreeMap<String, usize>),
    label_ctx: (&mut Vec<LabelSymbolRow>, &mut BTreeMap<String, usize>),
) -> usize {
    let (tok, tokens, idx) = cursor;
    let (data_rows, data_index) = data_ctx;
    let (label_rows, label_index) = label_ctx;
    if tok.kind != PpTokenKind::Word {
        return idx + 1;
    }
    let up = tok.text.to_ascii_uppercase();

    if tok.zone == MarginZone::AreaA
        && let Some(next_tok) = tokens.get(idx + 1)
        && (next_tok.text == "." || next_tok.text.eq_ignore_ascii_case("SECTION"))
    {
        let is_sec = next_tok.text != ".";
        let pos = label_rows.len();
        label_index.insert(up, pos);
        label_rows.push(LabelSymbolRow {
            kind: if is_sec { 'S' } else { 'P' },
            name: tok.text.clone(),
            def_line: logical_line,
            refs: Vec::new(),
        });
        return if is_sec { idx + 2 } else { idx + 1 };
    }

    let prev_up = tokens
        .get(idx.saturating_sub(1))
        .map_or_default(|t| t.text.to_ascii_uppercase());

    if let Some(row) = data_index
        .get(&up)
        .and_then(|&d_idx| data_rows.get_mut(d_idx))
    {
        let is_mod = matches!(
            prev_up.as_str(),
            "TO" | "INTO" | "GIVING" | "ACCEPT" | "INITIALIZE" | "READ"
        );
        row.refs.push((logical_line, is_mod));
    } else if matches!(
        prev_up.as_str(),
        "PERFORM" | "TO" | "GO" | "THRU" | "THROUGH"
    ) && let Some(lrow) = label_index
        .get(&up)
        .and_then(|&l_idx| label_rows.get_mut(l_idx))
    {
        lrow.refs.push(logical_line);
    }
    idx + 1
}
