//! Fixed, Free, Variable, COBOLX, X/Open, Terminal, and Auto reference-format line normalizer.

/// Submodule `directives` of `format`.
mod directives;
/// Submodule `fixed_var` of `format`.
mod fixed_var;
/// Submodule `free_auto` of `format`.
mod free_auto;
/// Submodule `types` of `format`.
mod types;

use coblang_common::SourceSpan;
use coblang_diag::AreaCheckMode;

pub use self::free_auto::strip_floating_comment;
pub use self::types::{normalize_file, normalize_text};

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
    /// Byte span in the originating `SourceFile`.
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

/// Vendor comment extension toggles resolved from `DialectConfig`.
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

/// Outcome of validating a `$SET SOURCEFORMAT` / `>>SET SOURCEFORMAT` argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceFormatArgStatus {
    /// Argument was consumed cleanly (valid or diagnosed unknown option).
    Consumed,
    /// Argument had a mismatched or unterminated quote delimiter.
    UnclosedLiteral,
}
