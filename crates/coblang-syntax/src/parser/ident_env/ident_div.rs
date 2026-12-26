//! Cohesive `ident_div` submodule for `ident_env`.

use crate::ast::{
    ArithmeticMode, ClassIdClause, ClassModifierKind, CommonVisibility, ConfigurationSection,
    DebuggingMode, EntryConvention, EnvironmentDivision, FunctionIdClause, InitialState,
    InterfaceIdClause, MethodIdClause, MethodPropertyRole, OptionsParagraph, ProgramAttributes,
    ProgramIdClause, PrototypeKind, Recursivity,
};
use crate::parser::{IdentHeaderPresence, Parser};
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan, SymbolId};

impl Parser<'_> {
    /// Consumes `[IDENTIFICATION | ID] DIVISION.` if present and returns [`IdentHeaderPresence`].
    pub(crate) fn consume_ident_division_header(&mut self) -> IdentHeaderPresence {
        self.skip_noise();
        if self.consume_word_pair("IDENTIFICATION", "DIVISION")
            || self.consume_word_pair("ID", "DIVISION")
        {
            self.consume_header_period();
            self.skip_comment_paragraph_headers();
            IdentHeaderPresence::Present
        } else {
            IdentHeaderPresence::Absent
        }
    }

    /// Skips any residual `AUTHOR.`..`REMARKS.` paragraph header tokens inside `IDENTIFICATION DIVISION`.
    pub(crate) fn skip_comment_paragraph_headers(&mut self) {
        while matches!(
            self.current_word(),
            Some(
                "AUTHOR"
                    | "INSTALLATION"
                    | "DATE-WRITTEN"
                    | "DATE-COMPILED"
                    | "SECURITY"
                    | "REMARKS"
            )
        ) {
            self.advance();
            let _ignored = self.consume_period();
        }
    }

    /// Returns the canonical uppercase string of the current token if it is a `Word`.
    #[must_use]
    pub(crate) fn current_word(&self) -> Option<&str> {
        self.peek_word_str_at(0)
    }

    /// Returns `true` when ISO 2002/2014/2023 strict `PROGRAM-ID.` period diagnostics are active.
    #[must_use]
    pub(super) const fn is_strict_iso_program_id(&self) -> bool {
        !self.is_explicitly_relaxed()
            && !self.dialect.is_gcobol_flavor()
            && matches!(
                self.dialect.base_dialect,
                coblang_common::Dialect::Cobol2002
                    | coblang_common::Dialect::Cobol2014
                    | coblang_common::Dialect::Cobol2023
            )
    }

    /// Parses `PROGRAM-ID. name [AS alias] [IS COMMON | INITIAL | RECURSIVE | PROTOTYPE].`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when synthesizing fallback program names.
    pub(crate) fn parse_program_id_clause(&mut self) -> Result<ProgramIdClause> {
        let start = self.current_span();
        self.advance();
        let first_dot_span = self.current_span();
        let had_first_dot = self.consume_period();

        let mut had_name = false;
        if let TokenKind::Word { sym, .. } = self.peek().kind
            && self
                .interner
                .resolve_original(sym)
                .is_ok_and(|s| s.starts_with('_'))
        {
            let bad_sp = self.current_span();
            self.emit_syntax_error(bad_sp, "invalid symbol '_' - skipping word");
            self.advance();
            let _ignored = self.consume_period();
            if self.at_word("PROCEDURE") && self.peek_word_at(1, "DIVISION") {
                let div_sp = self
                    .tokens
                    .get(self.pos.saturating_add(1))
                    .map_or(start, |t| t.span);
                self.emit_syntax_error(div_sp, "syntax error, unexpected DIVISION");
                let synth = self.interner.intern("__INVALID_PROGRAM_ID")?;
                return Ok(ProgramIdClause {
                    name: synth,
                    raw_name: None,
                    external_alias: None,
                    attributes: ProgramAttributes::default(),
                    span: start.merge(bad_sp),
                });
            }
        }
        if had_first_dot && self.at_word("PROCEDURE") && self.peek_word_at(1, "DIVISION") {
            let div_sp = self
                .tokens
                .get(self.pos.saturating_add(1))
                .map_or(start, |t| t.span);
            self.emit_syntax_error(div_sp, "syntax error, unexpected DIVISION");
            let synth = self.interner.intern("__INVALID_PROGRAM_ID")?;
            return Ok(ProgramIdClause {
                name: synth,
                raw_name: None,
                external_alias: None,
                attributes: ProgramAttributes::default(),
                span: start,
            });
        }
        let (name, name_span) = if let Some(pair) = self.eat_program_id_or_end_sym() {
            had_name = true;
            pair
        } else {
            self.emit_missing_program_id_diag(start, first_dot_span, had_first_dot);
            (self.interner.intern("__MISSING_PROGRAM_ID")?, start)
        };

        let (external_alias, attributes) = self.parse_program_id_attributes();
        self.finish_program_id_trailing_period(start, had_name);
        self.skip_comment_paragraph_headers();

        Ok(ProgramIdClause {
            name,
            raw_name: None,
            external_alias,
            attributes,
            span: start.merge(name_span),
        })
    }

    /// Emits diagnostics when `PROGRAM-ID` lacks a valid program-name token.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening `PROGRAM-ID` span.
    /// * `first_dot_span` - Span of any period immediately following `PROGRAM-ID`.
    /// * `had_first_dot` - Whether a period immediately followed `PROGRAM-ID`.
    pub(super) fn emit_missing_program_id_diag(
        &mut self,
        start: SourceSpan,
        first_dot_span: SourceSpan,
        had_first_dot: bool,
    ) {
        if had_first_dot && self.at_eof() {
            self.emit_syntax_error(first_dot_span, "syntax error, unexpected .");
        } else if !had_first_dot && self.at_eof() {
            if self.is_strict_iso_program_id() {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected end of file, expecting .",
                );
            } else {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::MissingPeriod,
                    Some(start),
                    String::from("PROGRAM-ID. header missing - assumed"),
                ));
                self.emit_syntax_error(start, "PROGRAM-ID header missing");
            }
        } else {
            self.emit_syntax_error(start, "expected program name after `PROGRAM-ID`");
        }
    }

    /// Parses optional `[AS alias] [IS COMMON | INITIAL | RECURSIVE | PROTOTYPE]` attributes after a `PROGRAM-ID` name.
    pub(super) fn parse_program_id_attributes(&mut self) -> (Option<SymbolId>, ProgramAttributes) {
        let mut external_alias = None;
        let mut attributes = ProgramAttributes::default();
        let mut saw_lifetime = false;
        while !self.at_id_clause_end() {
            if self.consume_word("AS") {
                external_alias = self.eat_any_word_or_string_sym().map(|p| p.0);
            } else if self.consume_any_word(&["IS", "PROGRAM"]) {
                // Noise keyword inside attribute list.
            } else if self.at_word("COMMON") {
                let kw_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("COMMON program attribute", kw_sp);
                attributes.common = CommonVisibility::Common;
            } else if self.at_word("INITIAL") {
                let kw_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("INITIAL program attribute", kw_sp);
                if saw_lifetime {
                    self.emit_syntax_error(kw_sp, "syntax error, unexpected INITIAL, expecting .");
                }
                saw_lifetime = true;
                attributes.initial = InitialState::Initial;
            } else if self.at_word("RECURSIVE") {
                let kw_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("RECURSIVE program attribute", kw_sp);
                if saw_lifetime {
                    self.emit_syntax_error(
                        kw_sp,
                        "syntax error, unexpected RECURSIVE, expecting .",
                    );
                }
                saw_lifetime = true;
                attributes.recursive = Recursivity::Recursive;
            } else if self.at_word("PROTOTYPE") {
                let kw_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("PROTOTYPE program attribute", kw_sp);
                attributes.prototype = PrototypeKind::Prototype;
            } else {
                self.advance();
            }
        }
        (external_alias, attributes)
    }

    /// Consumes the trailing period of a `PROGRAM-ID` paragraph and diagnoses EOF missing-period conditions.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening `PROGRAM-ID` span.
    /// * `had_name` - Whether an explicit program name was consumed.
    pub(super) fn finish_program_id_trailing_period(&mut self, start: SourceSpan, had_name: bool) {
        let had_end_dot = self.consume_period();
        if had_name && !had_end_dot && self.at_eof() {
            if self.is_strict_iso_program_id() {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected end of file, expecting .",
                );
            } else if self.dialect.base_dialect == coblang_common::Dialect::Gnu
                || self.is_explicitly_relaxed()
            {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::MissingPeriod,
                    Some(start),
                    String::from("PROGRAM-ID. header missing - assumed"),
                ));
            }
        }
    }

    /// Parses `FUNCTION-ID. name [AS alias] [IS PROTOTYPE].`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when synthesizing fallback function names.
    pub(crate) fn parse_function_id_clause(&mut self) -> Result<FunctionIdClause> {
        let start = self.current_span();
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::FunctionId,
            "FUNCTION-ID",
            start,
        );
        self.advance();
        let _ignored = self.consume_period();
        let (name, name_span) = if let Some(pair) = self.eat_any_word_or_string_sym() {
            pair
        } else {
            self.emit_syntax_error(start, "expected function name after `FUNCTION-ID`");
            (self.interner.intern("__MISSING_FUNCTION_ID")?, start)
        };
        let mut external_alias = None;
        let mut prototype = PrototypeKind::Concrete;
        while !self.at_id_clause_end() {
            if self.consume_word("AS") {
                external_alias = self.eat_any_word_or_string_sym().map(|p| p.0);
            } else if self.consume_word("PROTOTYPE") {
                prototype = PrototypeKind::Prototype;
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_period();
        self.skip_comment_paragraph_headers();
        Ok(FunctionIdClause {
            name,
            external_alias,
            prototype,
            span: start.merge(name_span),
        })
    }

    /// Parses `CLASS-ID. name [AS alias] [INHERITS [FROM] base ...] [IS FINAL|ABSTRACT|PUBLIC|INTERNAL|PARTIAL] [USING param ...].`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when synthesizing fallback class names.
    pub(crate) fn parse_class_id_clause(&mut self) -> Result<ClassIdClause> {
        let start = self.current_span();
        self.advance();
        let _ignored = self.consume_period();
        let (name, name_span) = if let Some(pair) = self.eat_any_word_or_string_sym() {
            pair
        } else {
            self.emit_syntax_error(start, "expected class name after `CLASS-ID`");
            (self.interner.intern("__MISSING_CLASS_ID")?, start)
        };
        let mut external_alias = None;
        let mut inherits = Vec::new();
        let mut inherit_spans = Vec::new();
        let mut using_params = Vec::new();
        let mut modifiers = Vec::new();
        while !self.at_id_clause_end() {
            if self.consume_word("AS") {
                external_alias = self.eat_any_word_or_string_sym().map(|p| p.0);
            } else if self.consume_word("INHERITS") {
                let _ignored = self.consume_word("FROM");
                while !self.at_id_clause_end()
                    && !matches!(
                        self.current_word(),
                        Some(
                            "USING"
                                | "IS"
                                | "FINAL"
                                | "ABSTRACT"
                                | "PUBLIC"
                                | "INTERNAL"
                                | "PARTIAL"
                                | "AS"
                        )
                    )
                    && let Some((sym, sp, _)) = self.eat_word()
                {
                    inherits.push(sym);
                    inherit_spans.push(sp);
                }
            } else if self.consume_word("USING") {
                while !self.at_id_clause_end()
                    && !matches!(
                        self.current_word(),
                        Some(
                            "IS" | "FINAL"
                                | "ABSTRACT"
                                | "PUBLIC"
                                | "INTERNAL"
                                | "PARTIAL"
                                | "INHERITS"
                        )
                    )
                    && let Some((sym, _, _)) = self.eat_word()
                {
                    using_params.push(sym);
                }
            } else if self.consume_word("IS") {
                // Optional noise keyword preceding FINAL/ABSTRACT/PUBLIC/INTERNAL/PARTIAL.
            } else if let Some(mod_kind) = match self.current_word() {
                Some("FINAL") => Some(ClassModifierKind::Final),
                Some("ABSTRACT") => Some(ClassModifierKind::Abstract),
                Some("PUBLIC") => Some(ClassModifierKind::Public),
                Some("INTERNAL") => Some(ClassModifierKind::Internal),
                Some("PARTIAL") => Some(ClassModifierKind::Partial),
                _ => None,
            } {
                let sp = self.current_span();
                self.advance();
                modifiers.push((mod_kind, sp));
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_period();
        Ok(ClassIdClause {
            name,
            name_span,
            external_alias,
            inherits,
            inherit_spans,
            using_params,
            modifiers,
            span: start,
        })
    }

    /// Parses `INTERFACE-ID. name [AS alias] [INHERITS ...] [USING param ...].`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when synthesizing fallback interface names.
    pub(crate) fn parse_interface_id_clause(&mut self) -> Result<InterfaceIdClause> {
        let start = self.current_span();
        self.advance();
        let _ignored = self.consume_period();
        let (name, name_span) = if let Some(pair) = self.eat_any_word_or_string_sym() {
            pair
        } else {
            self.emit_syntax_error(start, "expected interface name after `INTERFACE-ID`");
            (self.interner.intern("__MISSING_INTERFACE_ID")?, start)
        };
        let mut external_alias = None;
        let mut inherits = Vec::new();
        let mut inherit_spans = Vec::new();
        let mut using_params = Vec::new();
        while !self.at_id_clause_end() {
            if self.consume_word("AS") {
                external_alias = self.eat_any_word_or_string_sym().map(|p| p.0);
            } else if self.consume_word("INHERITS") {
                let _ignored = self.consume_word("FROM");
                while !self.at_id_clause_end()
                    && !matches!(self.current_word(), Some("USING" | "AS"))
                    && let Some((sym, sp, _)) = self.eat_word()
                {
                    inherits.push(sym);
                    inherit_spans.push(sp);
                }
            } else if self.consume_word("USING") {
                while !self.at_id_clause_end()
                    && !matches!(self.current_word(), Some("INHERITS" | "AS"))
                    && let Some((sym, _, _)) = self.eat_word()
                {
                    using_params.push(sym);
                }
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_period();
        Ok(InterfaceIdClause {
            name,
            name_span,
            external_alias,
            inherits,
            inherit_spans,
            using_params,
            span: start,
        })
    }

    /// Parses `METHOD-ID. {name | GET PROPERTY prop | SET PROPERTY prop} [AS alias].`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when synthesizing fallback method names.
    pub(crate) fn parse_method_id_clause(&mut self) -> Result<MethodIdClause> {
        let start = self.current_span();
        self.advance();
        let _ignored = self.consume_period();
        let property_role = if self.consume_word("GET") {
            let _ignored = self.consume_word("PROPERTY");
            MethodPropertyRole::GetProperty
        } else if self.consume_word("SET") {
            let _ignored = self.consume_word("PROPERTY");
            MethodPropertyRole::SetProperty
        } else {
            MethodPropertyRole::StandardMethod
        };
        let (name, name_span) = if let Some(pair) = self.eat_any_word_or_string_sym() {
            pair
        } else {
            self.emit_syntax_error(start, "expected method name after `METHOD-ID`");
            (self.interner.intern("__MISSING_METHOD_ID")?, start)
        };
        let mut external_alias = None;
        while !self.at_end_or_period() {
            if self.consume_word("AS") {
                external_alias = self.eat_any_word_or_string_sym().map(|p| p.0);
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_period();
        Ok(MethodIdClause {
            name,
            external_alias,
            property_role,
            span: start.merge(name_span),
        })
    }

    /// Parses optional `OPTIONS.` paragraph in `IDENTIFICATION DIVISION`.
    pub(crate) fn parse_optional_options_paragraph(&mut self) -> OptionsParagraph {
        self.skip_comment_paragraph_headers();
        if !self.at_word("OPTIONS") {
            return OptionsParagraph::default();
        }
        let start = self.current_span();
        self.advance();
        let mut saw_period = self.consume_period();

        let mut opts = OptionsParagraph {
            span: Some(start),
            ..OptionsParagraph::default()
        };

        while !self.at_eof() && !self.starts_major_division() {
            if self.consume_period() {
                saw_period = true;
                continue;
            }
            saw_period = false;
            if self.consume_word("ARITHMETIC") {
                let _ignored = self.consume_word("IS");
                opts.arithmetic = if self.consume_word("STANDARD-BINARY") {
                    Some(ArithmeticMode::StandardBinary)
                } else if self.at_word("STANDARD-DECIMAL") {
                    let sd_sp = self.current_span();
                    self.advance();
                    self.check_era_feature(
                        coblang_diag::FeatureRuleKey::FloatDecimalUsage,
                        "ARITHMETIC IS STANDARD-DECIMAL",
                        sd_sp,
                    );
                    Some(ArithmeticMode::StandardDecimal)
                } else if self.consume_word("STANDARD") {
                    Some(ArithmeticMode::Standard)
                } else {
                    let _ignored = self.consume_word("NATIVE");
                    Some(ArithmeticMode::Native)
                };
            } else if self.consume_word("DEFAULT") {
                let _ignored = self.consume_word("ROUNDED");
                let _ignored = self.consume_word("MODE");
                let _ignored = self.consume_word("IS");
                opts.default_rounded = self.eat_word().map(|t| t.0);
            } else if self.consume_word("ENTRY-CONVENTION") {
                self.options_entry_conv = crate::parser::OptionsEntryConvState::Specified;
                let _ignored = self.consume_word("IS");
                opts.entry_convention = if self.consume_word("COBOL") {
                    Some(EntryConvention::Cobol)
                } else if self.consume_word("STDCALL") {
                    Some(EntryConvention::Stdcall)
                } else {
                    self.advance();
                    Some(EntryConvention::ExternC)
                };
            } else {
                self.advance();
            }
        }
        if !saw_period {
            self.emit_syntax_error(
                self.current_span(),
                "expected `.` at end of `OPTIONS` paragraph",
            );
        }
        self.skip_comment_paragraph_headers();
        opts
    }

    /// Parses optional `ENVIRONMENT DIVISION.` (`CONFIGURATION` and `INPUT-OUTPUT` sections).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_optional_environment_division(&mut self) -> Result<EnvironmentDivision> {
        self.skip_comment_paragraph_headers();
        let start = self.current_span();
        if self.consume_word_pair("ENVIRONMENT", "DIVISION") {
            self.consume_header_period();
        } else if self.starts_env_division_body_without_header() {
            self.emit_missing_header(start, "ENVIRONMENT DIVISION");
        } else {
            return Ok(EnvironmentDivision::default());
        }

        let mut env = EnvironmentDivision {
            span: Some(start),
            ..EnvironmentDivision::default()
        };

        while !self.at_eof() && !self.starts_after_env_division() {
            if self.consume_word_pair("CONFIGURATION", "SECTION") {
                self.consume_header_period();
                self.parse_configuration_section(&mut env.configuration);
            } else if self.at_input_output_section_start() || self.at_word("SELECT") {
                if self.consume_word_pair("INPUT-OUTPUT", "SECTION") {
                    self.consume_header_period();
                } else {
                    self.emit_missing_header(self.current_span(), "INPUT-OUTPUT SECTION");
                }
                self.parse_input_output_section(&mut env.input_output)?;
            } else if matches!(
                self.current_word(),
                Some("SOURCE-COMPUTER" | "OBJECT-COMPUTER" | "SPECIAL-NAMES" | "REPOSITORY")
            ) {
                self.emit_missing_header(self.current_span(), "CONFIGURATION SECTION");
                self.parse_configuration_section(&mut env.configuration);
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "unexpected token in ENVIRONMENT DIVISION",
                );
                self.consume_to_period();
            }
        }

        let end = self.current_span();
        env.span = Some(start.merge(end));
        Ok(env)
    }

    /// Returns `true` when positioned at an `ENVIRONMENT DIVISION` section or paragraph without its division header.
    #[must_use]
    pub(super) fn starts_env_division_body_without_header(&self) -> bool {
        (matches!(self.current_word(), Some("CONFIGURATION" | "INPUT-OUTPUT"))
            && self.peek_word_at(1, "SECTION"))
            || matches!(
                self.current_word(),
                Some(
                    "SOURCE-COMPUTER"
                        | "OBJECT-COMPUTER"
                        | "SPECIAL-NAMES"
                        | "REPOSITORY"
                        | "FILE-CONTROL"
                        | "I-O-CONTROL"
                )
            )
            || (self.at_word("SELECT")
                && (self.peek_word_at(2, "ASSIGN")
                    || (self.peek_word_at(1, "OPTIONAL") && self.peek_word_at(3, "ASSIGN"))))
    }

    /// Returns `true` when at `INPUT-OUTPUT SECTION`, `FILE-CONTROL`, or `I-O-CONTROL`.
    #[must_use]
    pub(super) fn at_input_output_section_start(&self) -> bool {
        self.at_word_pair("INPUT-OUTPUT", "SECTION")
            || matches!(self.current_word(), Some("FILE-CONTROL" | "I-O-CONTROL"))
    }

    /// Parses paragraphs inside `CONFIGURATION SECTION`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`ConfigurationSection`] AST node.
    pub(super) fn parse_configuration_section(&mut self, cfg: &mut ConfigurationSection) {
        let mut prev_para: Option<(u8, &'static str)> = None;
        let mut seen_paras: u8 = 0;
        while !self.at_eof()
            && !self.starts_after_env_division()
            && !self.at_input_output_section_start()
            && !self.at_word("SELECT")
        {
            let para_span = self.current_span();
            if self.consume_word("SOURCE-COMPUTER") {
                self.check_conf_section_order(
                    1,
                    "SOURCE-COMPUTER",
                    para_span,
                    &mut prev_para,
                    &mut seen_paras,
                );
                let _ignored = self.consume_period();
                self.parse_source_computer_body(cfg);
            } else if self.consume_word("OBJECT-COMPUTER") {
                self.check_conf_section_order(
                    2,
                    "OBJECT-COMPUTER",
                    para_span,
                    &mut prev_para,
                    &mut seen_paras,
                );
                let _ignored = self.consume_period();
                self.parse_object_computer_body(cfg);
            } else if self.consume_word("SPECIAL-NAMES") {
                self.check_conf_section_order(
                    3,
                    "SPECIAL-NAMES",
                    para_span,
                    &mut prev_para,
                    &mut seen_paras,
                );
                let _ignored = self.consume_period();
                self.parse_special_names(&mut cfg.special_names);
            } else if self.consume_word("REPOSITORY") {
                self.check_conf_section_order(
                    4,
                    "REPOSITORY",
                    para_span,
                    &mut prev_para,
                    &mut seen_paras,
                );
                let _ignored = self.consume_period();
                self.parse_repository(&mut cfg.repository);
            } else {
                break;
            }
        }
    }

    /// Parses the body of a `SOURCE-COMPUTER` paragraph into `cfg`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`ConfigurationSection`] AST node.
    pub(super) fn parse_source_computer_body(&mut self, cfg: &mut ConfigurationSection) {
        while !self.at_env_para_stop(&[
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "SPECIAL-NAMES",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "SELECT",
        ]) {
            if self.at_word("DEBUGGING") {
                let dbg_sp = self.current_span();
                self.advance();
                let _ignored = self.consume_word("MODE");
                if !self.dialect.is_cobc_flavor() {
                    self.check_era_feature(
                        coblang_diag::FeatureRuleKey::DebuggingMode,
                        "DEBUGGING MODE clause",
                        dbg_sp,
                    );
                }
                cfg.debugging_mode = DebuggingMode::Enabled;
            } else if self.consume_period() {
                if !matches!(self.current_word(), Some("WITH" | "DEBUGGING")) {
                    break;
                }
            } else if !self.consume_word("WITH") {
                if cfg.source_computer.is_none()
                    && let Some((sym, _, _)) = self.eat_word()
                {
                    cfg.source_computer = Some(sym);
                } else {
                    self.advance();
                }
            }
        }
    }

    /// Parses the body of an `OBJECT-COMPUTER` paragraph into `cfg`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`ConfigurationSection`] AST node.
    pub(super) fn parse_object_computer_body(&mut self, cfg: &mut ConfigurationSection) {
        while !self.at_env_para_stop(&[
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "SPECIAL-NAMES",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "SELECT",
        ]) {
            if self.consume_word_pair("PROGRAM", "COLLATING") || self.consume_word("COLLATING") {
                let _ignored = self.consume_word("SEQUENCE");
                self.parse_object_computer_collating(cfg);
            } else if self.consume_word_pair("PROGRAM", "SEQUENCE") || self.consume_word("SEQUENCE")
            {
                self.parse_object_computer_collating(cfg);
            } else if self.at_word("SEGMENT-LIMIT") {
                let seg_lim_sp = self.current_span();
                self.advance();
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::SectionSegments,
                    "SEGMENT-LIMIT clause",
                    seg_lim_sp,
                );
                let _ignored = self.consume_word("IS");
                cfg.segment_limit = self.eat_u32_lit().and_then(|v| u8::try_from(v).ok());
            } else if self.at_word("MEMORY") {
                let mem_sp = self.current_span();
                self.advance();
                let _ignored = self.consume_word("SIZE");
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::MemorySizeClause,
                    "MEMORY SIZE clause",
                    mem_sp,
                );
            } else if self.consume_period() {
                if !matches!(
                    self.current_word(),
                    Some("PROGRAM" | "COLLATING" | "SEQUENCE" | "MEMORY" | "SEGMENT-LIMIT")
                ) {
                    break;
                }
            } else if cfg.object_computer.is_none()
                && let Some((sym, _, _)) = self.eat_word()
            {
                cfg.object_computer = Some(sym);
            } else {
                self.advance();
            }
        }
    }

    /// Parses `[FOR] ALPHANUMERIC / NATIONAL` or positional `OBJECT-COMPUTER` collating sequence operands.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`ConfigurationSection`] AST node.
    pub(super) fn parse_object_computer_collating(&mut self, cfg: &mut ConfigurationSection) {
        if matches!(
            self.current_word(),
            Some("FOR" | "ALPHANUMERIC" | "NATIONAL")
        ) {
            while matches!(
                self.current_word(),
                Some("FOR" | "ALPHANUMERIC" | "NATIONAL")
            ) {
                let _ignored = self.consume_word("FOR");
                if self.consume_word("ALPHANUMERIC") {
                    let _ignored = self.consume_word("IS");
                    if let Some((sym, sp, _)) = self.eat_word() {
                        cfg.program_collating_sequence = Some(sym);
                        cfg.program_collating_span = Some(sp);
                    }
                } else if self.consume_word("NATIONAL") {
                    let _ignored = self.consume_word("IS");
                    if let Some((_, sp, _)) = self.eat_word() {
                        cfg.national_collating_spans.push(sp);
                    }
                } else {
                    break;
                }
            }
            return;
        }
        let _ignored = self.consume_word("IS");
        if let Some((sym1, sp1, _)) = self.eat_word() {
            cfg.program_collating_sequence = Some(sym1);
            cfg.program_collating_span = Some(sp1);
            self.skip_separators();
            if !self.at_end_or_period()
                && !matches!(
                    self.current_word(),
                    Some(
                        "SEGMENT-LIMIT"
                            | "MEMORY"
                            | "CHARACTER"
                            | "PROGRAM"
                            | "COLLATING"
                            | "SEQUENCE"
                            | "SOURCE-COMPUTER"
                            | "OBJECT-COMPUTER"
                            | "SPECIAL-NAMES"
                            | "REPOSITORY"
                            | "INPUT-OUTPUT"
                            | "FILE-CONTROL"
                            | "SELECT"
                    )
                )
                && let Some((_, sp2, _)) = self.eat_word()
            {
                cfg.national_collating_spans.push(sp2);
            }
        }
    }

    /// Validates canonical `CONFIGURATION SECTION` paragraph ordering and duplicates against `incorrect-conf-sec-order`.
    ///
    /// # Arguments
    ///
    /// * `rank` - Canonical 1-based paragraph order (`SOURCE-COMPUTER`..`REPOSITORY`).
    /// * `name` - Canonical paragraph header name.
    /// * `span` - Paragraph header source span.
    /// * `prev_para` - Mutable slot tracking the immediately preceding paragraph `(rank, name)`.
    /// * `seen_paras` - Bitmask of paragraph ranks already seen in the current `CONFIGURATION SECTION`.
    pub(super) fn check_conf_section_order(
        &mut self,
        rank: u8,
        name: &'static str,
        span: SourceSpan,
        prev_para: &mut Option<(u8, &'static str)>,
        seen_paras: &mut u8,
    ) {
        let bit = 1_u8 << rank;
        if (*seen_paras & bit) != 0 {
            self.emit_syntax_error(span, &format!("duplicate {name}"));
        }
        *seen_paras |= bit;
        if let Some((prev_rank, prev_name)) = *prev_para
            && rank < prev_rank
        {
            let default_disp = if self.dialect.is_gcobol_flavor() {
                coblang_diag::FeatureDisposition::Ok
            } else {
                match self.dialect.base_dialect {
                    coblang_common::Dialect::Gnu
                    | coblang_common::Dialect::Default
                    | coblang_common::Dialect::MicroFocus => coblang_diag::FeatureDisposition::Ok,
                    coblang_common::Dialect::Cobol85
                    | coblang_common::Dialect::Cobol2002
                    | coblang_common::Dialect::Cobol2014
                    | coblang_common::Dialect::Cobol2023 => {
                        coblang_diag::FeatureDisposition::Unconformable
                    }
                    _ => coblang_diag::FeatureDisposition::Warning,
                }
            };
            let disp = self
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::IncorrectConfSecOrder)
                .copied()
                .unwrap_or(default_disp);
            let msg = format!("{name} incorrectly after {prev_name} used");
            match disp {
                coblang_diag::FeatureDisposition::Warning
                | coblang_diag::FeatureDisposition::Archaic
                | coblang_diag::FeatureDisposition::Obsolete => {
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Others,
                        Some(span),
                        msg,
                    ));
                }
                coblang_diag::FeatureDisposition::Error
                | coblang_diag::FeatureDisposition::Unconformable => {
                    self.emit_syntax_error(span, &msg);
                }
                coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {
                }
            }
        }
        *prev_para = Some((rank, name));
    }
}
