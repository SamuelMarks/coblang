//! Recursive-descent parsers for Milestone M18 (`REPORT SECTION`) and Milestone M19 (`SCREEN SECTION`, extended `DISPLAY`/`ACCEPT`, and `SET ... ATTRIBUTE`).

#![deny(clippy::indexing_slicing)]

/// Submodule `extended_display_accept` of `report_screen`.
mod extended_display_accept;
/// Submodule `report_section` of `report_screen`.
mod report_section;
/// Submodule `screen_section` of `report_screen`.
mod screen_section;

use crate::ast::data_div::GlobalVisibility;
use crate::ast::proc_div::DisplayAdvancing;
use crate::ast::report_screen::{
    RdCodeClauseAst, RdColLimitAst, ReportControlAst, ScreenDisplayItemAst,
};
use coblang_common::{SourceSpan, SymbolId};

/// Accumulator for `RD` header clauses during `Parser::parse_rd_entry_m18`.
struct RdHeaderAccum {
    /// `GLOBAL` vs `LOCAL` visibility.
    global: GlobalVisibility,
    /// Optional `CODE IS ...` prefix clause.
    code_clause: Option<RdCodeClauseAst>,
    /// Declared control data-item references.
    control_items: Vec<ReportControlAst>,
    /// Legacy control symbol paths.
    controls: Vec<Vec<SymbolId>>,
    /// Optional `PAGE LIMIT` row count.
    page_limit: Option<u32>,
    /// Span of `PAGE LIMIT`.
    page_limit_span: Option<SourceSpan>,
    /// Optional `COL LIMIT` column width.
    col_limit: Option<RdColLimitAst>,
    /// Optional `HEADING` line number.
    heading: Option<u32>,
    /// Span of `HEADING`.
    heading_span: Option<SourceSpan>,
    /// Optional `FIRST DETAIL` line number.
    first_detail: Option<u32>,
    /// Span of `FIRST DETAIL`.
    first_detail_span: Option<SourceSpan>,
    /// Optional `LAST DETAIL` line number.
    last_detail: Option<u32>,
    /// Span of `LAST DETAIL`.
    last_detail_span: Option<SourceSpan>,
    /// Optional `FOOTING` line number.
    footing: Option<u32>,
    /// Span of `FOOTING`.
    footing_span: Option<SourceSpan>,
    /// Bitmask of duplicate zone/limit clauses encountered.
    dup_mask: u8,
}

/// Identifies whether a screen coordinate clause specifies `LINE` or `COLUMN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenCoordAxis {
    /// `LINE` coordinate clause.
    Line,
    /// `COLUMN` / `COL` / `POS` coordinate clause.
    Column,
}

/// Site where a shared screen attribute clause is being parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenClauseSite {
    /// Inside a `SCREEN SECTION` item description.
    ScreenSection,
    /// Inside a `DISPLAY` or `ACCEPT` statement.
    AcceptOrDisplay,
}

/// Whether any screen attribute clause or `UPON CRT` appeared on a `DISPLAY` statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenSyntaxPresence {
    /// No screen clause or `CRT` target seen yet.
    NoneSeen,
    /// At least one screen clause or `CRT` target was seen.
    Seen,
}

/// Distinguishes standard `SCREEN SECTION` items from ACUCOBOL graphical controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GraphicalEntryKind {
    /// Standard character-mode screen item.
    Standard,
    /// ACUCOBOL graphical control (`LIST-BOX`, `ENTRY-FIELD`, etc.).
    GraphicalControl,
}

/// Whether a `SCREEN SECTION` graphical geometry clause referenced a runtime data item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataItemPositionPresence {
    /// Only literal/constant geometry coordinates seen.
    LiteralOnly,
    /// At least one `LINES` or `SIZE` coordinate referenced a data item.
    FromDataItem,
}

/// Mutable accumulator for `parse_display_stmt_m19`.
struct DisplayParseAccum {
    /// Staged `DISPLAY` operand items.
    items: Vec<ScreenDisplayItemAst>,
    /// Last `UPON <device>` target.
    upon: Option<SymbolId>,
    /// Trailing statement-level `UPON` target with span.
    trailing_upon: Option<(SymbolId, SourceSpan)>,
    /// Line advancing mode.
    advancing: DisplayAdvancing,
    /// Span of `NO ADVANCING`.
    no_advancing_span: Option<SourceSpan>,
    /// Whether any M19 screen clause or `UPON CRT` appeared.
    screen_syntax: ScreenSyntaxPresence,
}
