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

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{CoblangError, Dialect, ResourceLimitKind, Result, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_pp::{MarginZone, NormalizedLine};

use crate::ast::{
    ClassCompartment, ClassUnit, CompilationGroup, CompilationUnit, DataDivision,
    EnvironmentDivision, FunctionUnit, IdentificationDivision, InterfaceUnit, MethodUnit,
    OptionsParagraph, ProcedureDivision, ProgramAttributes, ProgramIdClause, ProgramUnit,
};
use crate::token::{Token, TokenKind};

/// Deterministic step and recursion ceilings guarding [`Parser`] against runaway loops or stack overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParserLimits {
    /// Maximum parser cursor ticks permitted per compilation group (`4_000_000` by default).
    pub max_steps: usize,
    /// Maximum recursive-descent nesting depth (`256` by default).
    pub max_depth: usize,
}

impl Default for ParserLimits {
    /// Returns production parser safeguard ceilings (`4_000_000` steps, `256` depth).
    fn default() -> Self {
        Self::new(4_000_000, 256)
    }
}

impl ParserLimits {
    /// Constructs explicit [`ParserLimits`].
    ///
    /// # Arguments
    ///
    /// * `max_steps` - Maximum parser cursor ticks permitted.
    /// * `max_depth` - Maximum recursive-descent nesting depth permitted.
    #[must_use]
    pub const fn new(max_steps: usize, max_depth: usize) -> Self {
        Self {
            max_steps,
            max_depth,
        }
    }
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

/// Parses a `TokenKind::Eof`-terminated [`Token`] slice into a [`CompilationGroup`] under default [`ParserLimits`].
///
/// # Arguments
///
/// * `tokens` - Lexed token stream ending in `TokenKind::Eof`.
/// * `eof_span` - Span covering EOF when `tokens` has no body tokens.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Mutable [`DiagnosticSink`] receiving syntax diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning or parser budgets fail.
pub fn parse_tokens(
    tokens: &[Token],
    eof_span: SourceSpan,
    dialect: &DialectConfig,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<CompilationGroup> {
    parse_tokens_with_limits(
        tokens,
        eof_span,
        dialect,
        ParserLimits::default(),
        interner,
        sink,
    )
}

/// Parses a `TokenKind::Eof`-terminated [`Token`] slice under explicit [`ParserLimits`].
///
/// # Arguments
///
/// * `tokens` - Lexed token stream ending in `TokenKind::Eof`.
/// * `eof_span` - Span covering EOF when `tokens` has no body tokens.
/// * `dialect` - Active [`DialectConfig`].
/// * `limits` - Explicit [`ParserLimits`] step and recursion ceilings.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Mutable [`DiagnosticSink`] receiving syntax diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::ResourceLimitExceeded`] if `limits` are exceeded, or propagates
/// symbol interning capacity errors.
pub fn parse_tokens_with_limits(
    tokens: &[Token],
    eof_span: SourceSpan,
    dialect: &DialectConfig,
    limits: ParserLimits,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<CompilationGroup> {
    parse_tokens_with_line_map(tokens, eof_span, &[], dialect, limits, interner, sink)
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
/// Returns [`CoblangError::ResourceLimitExceeded`] if `limits` are exceeded, or propagates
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
/// Returns [`CoblangError::ResourceLimitExceeded`] if `env.limits` are exceeded, or propagates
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

impl Parser<'_> {
    /// Resolves the 1-based physical line number of `span` in the root file, defaulting to `1`.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span to resolve.
    #[must_use]
    pub(crate) fn line_no_for_span(&self, span: SourceSpan) -> u32 {
        let target = span.start.as_u32();
        let idx = self
            .root_line_map
            .partition_point(|&(off, _)| off <= target);
        idx.checked_sub(1)
            .and_then(|i| self.root_line_map.get(i))
            .map_or(1, |&(_, ln)| ln)
    }

    /// Increments the parser step counter and enforces `self.max_steps`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ResourceLimitExceeded`] if `self.steps` exceeds `self.max_steps`.
    pub(crate) const fn tick(&mut self) -> Result<()> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.max_steps {
            return Err(CoblangError::ResourceLimitExceeded {
                resource: ResourceLimitKind::ParseSteps,
                limit: self.max_steps,
                observed: self.steps,
            });
        }
        Ok(())
    }

    /// Increments recursion depth and enforces `self.max_depth`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ResourceLimitExceeded`] if nesting depth exceeds `self.max_depth`.
    pub(crate) const fn enter_depth(&mut self) -> Result<()> {
        let next = self.depth.saturating_add(1);
        if next > self.max_depth {
            return Err(CoblangError::ResourceLimitExceeded {
                resource: ResourceLimitKind::ParseRecursionDepth,
                limit: self.max_depth,
                observed: next,
            });
        }
        self.depth = next;
        Ok(())
    }

    /// Decrements recursion depth when leaving a nested production.
    pub(crate) const fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Advances past an opening `(` and increments `self.paren_depth`.
    pub(crate) fn enter_paren(&mut self) {
        self.advance();
        self.paren_depth = self.paren_depth.saturating_add(1);
    }

    /// Decrements `self.paren_depth` and consumes the matching `)` (or emits a syntax error).
    pub(crate) fn exit_paren(&mut self) -> SourceSpan {
        self.paren_depth = self.paren_depth.saturating_sub(1);
        self.consume_rparen()
    }

    /// Parses all top-level compilation units (`PROGRAM`, `FUNCTION`, `CLASS`, `INTERFACE`) in the file.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_compilation_group(&mut self) -> Result<CompilationGroup> {
        let start_span = self.current_span();
        let had_non_eof = !self.at_eof();
        let mut units = Vec::new();
        self.skip_noise();
        self.skip_top_level_directive_cards();

        while !self.at_eof() {
            self.tick()?;
            let before = self.pos;
            let unit = self.parse_single_top_unit()?;
            units.push(unit);
            self.skip_noise();
            self.skip_top_level_directive_cards();
            if self.pos == before {
                self.advance();
            }
        }

        if units.is_empty() {
            let pre_emitted_prog_id = !had_non_eof
                && self
                    .sink
                    .diagnostics()
                    .iter()
                    .any(|d| d.message == "PROGRAM-ID header missing");
            if self.is_explicitly_relaxed() {
                if pre_emitted_prog_id {
                    self.sink
                        .downgrade_empty_unit_errors(WarningGroup::Others, start_span);
                } else {
                    self.emit_missing_header(start_span, "PROGRAM-ID");
                }
                let anon = self.interner.intern("__ANONYMOUS_PROGRAM")?;
                units.push(CompilationUnit::Program(ProgramUnit {
                    identification: IdentificationDivision {
                        program_id: ProgramIdClause {
                            name: anon,
                            raw_name: None,
                            external_alias: None,
                            attributes: ProgramAttributes::default(),
                            span: start_span,
                        },
                        options: OptionsParagraph::default(),
                        span: start_span,
                    },
                    environment: EnvironmentDivision::default(),
                    data: DataDivision::default(),
                    procedure: ProcedureDivision::default(),
                    nested_programs: Vec::new(),
                    span: start_span,
                }));
            } else if !pre_emitted_prog_id
                && (had_non_eof || self.dialect.base_dialect == Dialect::Gnu)
            {
                self.emit_missing_header(start_span, "PROGRAM-ID");
            }
        }

        let end_span = units.last().map_or(start_span, unit_span);
        Ok(CompilationGroup {
            units,
            turn_directives: Vec::new(),
            dpc_in_data_directives: Vec::new(),
            span: start_span.merge(end_span),
        })
    }

    /// Dispatches a top-level unit (`PROGRAM`, `FUNCTION`, `CLASS`, or `INTERFACE`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_single_top_unit(&mut self) -> Result<CompilationUnit> {
        self.declared_typedef_names.clear();
        self.declared_classes.clear();
        self.bare_functions.clear();
        self.repo_user_functions.clear();
        self.open_program_names.clear();
        self.bare_all_intrinsics = BareAllIntrinsics::Disabled;
        self.declared_data_names.clear();
        self.condition_names.clear();
        self.non_cond_data_names.clear();
        self.call_conventions.clear();
        self.options_entry_conv = OptionsEntryConvState::NoneSpecified;
        self.level_78_ints.clear();
        self.data_item_sizes.clear();
        self.synth_ws_entries.clear();
        self.handle_items.clear();
        self.defined_macro_verbs.clear();
        let start_span = self.current_span();
        let had_ident_header = self.consume_ident_division_header();

        if self.at_word("FUNCTION-ID") {
            let func = self.parse_function_unit(start_span)?;
            return Ok(CompilationUnit::Function(func));
        }
        if self.at_word("CLASS-ID") {
            let cls = self.parse_class_unit(start_span)?;
            return Ok(CompilationUnit::Class(cls));
        }
        if self.at_word("INTERFACE-ID") {
            let iface = self.parse_interface_unit(start_span)?;
            return Ok(CompilationUnit::Interface(iface));
        }

        let prog = self.parse_program_unit(start_span, had_ident_header)?;
        Ok(CompilationUnit::Program(prog))
    }

