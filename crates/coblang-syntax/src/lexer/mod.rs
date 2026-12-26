//! Context-sensitive COBOL lexical analyzer over preprocessed [`coblang_pp::PpToken`] streams.

/// Submodule `directives_and_spans` of `lexer`.
mod directives_and_spans;
/// Submodule `literals` of `lexer`.
mod literals;
/// Submodule `scanner_core` of `lexer`.
mod scanner_core;

use crate::token::{DecimalCommaMode, LexerMode, StringPrefix};
use coblang_common::SourceSpan;
use coblang_diag::{DiagnosticSink, DialectConfig, SymbolInterner};
use coblang_pp::PpToken;

pub use self::literals::lex_tokens;

/// Double-quote character (`0x22`).
const DQ: char = '\u{0022}';

/// Tracks whether scanning is currently within `IDENTIFICATION DIVISION` header paragraphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdentDivisionState {
    /// Inside `IDENTIFICATION DIVISION` (comment-entry paragraphs like `AUTHOR.` may appear).
    Active,
    /// Inside `ENVIRONMENT`, `DATA`, or `PROCEDURE` division.
    Exited,
}

/// Tracks whether scanning is currently within `PROCEDURE DIVISION` and at the opening of a paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcNoteState {
    /// Outside `PROCEDURE DIVISION`.
    OutsideProcedure,
    /// Inside `PROCEDURE DIVISION`, not immediately after a paragraph header period.
    InProcedureBody,
    /// Immediately after `<paragraph-name> .` (a leading `NOTE` skips the entire paragraph).
    AfterParagraphHeader,
}

/// Classifies syntactic context of an unsigned all-digit token (`00001.` vs `PERFORM 00001` vs literal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumericLabelKind {
    /// Ordinary numeric literal subject to `max_pic_digits`.
    NotLabel,
    /// Level-number or `PERFORM`/`GO TO`/`ALTER` procedure target reference.
    ReferenceOrLevel,
    /// Paragraph or `SECTION` header definition carrying its diagnostic span.
    HeaderDefinition(SourceSpan),
}

/// Stateful context-sensitive COBOL lexer converting [`PpToken`]s into typed `Token`s.
#[derive(Debug)]
pub struct Lexer<'a> {
    /// Input preprocessed token slice.
    pp_tokens: &'a [PpToken],
    /// Current read cursor into `pp_tokens`.
    cursor: usize,
    /// Active scanner mode (`Normal`, `Picture`, or `IdCommentParagraph`).
    mode: LexerMode,
    /// Active decimal-point character convention (`PeriodIsDecimal` vs `CommaIsDecimal`).
    decimal_mode: DecimalCommaMode,
    /// Tracks whether `IDENTIFICATION DIVISION` comment paragraphs are active.
    ident_state: IdentDivisionState,
    /// Tracks `PROCEDURE DIVISION` paragraph headers for CODASYL `NOTE` commentary scanning.
    proc_note_state: ProcNoteState,
    /// Uppercase spelling of the most recently emitted `Word` token (for procedure label disambiguation).
    prev_word: Option<String>,
    /// Active dialect configuration profile.
    dialect: &'a DialectConfig,
    /// Shared identifier/symbol interner.
    interner: &'a mut SymbolInterner,
    /// Compiler diagnostic sink.
    sink: &'a mut DiagnosticSink,
}

/// Distinguishes standard `N"..."` from two-character `NC"..."` national prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NationalPrefixForm {
    /// Standard prefix (or non-`NC` literal).
    Standard,
    /// Two-character `NC"..."` national-character literal prefix.
    TwoCharNc,
}

/// Tracks whether a string literal carried the `L"..."` long-literal prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiteralPrefixLFlag {
    /// Not `L`-prefixed.
    Unprefixed,
    /// `L"..."` long-literal prefix present.
    LongPrefixed,
}

/// Policy governing odd hexadecimal nibble counts in hex-encoded literals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OddNibblePolicy {
    /// Odd hex digit counts emit a lexical diagnostic (`X"..."`).
    Forbid,
    /// Odd hex digit counts are left-padded with a leading `0` nibble (`BX"..."`).
    PadLeadingZero,
}

/// Structured prefix metadata decoded from the leading characters of a string literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedStringPrefix {
    /// Canonical [`StringPrefix`] kind.
    prefix: StringPrefix,
    /// Byte length of the leading prefix before the opening quote.
    prefix_len: usize,
    /// Whether the literal used `NC"..."`.
    nc_form: NationalPrefixForm,
    /// Whether the literal used `L"..."`.
    l_flag: LiteralPrefixLFlag,
}
