//! Resilient recursive-descent COBOL parser cursor and multi-unit compilation-group driver.

/// ISO/IEC 1989:2023 (`COBOL-2023`) Asynchronous Execution and MCS statement parser.
pub mod cobol2023;
/// ANSI COBOL-68/74/85 Communications Module parser.
pub mod comm;
/// `DATA DIVISION` section, `FD`/`SD`/`RD`, screen, and arbitrary-order `01`..`88` entry parser.
pub mod data;
/// Pratt expression, `DataRef` subscript/refmod, and abbreviated relation condition parser.
pub mod expr_cond;
/// `IDENTIFICATION` and `ENVIRONMENT` division parser.
pub mod ident_env;
/// Milestone M18 (`REPORT SECTION`) and Milestone M19 (`SCREEN SECTION` & extended I/O)
///
/// parser.
pub mod report_screen;
/// `PROCEDURE DIVISION`, `DECLARATIVES`, section/paragraph, and 47-verb statement parser.
pub mod stmt;
/// Auxiliary `PROCEDURE DIVISION` statement diagnostics (`EXAMINE`, conventions, `NEXT SENTENCE`,
///
/// and control-flow checks).
pub mod stmt_diag;
/// `>>COBOL-WORDS` and Micro Focus `$SET` reserved-word alias/override table builder.
pub mod word_directives;

/// Submodule `cursor_core` of `parser`.
mod cursor_core;
/// Submodule `group_driver` of `parser`.
mod group_driver;

use crate::ast::CompilationGroup;
use crate::token::{Token, TokenKind};
use coblang_common::{Result, SourceSpan, SymbolId};
use coblang_diag::{DiagnosticSink, DialectConfig, SymbolInterner};
use coblang_pp::NormalizedLine;
use std::collections::{BTreeMap, BTreeSet};

pub use self::cursor_core::{parse_tokens, parse_tokens_with_limits};

/// Deterministic step and recursion ceilings guarding [`Parser`] against runaway loops or stack overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParserLimits {
    /// Maximum parser cursor ticks permitted per compilation group (`4_000_000` by default).
    pub max_steps: usize,
    /// Maximum recursive-descent nesting depth (`256` by default).
    pub max_depth: usize,
}

/// Tracks whether `REPOSITORY. FUNCTION ALL INTRINSIC` is active in the current unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum BareAllIntrinsics {
    /// Only explicitly listed bare functions are active.
    #[default]
    Disabled,
    /// `FUNCTION ALL INTRINSIC` was specified in `REPOSITORY`.
    Enabled,
}

/// Sub-category of an ACUCOBOL `USAGE HANDLE [OF ...]` data item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum HandleSubkind {
    /// Untyped generic `USAGE HANDLE`.
    Generic,
    /// `USAGE HANDLE OF THREAD`.
    Thread,
    /// `USAGE HANDLE OF WINDOW` / `SUBWINDOW` / `FONT`.
    Window,
    /// `USAGE HANDLE OF MENU`.
    Menu,
    /// `USAGE HANDLE OF <graphical-control>`.
    Control,
}

/// Tracks whether an `OPTIONS. ENTRY-CONVENTION ...` clause was declared in the active unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum OptionsEntryConvState {
    /// No `ENTRY-CONVENTION` declared in `OPTIONS.`.
    #[default]
    NoneSpecified,
    /// `ENTRY-CONVENTION` was declared in `OPTIONS.`.
    Specified,
}

/// Parameter or noise-word slot in a CODASYL `COBOL-60` `DEFINE` macro-verb format template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MacroFormatItem {
    /// Formal parameter placeholder bound to an actual argument at call sites.
    Param(SymbolId),
    /// Optional noise keyword in `DEFINE ... FORMAT IS ...` (`TO`, `FROM`, `BY`, `INTO`, `GIVING`, `WITH`).
    NoiseWord(SymbolId),
}

/// Body of a CODASYL `COBOL-60` `DEFINE` macro-verb (`AS <statements>` vs `PROCEDURE IS <paragraph>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MacroVerbBody {
    /// Inline template token stream ending with `TokenKind::Eof`.
    InlineTokens(Vec<Token>),
    /// Out-of-line procedure target (`DEFINE V FORMAT IS ... PROCEDURE IS P-IMPL.`).
    ProcedureTarget(SymbolId),
}

/// Registered CODASYL `COBOL-60` `DEFINE` macro-verb specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DefinedMacroVerb {
    /// Ordered format items (formal parameters and optional noise words).
    pub(crate) format: Vec<MacroFormatItem>,
    /// Macro implementation body.
    pub(crate) body: MacroVerbBody,
}