    /// Parses a `PROGRAM-ID` compilation unit (and any contained nested subprograms).
    ///
    /// # Arguments
    ///
    /// * `start_span` - Opening span of the unit.
    /// * `ident_header` - Whether an explicit `IDENTIFICATION DIVISION.` header was consumed.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_program_unit(
        &mut self,
        start_span: SourceSpan,
        ident_header: IdentHeaderPresence,
    ) -> Result<ProgramUnit> {
        self.validate_ident_division_header(ident_header);

        let program_id = if self.at_word("PROGRAM-ID") {
            self.parse_program_id_clause()?
        } else {
            self.recover_missing_program_id(start_span, ident_header)?
        };

        let options = self.parse_optional_options_paragraph();
        let ident_end = options.span.unwrap_or(program_id.span);
        let identification = IdentificationDivision {
            program_id,
            options,
            span: start_span.merge(ident_end),
        };

        let environment = self.parse_optional_environment_division()?;
        let mut data = self.parse_optional_data_division()?;
        let procedure = self.parse_optional_procedure_division()?;
        if !self.synth_ws_entries.is_empty() {
            if data.span.is_none() {
                data.span = Some(start_span);
            }
            data.working_storage.append(&mut self.synth_ws_entries);
        }

        if procedure.span.is_none() && !self.at_eof() && self.starts_nested_program() {
            self.emit_missing_header(self.current_span(), "PROCEDURE DIVISION");
        }
        self.open_program_names.push(identification.program_id.name);
        let nested_programs = self.parse_nested_program_units()?;
        let _ignored = self.open_program_names.pop();

        let default_end = procedure
            .span
            .or(data.span)
            .or(environment.span)
            .unwrap_or(identification.span);
        let end_span =
            self.maybe_consume_end_program_marker(identification.program_id.name, default_end);

        Ok(ProgramUnit {
            identification,
            environment,
            data,
            procedure,
            nested_programs,
            span: start_span.merge(end_span),
        })
    }

    /// Validates `IDENTIFICATION DIVISION` header presence or duplicate headers at the start of a program unit.
    ///
    /// # Arguments
    ///
    /// * `ident_header` - Whether an explicit `IDENTIFICATION DIVISION.` header was already consumed.
    fn validate_ident_division_header(&mut self, ident_header: IdentHeaderPresence) {
        if ident_header == IdentHeaderPresence::Present
            && (self.at_word("IDENTIFICATION") || self.at_word("ID"))
            && self.peek_word_at(1, "DIVISION")
        {
            self.emit_syntax_error(
                self.current_span(),
                "syntax error, unexpected IDENTIFICATION, expecting CLASS-ID or FUNCTION-ID or INTERFACE-ID or PROGRAM-ID",
            );
            while (self.at_word("IDENTIFICATION") || self.at_word("ID"))
                && self.peek_word_at(1, "DIVISION")
            {
                let _ignored = self.consume_ident_division_header();
            }
        } else if ident_header == IdentHeaderPresence::Absent
            && !self.is_explicitly_relaxed()
            && !self.dialect.is_gcobol_flavor()
            && matches!(
                self.dialect.base_dialect,
                Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
            )
        {
            self.emit_syntax_error(
                self.current_span(),
                "IDENTIFICATION DIVISION header missing",
            );
        } else if ident_header == IdentHeaderPresence::Absent
            && self.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
            && matches!(
                self.dialect.base_dialect,
                Dialect::Cobol85 | Dialect::Ibm | Dialect::Bs2000
            )
            && !self.at_word("PROGRAM-ID")
        {
            self.emit_syntax_error(
                self.current_span(),
                "expected `IDENTIFICATION DIVISION.` header",
            );
        }
    }

    /// Consumes a trailing `END PROGRAM <name>.` marker unless it belongs to an enclosing ancestor program.
    ///
    /// # Arguments
    ///
    /// * `prog_name` - Current program unit's `PROGRAM-ID` [`SymbolId`].
    /// * `default_end` - Fallback end [`SourceSpan`] when no `END PROGRAM` belongs to this unit.
    fn maybe_consume_end_program_marker(
        &mut self,
        prog_name: SymbolId,
        default_end: SourceSpan,
    ) -> SourceSpan {
        if self.at_word("END") && self.peek_word_at(1, "PROGRAM") {
            let belongs_to_ancestor = self
                .tokens
                .get(self.pos.saturating_add(2))
                .and_then(|tok| match &tok.kind {
                    TokenKind::Word { sym, .. } => Some(*sym),
                    TokenKind::StringLit { bytes, .. } => {
                        std::str::from_utf8(bytes).ok().and_then(|s| {
                            let norm = if s.is_empty() || s.trim().is_empty() {
                                " "
                            } else {
                                s.trim()
                            };
                            self.open_program_names
                                .iter()
                                .copied()
                                .find(|&p| self.interner.resolve_original(p).ok() == Some(norm))
                        })
                    }
                    _ => None,
                })
                .is_some_and(|end_sym| {
                    end_sym != prog_name && self.open_program_names.contains(&end_sym)
                });
            if !belongs_to_ancestor {
                return self.consume_end_unit_marker("PROGRAM", Some(prog_name));
            }
        }
        default_end
    }

    /// Parses zero or more nested `PROGRAM-ID` subprograms while isolating outer unit symbol sets.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_nested_program_units(&mut self) -> Result<Vec<ProgramUnit>> {
        let mut nested_programs = Vec::new();
        while !self.at_eof() && self.starts_nested_program() {
            self.enter_depth()?;
            let saved_classes = self.declared_classes.clone();
            let saved_bare_fns = self.bare_functions.clone();
            let saved_repo_fns = self.repo_user_functions.clone();
            let saved_bare_all = self.bare_all_intrinsics;
            let saved_data_names = std::mem::take(&mut self.declared_data_names);
            let saved_cond_names = std::mem::take(&mut self.condition_names);
            let saved_non_cond = std::mem::take(&mut self.non_cond_data_names);
            let saved_call_convs = self.call_conventions.clone();
            let saved_entry_conv = std::mem::replace(
                &mut self.options_entry_conv,
                OptionsEntryConvState::NoneSpecified,
            );
            let saved_78_ints = self.level_78_ints.clone();
            let saved_sizes = self.data_item_sizes.clone();
            let saved_synth = std::mem::take(&mut self.synth_ws_entries);
            let nested_start = self.current_span();
            self.reject_in_pre_cobol85("nested program", nested_start);
            let nested_hdr = self.consume_ident_division_header();
            let nested_res = if self.at_word("FUNCTION-ID") {
                self.emit_syntax_error(
                    self.current_span(),
                    "functions may not be defined within a program/function",
                );
                let res = self.parse_function_unit(nested_start);
                res.map(|_| None)
            } else {
                self.parse_program_unit(nested_start, nested_hdr).map(Some)
            };
            self.declared_classes = saved_classes;
            self.bare_functions = saved_bare_fns;
            self.repo_user_functions = saved_repo_fns;
            self.bare_all_intrinsics = saved_bare_all;
            self.declared_data_names = saved_data_names;
            self.condition_names = saved_cond_names;
            self.non_cond_data_names = saved_non_cond;
            self.call_conventions = saved_call_convs;
            self.options_entry_conv = saved_entry_conv;
            self.level_78_ints = saved_78_ints;
            self.data_item_sizes = saved_sizes;
            self.synth_ws_entries = saved_synth;
            self.exit_depth();
            if let Some(unit) = nested_res? {
                nested_programs.push(unit);
            }
        }
        Ok(nested_programs)
    }

    /// Synthesizes an anonymous [`ProgramIdClause`] and emits strict-mode diagnostics when `PROGRAM-ID.` is omitted.
    ///
    /// # Arguments
    ///
    /// * `start_span` - Opening span of the unit.
    /// * `ident_header` - Whether an explicit `IDENTIFICATION DIVISION.` header preceded this position.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning the anonymous program identifier.
    fn recover_missing_program_id(
        &mut self,
        start_span: SourceSpan,
        ident_header: IdentHeaderPresence,
    ) -> Result<ProgramIdClause> {
        if ident_header == IdentHeaderPresence::Absent && self.current_word() == Some("BEGIN") {
            let b_sp = self.current_span();
            self.emit_syntax_error(b_sp, "`PROGRAM-ID.` header missing");
            self.emit_syntax_error(b_sp, "`PROCEDURE DIVISION.` header missing");
            self.emit_syntax_error(b_sp, "syntax error, unexpected `BEGIN`");
            while !self.at_eof() && self.peek().kind != TokenKind::Period {
                self.advance();
            }
            let _ignored = self.consume_period();
            if self.at_word("PROCEDURE") && self.peek_word_at(1, "DIVISION") {
                self.emit_syntax_error(self.current_span(), "syntax error, unexpected `PROCEDURE`");
            }
        } else if ident_header == IdentHeaderPresence::Absent
            && matches!(self.current_word(), Some("PIC" | "PICTURE"))
        {
            let pic_sp = self.current_span();
            self.emit_missing_header(pic_sp, "PROGRAM-ID");
            self.emit_missing_header(pic_sp, "PROCEDURE DIVISION");
            self.emit_syntax_error(pic_sp, "syntax error, unexpected PICTURE");
            self.advance();
            let _ignored = self.consume_word("IS");
            if let TokenKind::PictureString(psym) = self.peek().kind {
                let pstr_sp = self.current_span();
                let raw_pic = self
                    .interner
                    .resolve_original(psym)
                    .unwrap_or("")
                    .to_owned();
                self.advance();
                for ch in raw_pic.chars() {
                    if ch.is_control() {
                        self.emit_syntax_error(
                            pstr_sp,
                            &format!("invalid PICTURE character '{ch}'"),
                        );
                    }
                }
                if let Some((_, after_lparen)) = raw_pic.split_once('(')
                    && let Some((inside, _)) = after_lparen.split_once(')')
                {
                    let cleaned: String = inside.chars().filter(|c| !c.is_control()).collect();
                    if !cleaned.is_empty() && cleaned.bytes().any(|b| !b.is_ascii_digit()) {
                        self.emit_syntax_error(pstr_sp, &format!("'{cleaned}' is not defined"));
                    }
                }
                self.emit_syntax_error(
                    pstr_sp,
                    "PICTURE string must contain at least one valid symbol",
                );
            }
            let _ignored = self.consume_period();
        } else {
            self.emit_missing_header(self.current_span(), "PROGRAM-ID");
            if ident_header == IdentHeaderPresence::Present {
                while !self.at_eof()
                    && !matches!(
                        self.current_word(),
                        Some(
                            "OPTIONS"
                                | "ENVIRONMENT"
                                | "DATA"
                                | "PROCEDURE"
                                | "IDENTIFICATION"
                                | "ID"
                                | "END"
                        )
                    )
                {
                    self.advance();
                }
            }
        }
        let anon = self.interner.intern("__ANONYMOUS_PROGRAM")?;
        Ok(ProgramIdClause {
            name: anon,
            raw_name: None,
            external_alias: None,
            attributes: ProgramAttributes::default(),
            span: start_span,
        })
    }

    /// Parses a `FUNCTION-ID` User-Defined Function unit.
    ///
    /// # Arguments
    ///
    /// * `start_span` - Opening span of the unit.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_function_unit(&mut self, start_span: SourceSpan) -> Result<FunctionUnit> {
        let function_id = self.parse_function_id_clause()?;
        if function_id.prototype == crate::ast::PrototypeKind::Concrete {
            let _ignored = self.bare_functions.insert(function_id.name);
        }
        let options: OptionsParagraph = self.parse_optional_options_paragraph();
        let environment: EnvironmentDivision = self.parse_optional_environment_division()?;
        let data: DataDivision = self.parse_optional_data_division()?;
        let procedure: ProcedureDivision = self.parse_optional_procedure_division()?;
        if procedure.span.is_none() && function_id.prototype == crate::ast::PrototypeKind::Concrete
        {
            let fname = self
                .interner
                .resolve_original(function_id.name)
                .unwrap_or("?")
                .to_owned();
            self.emit_syntax_error(
                self.current_span(),
                &format!("FUNCTION '{fname}' has no PROCEDURE DIVISION"),
            );
        }
        while !self.at_eof() && self.starts_nested_program() {
            self.enter_depth()?;
            let nested_start = self.current_span();
            self.reject_in_pre_cobol85("nested program", nested_start);
            let nested_hdr = self.consume_ident_division_header();
            if self.at_word("FUNCTION-ID") {
                self.emit_syntax_error(
                    self.current_span(),
                    "functions may not be defined within a program/function",
                );
                let nested_fn = self.parse_function_unit(nested_start);
                self.exit_depth();
                let _ignored = nested_fn?;
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "programs may not be defined within a function",
                );
                let nested_pr = self.parse_program_unit(nested_start, nested_hdr);
                self.exit_depth();
                let _ignored = nested_pr?;
            }
        }
        let end_span = if self.at_word("END") && self.peek_word_at(1, "FUNCTION") {
            self.consume_end_unit_marker("FUNCTION", Some(function_id.name))
        } else {
            procedure
                .span
                .or(data.span)
                .or(environment.span)
                .unwrap_or(function_id.span)
        };
        Ok(FunctionUnit {
            function_id,
            options,
            environment,
            data,
            procedure,
            span: start_span.merge(end_span),
        })
    }

    /// Parses an OO `CLASS-ID` unit (`FACTORY` and `OBJECT` compartments).
    ///
    /// # Arguments
    ///
    /// * `start_span` - Opening span of the unit.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_class_unit(&mut self, start_span: SourceSpan) -> Result<ClassUnit> {
        let class_id = self.parse_class_id_clause()?;
        let environment = self.parse_optional_environment_division()?;
        let mut factory = None;
        let mut object = None;

        while !self.at_eof() {
            let _ignored = self.consume_ident_division_header();
            if self.at_word("FACTORY") {
                factory = Some(self.parse_class_compartment("FACTORY")?);
            } else if self.at_word("OBJECT") {
                object = Some(self.parse_class_compartment("OBJECT")?);
            } else {
                break;
            }
        }

        let mut end_span = class_id.span;
        if self.at_word("END") && self.peek_word_at(1, "CLASS") {
            end_span = self.consume_end_unit_marker("CLASS", Some(class_id.name));
        } else if self.at_word("END") && self.peek_word_at(1, "PROGRAM") {
            let err_sp = self.current_span();
            self.emit_syntax_error(
                err_sp,
                "syntax error, unexpected END PROGRAM, expecting FACTORY or OBJECT",
            );
            end_span = self.consume_end_unit_marker("PROGRAM", None);
        }
        Ok(ClassUnit {
            class_id,
            environment,
            factory,
            object,
            span: start_span.merge(end_span),
        })
    }

    /// Parses a `FACTORY.` or `OBJECT.` compartment inside a `CLASS-ID` unit.
    ///
    /// # Arguments
    ///
    /// * `kind_kw` - `"FACTORY"` or `"OBJECT"`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_class_compartment(&mut self, kind_kw: &str) -> Result<ClassCompartment> {
        self.advance();
        let mut implements = Vec::new();
        if self.consume_word("IMPLEMENTS") {
            self.collect_implements_targets(&mut implements);
        }
        self.consume_to_period();
        if self.consume_word("IMPLEMENTS") {
            self.collect_implements_targets(&mut implements);
            let _ignored = self.consume_period();
        }
        let _ignored = self.parse_optional_environment_division()?;
        let data = self.parse_optional_data_division()?;
        let _ignored = self.consume_word("PROCEDURE");
        let _ignored = self.consume_word("DIVISION");
        let _ignored = self.consume_period();

        let mut methods = Vec::new();
        while !self.at_eof() {
            let _ignored = self.consume_ident_division_header();
            if self.at_word("METHOD-ID") {
                methods.push(self.parse_method_unit()?);
            } else {
                break;
            }
        }
        if self.at_word("END") && self.peek_word_at(1, kind_kw) {
            let _ignored = self.consume_end_unit_marker(kind_kw, None);
        }
        Ok(ClassCompartment {
            implements,
            data,
            methods,
        })
    }

    /// Collects interface symbols after `IMPLEMENTS` until `.` or major division header.
    ///
    /// # Arguments
    ///
    /// * `out` - Output `(interface_sym, span)` vector.
    fn collect_implements_targets(&mut self, out: &mut Vec<(SymbolId, SourceSpan)>) {
        while !self.at_end_or_period() && !self.starts_major_division() {
            if let Some((sym, sp, _)) = self.eat_word() {
                out.push((sym, sp));
            } else {
                break;
            }
        }
    }

    /// Parses an OO `INTERFACE-ID` unit.
    ///
    /// # Arguments
    ///
    /// * `start_span` - Opening span of the unit.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_interface_unit(&mut self, start_span: SourceSpan) -> Result<InterfaceUnit> {
        let interface_id = self.parse_interface_id_clause()?;
        let environment = self.parse_optional_environment_division()?;
        let _ignored = self.consume_word("PROCEDURE");
        let _ignored = self.consume_word("DIVISION");
        let _ignored = self.consume_period();

        let mut methods = Vec::new();
        while !self.at_eof() {
            let _ignored = self.consume_ident_division_header();
            if self.at_word("METHOD-ID") {
                methods.push(self.parse_method_unit()?);
            } else {
                break;
            }
        }
        let end_span = if self.at_word("END") && self.peek_word_at(1, "INTERFACE") {
            self.consume_end_unit_marker("INTERFACE", Some(interface_id.name))
        } else {
            interface_id.span
        };
        Ok(InterfaceUnit {
            interface_id,
            environment,
            methods,
            span: start_span.merge(end_span),
        })
    }

    /// Parses a single `METHOD-ID` unit.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_method_unit(&mut self) -> Result<MethodUnit> {
        let start = self.current_span();
        let method_id = self.parse_method_id_clause()?;
        let environment = self.parse_optional_environment_division()?;
        let data = self.parse_optional_data_division()?;
        let procedure = self.parse_optional_procedure_division()?;
        let mut end_span = procedure.span.unwrap_or(method_id.span);
        let expected = match method_id.property_role {
            crate::ast::MethodPropertyRole::StandardMethod => Some(method_id.name),
            crate::ast::MethodPropertyRole::GetProperty
            | crate::ast::MethodPropertyRole::SetProperty => None,
        };
        if self.at_word("END") && self.peek_word_at(1, "METHOD") {
            end_span = self.consume_end_unit_marker("METHOD", expected);
        }
        Ok(MethodUnit {
            method_id,
            environment,
            data,
            procedure,
            span: start.merge(end_span),
        })
    }

    /// Checks whether the current cursor starts a nested `IDENTIFICATION DIVISION`, `PROGRAM-ID`, or `FUNCTION-ID`.
    #[must_use]
    pub(crate) fn starts_nested_program(&self) -> bool {
        self.at_word("PROGRAM-ID")
            || self.at_word("FUNCTION-ID")
            || ((self.at_word("IDENTIFICATION") || self.at_word("ID"))
                && self.peek_word_at(1, "DIVISION"))
    }

    /// Consumes `END <unit_kw> [name].`, validating matching unit identifier if both are present.
    ///
    /// # Arguments
    ///
    /// * `unit_kw` - Expected keyword (`"PROGRAM"`, `"FUNCTION"`, `"CLASS"`, `"INTERFACE"`, `"FACTORY"`, `"OBJECT"`, `"METHOD"`).
    /// * `expected_name` - Optional expected `SymbolId` declared in `<UNIT>-ID`.
    fn consume_end_unit_marker(
        &mut self,
        unit_kw: &str,
        expected_name: Option<SymbolId>,
    ) -> SourceSpan {
        self.advance();
        self.advance();
        let eaten = if unit_kw == "PROGRAM" {
            self.eat_program_id_or_end_sym()
        } else {
            self.eat_any_word_or_string_sym()
        };
        if let Some((end_sym, name_span)) = eaten {
            if let Some(exp) = expected_name
                && end_sym != exp
            {
                let end_str = self.interner.resolve_original(end_sym).unwrap_or("?");
                let exp_str = self.interner.resolve_original(exp).unwrap_or("?");
                self.emit_syntax_error(
                    name_span,
                    &format!(
                        "END {unit_kw} '{end_str}' is different from {unit_kw}-ID '{exp_str}'"
                    ),
                );
            }
        } else if matches!(unit_kw, "CLASS" | "INTERFACE") {
            let kind_lower = unit_kw.to_ascii_lowercase();
            self.emit_syntax_error(
                self.current_span(),
                &format!("syntax error, unexpected ., expecting {kind_lower}-name"),
            );
        }
        let end_span = self.current_span();
        let _ignored = self.consume_period();
        end_span
    }

    /// Returns a reference to the current [`Token`] (or synthesized EOF).
    #[must_use]
    pub(crate) fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&SENTINEL_EOF)
    }

    /// Returns a reference to the token at relative lookahead `offset`, if within bounds.
    ///
    /// # Arguments
    ///
    /// * `offset` - Non-negative token offset from `self.pos`.
    #[must_use]
    pub(crate) fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    /// Returns the [`SourceSpan`] at `self.pos`.
    #[must_use]
    pub(crate) fn current_span(&self) -> SourceSpan {
        self.tokens.get(self.pos).map_or(self.eof_span, |t| t.span)
    }

    /// Returns `true` when at `TokenKind::Eof` or past the end of `self.tokens`.
    #[must_use]
    pub(crate) fn at_eof(&self) -> bool {
        self.tokens
            .get(self.pos)
            .is_none_or(|t| t.kind == TokenKind::Eof)
    }

    /// Returns `true` when the next non-separator token is `TokenKind::Eof` (or slice end) or `TokenKind::Period`.
    #[must_use]
    pub(crate) fn at_end_or_period(&self) -> bool {
        matches!(
            self.peek_non_sep_at(0).unwrap_or(&SENTINEL_EOF).kind,
            TokenKind::Eof | TokenKind::Period
        )
    }

    /// Checks whether the next two non-separator tokens are words matching `(first, second)`.
    ///
    /// # Arguments
    ///
    /// * `first` - Expected first canonical uppercase keyword.
    /// * `second` - Expected second canonical uppercase keyword.
    #[must_use]
    pub(crate) fn at_word_pair(&self, first: &str, second: &str) -> bool {
        (self.peek_word_str_at(0), self.peek_word_str_at(1)) == (Some(first), Some(second))
    }

    /// Consumes two consecutive keywords `first` and `second` if both match, returning `true`.
    ///
    /// # Arguments
    ///
    /// * `first` - Expected first canonical uppercase keyword.
    /// * `second` - Expected second canonical uppercase keyword.
    pub(crate) fn consume_word_pair(&mut self, first: &str, second: &str) -> bool {
        self.skip_separators();
        if self.at_word_pair(first, second) {
            self.advance();
            self.advance();
            true
        } else {
            false
        }
    }

    /// Consumes the current token if it is a `Word` matching any entry in `words`.
    ///
    /// # Arguments
    ///
    /// * `words` - Slice of canonical uppercase keywords to match.
    pub(crate) fn consume_any_word(&mut self, words: &[&str]) -> bool {
        self.skip_separators();
        if self.current_word().is_some_and(|w| words.contains(&w)) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// Returns `true` when positioned at `END {PROGRAM | FUNCTION | CLASS | INTERFACE | FACTORY | OBJECT | METHOD}`.
    #[must_use]
    pub(crate) fn at_end_unit_header(&self) -> bool {
        matches!(
            (self.peek_word_str_at(0), self.peek_word_str_at(1)),
            (
                Some("END"),
                Some(
                    "PROGRAM"
                        | "FUNCTION"
                        | "CLASS"
                        | "INTERFACE"
                        | "FACTORY"
                        | "OBJECT"
                        | "METHOD"
                )
            )
        )
    }

    /// Advances past one token (if not at `Eof`) and skips separator commas/semicolons.
    pub(crate) fn advance(&mut self) {
        if !self.at_eof() {
            self.pos += 1;
        }
        self.skip_separators();
    }

    /// Skips optional COBOL noise separators (`,` and `;`).
    pub(crate) fn skip_separators(&mut self) {
        while let Some(tok) = self.tokens.get(self.pos) {
            if matches!(tok.kind, TokenKind::Comma | TokenKind::Semicolon) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Returns `true` when at least one `,` or `;` separator immediately preceded `tokens[self.pos]`.
    #[must_use]
    pub(crate) fn preceded_by_separator(&self) -> bool {
        self.pos
            .checked_sub(1)
            .and_then(|prev| self.tokens.get(prev))
            .is_some_and(|tok| matches!(tok.kind, TokenKind::Comma | TokenKind::Semicolon))
    }

    /// Skips separator commas, semicolons, stray empty periods, and listing control directives.
    pub(crate) fn skip_noise(&mut self) {
        while let Some(tok) = self.tokens.get(self.pos) {
            if matches!(
                tok.kind,
                TokenKind::Comma | TokenKind::Semicolon | TokenKind::Period
            ) {
                self.pos += 1;
            } else if !self.try_skip_listing_directive() {
                break;
            }
        }
    }

    /// Consumes a single `EJECT`, `SKIP1`, `SKIP2`, `SKIP3`, or `TITLE [<string>]` listing directive if not shadowed by a declared data item.
    pub(crate) fn try_skip_listing_directive(&mut self) -> bool {
        let TokenKind::Word { sym, .. } = self.peek().kind else {
            return false;
        };
        if self.declared_data_names.contains(&sym) {
            return false;
        }
        match self.sym_str(sym) {
            "EJECT" | "SKIP1" | "SKIP2" | "SKIP3" => {
                self.pos += 1;
                true
            }
            "TITLE" => {
                self.pos += 1;
                if self
                    .tokens
                    .get(self.pos)
                    .is_some_and(|t| matches!(t.kind, TokenKind::StringLit { .. }))
                {
                    self.pos += 1;
                }
                true
            }
            _ => false,
        }
    }

    /// Consumes leading `PROCESS`, `CBL`, and `@OPTIONS` compiler cards before `IDENTIFICATION DIVISION`.
    pub(crate) fn skip_top_level_directive_cards(&mut self) {
        while let TokenKind::Word { sym, .. } = self.peek().kind {
            let kw = self.kw_str(sym);
            if !matches!(kw, "PROCESS" | "CBL" | "@OPTIONS") {
                break;
            }
            let card_span = self.peek().span;
            let card_line = if self.root_line_map.is_empty() {
                None
            } else {
                Some(self.line_no_for_span(card_span))
            };
            let orig_kw = String::from(self.interner.resolve_original(sym).unwrap_or(kw));
            self.advance();
            let mut arg_count = 0_usize;
            while !self.at_eof() {
                let next_span = self.current_span();
                if let Some(ln) = card_line {
                    if self.line_no_for_span(next_span) != ln {
                        break;
                    }
                } else if matches!(
                    self.current_word(),
                    Some(
                        "IDENTIFICATION"
                            | "ID"
                            | "PROGRAM-ID"
                            | "FUNCTION-ID"
                            | "CLASS-ID"
                            | "INTERFACE-ID"
                            | "ENVIRONMENT"
                            | "DATA"
                            | "PROCEDURE"
                    )
                ) || self.peek().kind == TokenKind::Period
                {
                    let _ignored = self.consume_period();
                    break;
                }
                self.pos += 1;
                arg_count += 1;
            }
            if arg_count > 0 && self.dialect.base_dialect != Dialect::Ibm {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::IbmCdf,
                    Some(card_span),
                    format!("ignoring unknown directive: '{orig_kw}'"),
                ));
            }
            self.skip_noise();
        }
    }

    /// Resolves the canonical uppercase string of `sym` (`""` if unknown).
    ///
    /// # Arguments
    ///
    /// * `sym` - Interned symbol ID.
    #[must_use]
    pub(crate) fn sym_str(&self, sym: SymbolId) -> &str {
        self.interner.resolve_canonical(sym).unwrap_or("")
    }

    /// Resolves `sym` through active `>>COBOL-WORDS` / `$SET` / `-freserved=` aliases and `REMOVE` rules.
    ///
    /// # Arguments
    ///
    /// * `sym` - Interned symbol ID.
    #[must_use]
    pub(crate) fn kw_str(&self, sym: SymbolId) -> &str {
        if let Some(&target) = self.word_directives.word_aliases.get(&sym) {
            return self.sym_str(target);
        }
        if self.word_directives.unreserved_syms.contains(&sym) {
            return "";
        }
        self.sym_str(sym)
    }

    /// Returns `true` when `-frelax-syntax-checks` (or vendor-relaxed default) is active.
    #[must_use]
    pub(crate) const fn is_explicitly_relaxed(&self) -> bool {
        matches!(
            self.dialect.explicit_relax_syntax,
            ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        )
    }

    /// Emits `<header> header missing` (or `<header> header missing - assumed` under `-frelax-syntax-checks`).
    ///
    /// # Arguments
    ///
    /// * `span` - Source span where the omitted header was expected.
    /// * `header` - Canonical header name (e.g. `"PROGRAM-ID"`).
    pub(crate) fn emit_missing_header(&mut self, span: SourceSpan, header: &str) {
        if self.is_explicitly_relaxed() {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(span),
                format!("{header} header missing - assumed"),
            ));
        } else {
            self.emit_syntax_error(span, &format!("{header} header missing"));
        }
    }

    /// Emits `optional period used` according to `-fmissing-period` / [`WarningGroup::MissingPeriod`].
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of the token immediately following the omitted period.
    pub(crate) fn emit_optional_period_warning(&mut self, span: SourceSpan) {
        let default_disp =
            if self.dialect.base_dialect == Dialect::Cobol85 && !self.is_explicitly_relaxed() {
                coblang_diag::FeatureDisposition::Error
            } else {
                coblang_diag::FeatureDisposition::Warning
            };
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::MissingPeriod)
            .copied()
            .unwrap_or(default_disp);
        match disp {
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable
            | coblang_diag::FeatureDisposition::Archaic => {
                self.emit_syntax_error(span, "optional period used");
            }
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Obsolete => {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::MissingPeriod,
                    Some(span),
                    String::from("optional period used"),
                ));
            }
        }
    }

    /// Consumes `.` after a division header or emits [`Self::emit_optional_period_warning`] at the next token.
    pub(crate) fn consume_header_period(&mut self) {
        if !self.consume_period() {
            self.emit_optional_period_warning(self.current_span());
        }
    }

    /// Checks whether the current token is a `TokenKind::Word` matching `kw` (uppercase).
    ///
    /// # Arguments
    ///
    /// * `kw` - Canonical uppercase keyword to match.
    #[must_use]
    pub(crate) fn at_word(&self, kw: &str) -> bool {
        self.peek_word_at(0, kw)
    }

    /// Checks whether the token at `self.pos + offset` (ignoring `,`/`;` only at 0) matches `kw`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Token lookahead offset.
    /// * `kw` - Canonical uppercase keyword to match.
    #[must_use]
    pub(crate) fn peek_word_at(&self, offset: usize, kw: &str) -> bool {
        let Some(tok) = self.peek_non_sep_at(offset) else {
            return false;
        };
        match tok.kind {
            TokenKind::Word { sym, .. } => self.kw_str(sym) == kw,
            _ => false,
        }
    }

    /// Peeks the `offset`-th non-comma/semicolon token starting from `self.pos`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Logical non-separator token index.
    #[must_use]
    pub(crate) fn peek_non_sep_at(&self, offset: usize) -> Option<&Token> {
        let mut idx = self.pos;
        let mut remaining = offset;
        while let Some(tok) = self.tokens.get(idx) {
            if matches!(tok.kind, TokenKind::Comma | TokenKind::Semicolon) {
                idx += 1;
                continue;
            }
            if remaining == 0 {
                return Some(tok);
            }
            remaining -= 1;
            idx += 1;
        }
        None
    }

    /// Consumes the current token if it is `kw`, returning `true`.
    ///
    /// # Arguments
    ///
    /// * `kw` - Canonical uppercase keyword.
    pub(crate) fn consume_word(&mut self, kw: &str) -> bool {
        self.skip_separators();
        if self.at_word(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// Consumes a single `TokenKind::Period` if present (emitting `ignoring redundant .` on consecutive periods), returning `true`.
    pub(crate) fn consume_period(&mut self) -> bool {
        self.skip_separators();
        if let Some(first_span) = self
            .tokens
            .get(self.pos)
            .filter(|t| t.kind == TokenKind::Period)
            .map(|t| t.span)
        {
            self.pos += 1;
            let mut saw_redundant_dot = false;
            while let Some(t) = self.tokens.get(self.pos) {
                if t.kind == TokenKind::Period {
                    saw_redundant_dot = true;
                    self.pos += 1;
                } else if matches!(t.kind, TokenKind::Comma | TokenKind::Semicolon) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if saw_redundant_dot {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(first_span),
                    String::from("ignoring redundant ."),
                ));
            }
            true
        } else {
            false
        }
    }

    /// Synchronizes forward to and consumes the next `TokenKind::Period` (stopping before `EOF`).
    pub(crate) fn consume_to_period(&mut self) {
        while !self.at_eof() {
            if self.consume_period() {
                return;
            }
            self.pos += 1;
        }
    }

    /// Consumes any `Word` token and returns `(SymbolId, SourceSpan, MarginZone)`.
    #[must_use]
    pub(crate) fn eat_word(&mut self) -> Option<(SymbolId, SourceSpan, MarginZone)> {
        self.skip_separators();
        let tok = self.tokens.get(self.pos)?;
        if let TokenKind::Word { sym, area, .. } = tok.kind {
            let span = tok.span;
            self.advance();
            Some((sym, span, area))
        } else {
            None
        }
    }

    /// Consumes a `Word` or `StringLit` or `IntegerLit` as a `SymbolId` (used for program/entry names).
    pub(crate) fn eat_any_word_or_string_sym(&mut self) -> Option<(SymbolId, SourceSpan)> {
        self.skip_separators();
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Word { sym, .. } | TokenKind::IntegerLit(sym) => {
                self.advance();
                Some((sym, tok.span))
            }
            TokenKind::StringLit { bytes, .. } => {
                self.advance();
                let s = String::from_utf8_lossy(&bytes);
                let sym = self.interner.intern(s.trim_end_matches('\0')).ok()?;
                Some((sym, tok.span))
            }
            _ => None,
        }
    }

    /// Consumes a `PROGRAM-ID` or `END PROGRAM` identifier (`Word`, `IntegerLit`, or space-trimmed `StringLit`).
    pub(crate) fn eat_program_id_or_end_sym(&mut self) -> Option<(SymbolId, SourceSpan)> {
        self.skip_separators();
        let tok = self.tokens.get(self.pos)?.clone();
        match tok.kind {
            TokenKind::Word { sym, .. } | TokenKind::IntegerLit(sym) => {
                self.advance();
                Some((sym, tok.span))
            }
            TokenKind::StringLit { bytes, .. } => {
                self.advance();
                let raw_s = String::from_utf8_lossy(&bytes);
                let clean = raw_s.trim_end_matches('\0');
                let trimmed = clean.trim_matches(' ');
                let norm = if clean.is_empty() || trimmed.is_empty() {
                    if clean.is_empty() { " " } else { clean }
                } else {
                    if matches!(self.dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
                        if clean.starts_with(' ') {
                            self.sink.emit(Diagnostic::warning(
                                DiagnosticCode::W0006GeneralWarning,
                                WarningGroup::Others,
                                Some(tok.span),
                                format!(
                                    "'{clean}' literal includes leading spaces which are omitted"
                                ),
                            ));
                        }
                        if clean.ends_with(' ') {
                            self.sink.emit(Diagnostic::warning(
                                DiagnosticCode::W0006GeneralWarning,
                                WarningGroup::Others,
                                Some(tok.span),
                                format!(
                                    "'{clean}' literal includes trailing spaces which are omitted"
                                ),
                            ));
                        }
                    }
                    trimmed
                };
                let sym = self.interner.intern(norm).ok()?;
                Some((sym, tok.span))
            }
            _ => None,
        }
    }

    /// Consumes a `Word`, `IntegerLit`, or `StringLit` into a strongly-typed [`crate::ast::SpecialNamesAtom`].
    pub(crate) fn eat_special_names_atom(&mut self) -> Option<crate::ast::SpecialNamesAtom> {
        self.skip_separators();
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Word { sym, .. } => {
                self.advance();
                Some(crate::ast::SpecialNamesAtom::Word(sym))
            }
            TokenKind::IntegerLit(sym) => {
                self.advance();
                Some(crate::ast::SpecialNamesAtom::OrdinalOneBased(sym))
            }
            TokenKind::StringLit { bytes, prefix } => {
                self.advance();
                if prefix == crate::StringPrefix::HexX {
                    Some(crate::ast::SpecialNamesAtom::RawHexBytes(bytes))
                } else {
                    Some(crate::ast::SpecialNamesAtom::StringBytes(bytes))
                }
            }
            _ => None,
        }
    }

    /// Emits a syntax error [`Diagnostic`] into `self.sink`.
    ///
    /// # Arguments
    ///
    /// * `span` - Error location span.
    /// * `msg` - Diagnostic message.
    pub(crate) fn emit_syntax_error(&mut self, span: SourceSpan, msg: &str) {
        self.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(span),
            String::from(msg),
        ));
    }

    /// Returns `true` when enforcing strict standard COBOL prior to `COBOL-74` (`Cobol60`..=`Cobol68`).
    #[must_use]
    pub(crate) const fn is_pre_cobol74_strict(&self) -> bool {
        self.dialect.is_strict_standard_cobol()
            && matches!(
                self.dialect.base_dialect,
                Dialect::Cobol60
                    | Dialect::Cobol61
                    | Dialect::Cobol61Extended
                    | Dialect::Cobol65
                    | Dialect::Cobol68
            )
    }

    /// Emits `E0009DialectUnconformable` for `construct` when `self.is_pre_cobol74_strict()` holds.
    ///
    /// # Arguments
    ///
    /// * `construct` - Human-readable COBOL-74+ feature or verb name.
    /// * `span` - Offending token span.
    pub(crate) fn reject_in_pre_cobol74(&mut self, construct: &str, span: SourceSpan) {
        if self.is_pre_cobol74_strict() {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "{construct} does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
    }

    /// Returns `true` when enforcing strict standard COBOL prior to `COBOL-85` (`Cobol60`..=`Cobol74`).
    #[must_use]
    pub(crate) const fn is_pre_cobol85_strict(&self) -> bool {
        self.dialect.is_strict_standard_cobol()
            && !self.dialect.is_cobc_flavor()
            && self.dialect.base_dialect.is_pre_cobol85()
    }

    /// Emits `E0009DialectUnconformable` for `construct` when `self.is_pre_cobol85_strict()` holds.
    ///
    /// # Arguments
    ///
    /// * `construct` - Human-readable COBOL-85+ feature, clause, or verb name.
    /// * `span` - Offending token span.
    pub(crate) fn reject_in_pre_cobol85(&mut self, construct: &str, span: SourceSpan) {
        if self.is_pre_cobol85_strict() {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "{construct} does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
    }

    /// Returns `true` when enforcing strict standard COBOL prior to `COBOL-2002` (`Cobol60`..=`Cobol85`).
    #[must_use]
    pub(crate) const fn is_pre_cobol2002_strict(&self) -> bool {
        self.dialect.is_strict_standard_cobol()
            && !self.dialect.is_cobc_flavor()
            && self.dialect.base_dialect.is_cobol85_or_earlier()
    }

    /// Emits `E0009DialectUnconformable` for `construct` when `self.is_pre_cobol2002_strict()` holds.
    ///
    /// # Arguments
    ///
    /// * `construct` - Human-readable COBOL-2002+ feature, clause, or verb name.
    /// * `span` - Offending token span.
    pub(crate) fn reject_in_pre_cobol2002(&mut self, construct: &str, span: SourceSpan) {
        if self.is_pre_cobol2002_strict() {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "{construct} does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
    }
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

/// Extracts the [`SourceSpan`] of a [`CompilationUnit`].
///
/// # Arguments
///
/// * `unit` - Compilation unit reference.
#[must_use]
const fn unit_span(unit: &CompilationUnit) -> SourceSpan {
    match unit {
        CompilationUnit::Program(p) => p.span,
        CompilationUnit::Function(f) => f.span,
        CompilationUnit::Class(c) => c.span,
        CompilationUnit::Interface(i) => i.span,
    }
}
