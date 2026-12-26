//! Cohesive `cursor_core` submodule for `parser`.

use super::group_driver::unit_span;
use super::{
    BareAllIntrinsics, IdentHeaderPresence, OptionsEntryConvState, Parser, ParserLimits,
    parse_tokens_with_line_map,
};
use crate::ast::{
    ClassCompartment, ClassUnit, CompilationGroup, CompilationUnit, DataDivision,
    EnvironmentDivision, FunctionUnit, IdentificationDivision, OptionsParagraph, ProcedureDivision,
    ProgramAttributes, ProgramIdClause, ProgramUnit,
};
use crate::token::{Token, TokenKind};
use coblang_common::{CoblangError, Dialect, ResourceLimitKind, Result, SourceSpan, SymbolId};
use coblang_diag::{
    DiagnosticSink, DialectConfig, RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};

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
    pub(super) fn parse_single_top_unit(&mut self) -> Result<CompilationUnit> {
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
    pub(super) fn validate_ident_division_header(&mut self, ident_header: IdentHeaderPresence) {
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
    pub(super) fn maybe_consume_end_program_marker(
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
    pub(super) fn parse_nested_program_units(&mut self) -> Result<Vec<ProgramUnit>> {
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
    pub(super) fn recover_missing_program_id(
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
    pub(super) fn parse_function_unit(&mut self, start_span: SourceSpan) -> Result<FunctionUnit> {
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
    pub(super) fn parse_class_unit(&mut self, start_span: SourceSpan) -> Result<ClassUnit> {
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
    pub(super) fn parse_class_compartment(&mut self, kind_kw: &str) -> Result<ClassCompartment> {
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
    pub(super) fn collect_implements_targets(&mut self, out: &mut Vec<(SymbolId, SourceSpan)>) {
        while !self.at_end_or_period() && !self.starts_major_division() {
            if let Some((sym, sp, _)) = self.eat_word() {
                out.push((sym, sp));
            } else {
                break;
            }
        }
    }
}