/// Indicates whether an explicit `IDENTIFICATION DIVISION.` header preceded a compilation unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentHeaderPresence {
    /// `IDENTIFICATION DIVISION.` / `ID DIVISION.` header was present.
    Present,
    /// No explicit division header preceded the unit.
    Absent,
}

/// Stateful token-stream cursor for resilient COBOL parsing.
#[derive(Debug)]
pub struct Parser<'a> {
    /// Lexed token slice ending with `TokenKind::Eof`.
    pub(crate) tokens: &'a [Token],
    /// Current read index in `tokens`.
    pub(crate) pos: usize,
    /// Fallback EOF span.
    pub(crate) eof_span: SourceSpan,
    /// Active dialect configuration.
    pub(crate) dialect: &'a DialectConfig,
    /// Symbol interner for looking up canonical uppercase spellings and synthesizing fallback IDs.
    pub(crate) interner: &'a mut SymbolInterner,
    /// Compiler diagnostic sink.
    pub(crate) sink: &'a mut DiagnosticSink,
    /// Current parser operation count.
    pub(crate) steps: usize,
    /// Maximum permitted parser operation count.
    pub(crate) max_steps: usize,
    /// Current recursive-descent nesting depth.
    pub(crate) depth: usize,
    /// Maximum permitted recursive-descent nesting depth.
    pub(crate) max_depth: usize,
    /// Active open-parenthesis depth inside expressions, subscripts, and conditions.
    pub(crate) paren_depth: u32,
    /// Non-zero when parsing direct argument expressions inside a `FUNCTION` / bare UDF call.
    pub(crate) in_fn_arg_list: u32,
    /// Non-zero when parsing direct subscript items inside `data-name(...)`.
    pub(crate) in_subscript_parens: u32,
    /// Nesting depth inside inline `PERFORM ... END-PERFORM` statement blocks.
    pub(crate) inline_perform_depth: u32,
    /// `TYPEDEF` symbols declared in the active unit's `DATA DIVISION`.
    pub(crate) declared_typedef_names: BTreeSet<SymbolId>,
    /// `SPECIAL-NAMES. CLASS` symbols declared in the active compilation unit.
    pub(crate) declared_classes: BTreeSet<SymbolId>,
    /// Symbols declared in `REPOSITORY. FUNCTION ...` for bare (no-`FUNCTION`) invocation.
    pub(crate) bare_functions: BTreeSet<SymbolId>,
    /// Non-intrinsic user functions declared in `REPOSITORY. FUNCTION ...` (`syn_definition/0022`).
    pub(crate) repo_user_functions: BTreeSet<SymbolId>,
    /// Stack of enclosing active `PROGRAM-ID` symbols for outer `END PROGRAM` unwinding (`syn_definition/0047`).
    pub(crate) open_program_names: Vec<SymbolId>,
    /// Whether `REPOSITORY. FUNCTION ALL INTRINSIC` was declared in the active unit.
    pub(crate) bare_all_intrinsics: BareAllIntrinsics,
    /// Data item names declared in the active unit's `DATA DIVISION`.
    pub(crate) declared_data_names: BTreeSet<SymbolId>,
    /// Level-88 condition-name and `SPECIAL-NAMES` switch-status symbols in the active unit.
    pub(crate) condition_names: BTreeSet<SymbolId>,
    /// Non-boolean `01`..`49`/`66`/`77`/`78`/`CONSTANT` symbols in the active unit.
    pub(crate) non_cond_data_names: BTreeSet<SymbolId>,
    /// `SPECIAL-NAMES. CALL-CONVENTION` mnemonic names declared in the active unit.
    pub(crate) call_conventions: BTreeSet<SymbolId>,
    /// Whether `OPTIONS. ENTRY-CONVENTION` was declared in the active unit.
    pub(crate) options_entry_conv: OptionsEntryConvState,
    /// Integer `78`-level / `01 ... CONSTANT` values declared in the active unit (`OCCURS MAX-SUB`).
    pub(crate) level_78_ints: BTreeMap<SymbolId, u32>,
    /// Declared elementary data item byte lengths for `CONSTANT AS BYTE-LENGTH OF` and `UNSTRING` temporaries.
    pub(crate) data_item_sizes: BTreeMap<SymbolId, u32>,
    /// Synthesized `WORKING-STORAGE` entries emitted for expression-source `UNSTRING` statements.
    pub(crate) synth_ws_entries: Vec<crate::ast::data_div::DataEntry>,
    /// Sorted `(byte_offset, 1-based line_no)` entries of the root source file.
    pub(crate) root_line_map: &'a [(u32, u32)],
    /// ACUCOBOL `USAGE HANDLE` item subkinds declared in the active unit.
    pub(crate) handle_items: BTreeMap<SymbolId, HandleSubkind>,
    /// CODASYL `COBOL-60` `DEFINE` user macro-verbs declared in the active unit.
    pub(crate) defined_macro_verbs: BTreeMap<SymbolId, DefinedMacroVerb>,
    /// Active `>>COBOL-WORDS`, `$SET`, and `-freserved=` word override table.
    pub(crate) word_directives: word_directives::WordDirectiveTable,
}

/// Immutable source-line, dialect, and budget inputs for [`parse_tokens_with_directives`].
pub(crate) struct DirectiveParseEnv<'a> {
    /// Sorted `(byte_offset, line_no)` entries of the root file.
    pub(crate) root_line_map: &'a [(u32, u32)],
    /// Normalized active source lines for `>>COBOL-WORDS` and `$SET` scanning.
    pub(crate) root_lines: &'a [NormalizedLine],
    /// Active [`DialectConfig`].
    pub(crate) dialect: &'a DialectConfig,
    /// Explicit [`ParserLimits`] step and recursion ceilings.
    pub(crate) limits: ParserLimits,
}

/// Parses a `TokenKind::Eof`-terminated [`Token`] slice with a root `(byte_offset, line_no)` map.
///
/// # Arguments
///
/// * `tokens` - Lexed token stream ending in `TokenKind::Eof`.
/// * `eof_span` - Span covering EOF when `tokens` has no body tokens.
/// * `root_line_map` - Sorted `(byte_offset, line_no)` entries of the root file.
/// * `dialect` - Active [`DialectConfig`].
/// * `limits` - Explicit [`ParserLimits`] step and recursion ceilings.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Mutable [`DiagnosticSink`] receiving syntax diagnostics.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::ResourceLimitExceeded`] if `limits` are exceeded, or propagates
/// symbol interning capacity errors.
pub(crate) fn parse_tokens_with_line_map(
    tokens: &[Token],
    eof_span: SourceSpan,
    root_line_map: &[(u32, u32)],
    dialect: &DialectConfig,
    limits: ParserLimits,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<CompilationGroup> {
    parse_tokens_with_directives(
        tokens,
        eof_span,
        &DirectiveParseEnv {
            root_line_map,
            root_lines: &[],
            dialect,
            limits,
        },
        interner,
        sink,
    )
}

/// Parses a `TokenKind::Eof`-terminated [`Token`] slice with root line map and normalized source lines.
///
/// # Arguments
///
/// * `tokens` - Lexed token stream ending in `TokenKind::Eof`.
/// * `eof_span` - Span covering EOF when `tokens` has no body tokens.
/// * `env` - Line-map, directive source lines, [`DialectConfig`], and [`ParserLimits`].
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Mutable [`DiagnosticSink`] receiving syntax diagnostics.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::ResourceLimitExceeded`] if `env.limits` are exceeded, or propagates
/// symbol interning capacity errors.
pub(crate) fn parse_tokens_with_directives(
    tokens: &[Token],
    eof_span: SourceSpan,
    env: &DirectiveParseEnv<'_>,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<CompilationGroup> {
    let word_directives = word_directives::WordDirectiveTable::from_dialect_and_lines(
        env.dialect,
        env.root_lines,
        interner,
        sink,
    )?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        eof_span,
        dialect: env.dialect,
        interner,
        sink,
        steps: 0,
        max_steps: env.limits.max_steps,
        depth: 0,
        max_depth: env.limits.max_depth,
        paren_depth: 0,
        in_fn_arg_list: 0,
        in_subscript_parens: 0,
        inline_perform_depth: 0,
        declared_typedef_names: BTreeSet::new(),
        declared_classes: BTreeSet::new(),
        bare_functions: BTreeSet::new(),
        repo_user_functions: BTreeSet::new(),
        open_program_names: Vec::new(),
        bare_all_intrinsics: BareAllIntrinsics::Disabled,
        declared_data_names: BTreeSet::new(),
        condition_names: BTreeSet::new(),
        non_cond_data_names: BTreeSet::new(),
        call_conventions: BTreeSet::new(),
        options_entry_conv: OptionsEntryConvState::NoneSpecified,
        level_78_ints: BTreeMap::new(),
        data_item_sizes: BTreeMap::new(),
        synth_ws_entries: Vec::new(),
        root_line_map: env.root_line_map,
        handle_items: BTreeMap::new(),
        defined_macro_verbs: BTreeMap::new(),
        word_directives,
    };
    parser.parse_compilation_group()
}

/// Static sentinel EOF token returned by [`Parser::peek`] when `pos` is past the slice end.
pub(crate) static SENTINEL_EOF: Token = Token {
    kind: TokenKind::Eof,
    span: SourceSpan {
        file_id: coblang_common::FileId::new(0),
        start: coblang_common::ByteOffset::ZERO,
        len: coblang_common::ByteLength::ZERO,
        expansion_id: coblang_common::ExpansionId::ROOT,
    },
};
