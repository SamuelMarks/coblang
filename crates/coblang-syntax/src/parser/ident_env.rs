//! `IDENTIFICATION DIVISION` and `ENVIRONMENT DIVISION` parser methods.

use coblang_common::{Result, SourceSpan, SymbolId};

use crate::ast::{
    AccessMode, AlphabetDecl, AlphabetKind, AltKeySuppression, AlternateKeySpec, ArithmeticMode,
    AssignClauseFlavor, AssignModifier, AssignTarget, AssignTargetMeta, ClassDecl, ClassIdClause,
    ClassModifierKind, ClassRange, CommonVisibility, ConfigurationSection, ConsoleMode,
    CurrencySignSpec, DebuggingMode, DecimalPointKind, DeviceMnemonicDecl, DuplicatePolicy,
    EntryConvention, EnvironmentDivision, FileControlEntry, FileOrganization, FunctionIdClause,
    InitialState, InputOutputSection, InterfaceIdClause, IntrinsicImportPolicy, IoControlParagraph,
    LocaleDecl, LockModeSpec, MethodIdClause, MethodPropertyRole, OptionsParagraph,
    ProgramAttributes, ProgramIdClause, PrototypeKind, RecordKeySpec, Recursivity,
    RepositoryParagraph, SameAreaClause, SameAreaKind, SelectOptionality, SelectSyntaxMeta,
    SharingModeSpec, SpecialNamesParagraph, SwitchDecl, SymbolicCharDecl, XmlSchemaDecl,
};
use crate::parser::{IdentHeaderPresence, Parser};
use crate::token::TokenKind;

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
    const fn is_strict_iso_program_id(&self) -> bool {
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
    fn emit_missing_program_id_diag(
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
    fn parse_program_id_attributes(&mut self) -> (Option<SymbolId>, ProgramAttributes) {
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
    fn finish_program_id_trailing_period(&mut self, start: SourceSpan, had_name: bool) {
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
    fn starts_env_division_body_without_header(&self) -> bool {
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
    fn at_input_output_section_start(&self) -> bool {
        self.at_word_pair("INPUT-OUTPUT", "SECTION")
            || matches!(self.current_word(), Some("FILE-CONTROL" | "I-O-CONTROL"))
    }

    /// Parses paragraphs inside `CONFIGURATION SECTION`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`ConfigurationSection`] AST node.
    fn parse_configuration_section(&mut self, cfg: &mut ConfigurationSection) {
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
    fn parse_source_computer_body(&mut self, cfg: &mut ConfigurationSection) {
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
    fn parse_object_computer_body(&mut self, cfg: &mut ConfigurationSection) {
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
    fn parse_object_computer_collating(&mut self, cfg: &mut ConfigurationSection) {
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
    fn check_conf_section_order(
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

    /// Parses clauses inside `SPECIAL-NAMES.`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`] AST node.
    fn parse_special_names(&mut self, sn: &mut SpecialNamesParagraph) {
        while !self.at_env_para_stop(&[
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "SPECIAL-NAMES",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ]) {
            if self.consume_period() {
                continue;
            }
            let clause_start = self.current_span();
            if self.consume_word("DECIMAL-POINT") {
                let _ignored = self.consume_word("IS");
                if self.consume_word("COMMA") {
                    sn.decimal_point = DecimalPointKind::Comma;
                }
            } else if self.consume_word("CURRENCY") {
                let _ignored = self.consume_word("SIGN");
                let _ignored = self.consume_word("IS");
                if let Some((sign_literal, _)) = self.eat_any_word_or_string_sym() {
                    let mut picture_symbol = None;
                    let mut picture_symbol_span = None;
                    let _ignored = self.consume_word("WITH");
                    if self.consume_word("PICTURE") {
                        let _ignored = self.consume_word("SYMBOL");
                        if let Some((ps, ps_sp)) = self.eat_any_word_or_string_sym() {
                            picture_symbol = Some(ps);
                            picture_symbol_span = Some(ps_sp);
                        }
                    }
                    sn.currency_signs.push(CurrencySignSpec {
                        sign_literal,
                        picture_symbol,
                        picture_symbol_span,
                        span: clause_start,
                    });
                }
            } else if self.consume_word("ALPHABET") {
                self.parse_alphabet_clause(sn, clause_start);
            } else if self.consume_word("SYMBOLIC") {
                self.parse_symbolic_chars_clause(sn, clause_start);
            } else if self.consume_word("CLASS") {
                self.parse_class_clause(sn, clause_start);
            } else if self.consume_word_pair("CRT", "STATUS") {
                let _ignored = self.consume_word("IS");
                if let Some((sym, sp, _)) = self.eat_word() {
                    sn.crt_status = Some(sym);
                    sn.crt_status_span = Some(sp);
                }
            } else if self.consume_word("CURSOR") {
                let _ignored = self.consume_word("IS");
                if let Some((sym, sp, _)) = self.eat_word() {
                    sn.cursor = Some(sym);
                    sn.cursor_span = Some(sp);
                }
            } else if self.consume_word("CONSOLE") {
                let _ignored = self.consume_word("IS");
                if self.consume_word("CRT") {
                    sn.console_mode = ConsoleMode::ConsoleIsCrt;
                }
            } else if self.consume_word("LOCALE") {
                if let Some((mnemonic, _, _)) = self.eat_word() {
                    let _ignored = self.consume_word("IS");
                    if let Some((locale_name, _)) = self.eat_any_word_or_string_sym() {
                        sn.locales.push(LocaleDecl {
                            mnemonic,
                            locale_name,
                            span: clause_start,
                        });
                    }
                }
            } else if self.consume_word("XML-SCHEMA") {
                if let Some((mnemonic, _, _)) = self.eat_word() {
                    let _ignored = self.consume_word("IS");
                    if let Some((target, _)) = self.eat_any_word_or_string_sym() {
                        sn.xml_schemas.push(XmlSchemaDecl {
                            mnemonic,
                            target,
                            span: clause_start,
                        });
                    }
                }
            } else if self.consume_word("CALL-CONVENTION") {
                let _ignored = self.eat_u32_lit();
                let _ignored = self.consume_word("IS");
                if let Some((mn, _, _)) = self.eat_word() {
                    self.call_conventions.insert(mn);
                }
            } else if let Some((sys_sym, _, _)) = self.eat_word() {
                self.parse_switch_or_device_clause(sn, sys_sym, clause_start);
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_period();
    }

    /// Parses `ALPHABET name IS {NATIVE | STANDARD-1 | STANDARD-2 | EBCDIC | custom...}`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    fn parse_alphabet_clause(&mut self, sn: &mut SpecialNamesParagraph, span: SourceSpan) {
        self.reject_in_pre_cobol85("ALPHABET keyword in SPECIAL-NAMES", span);
        let Some((name, _, _)) = self.eat_word() else {
            return;
        };
        self.parse_alphabet_clause_with_name(sn, name, span);
    }

    /// Parses `[FOR NATIONAL|ALPHANUMERIC] IS {NATIVE | STANDARD-1 | STANDARD-2 | EBCDIC | custom...}` for `name`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `name` - Alphabet identifier symbol.
    /// * `span` - Clause start span.
    fn parse_alphabet_clause_with_name(
        &mut self,
        sn: &mut SpecialNamesParagraph,
        name: SymbolId,
        span: SourceSpan,
    ) {
        let _ignored = self.consume_word("FOR");
        let domain = if self.consume_word("NATIONAL") {
            crate::ast::AlphabetDomain::National
        } else {
            let _ignored = self.consume_word("ALPHANUMERIC");
            crate::ast::AlphabetDomain::Alphanumeric
        };
        let _ignored = self.consume_word("IS");
        let mut mismatched_literal_span = None;
        let kind = if self.consume_word("NATIVE") {
            AlphabetKind::Native
        } else if self.consume_any_word(&["STANDARD-1", "ASCII"]) {
            AlphabetKind::Standard1
        } else if self.consume_word("STANDARD-2") {
            AlphabetKind::Standard2
        } else if self.consume_word("EBCDIC") {
            AlphabetKind::Ebcdic
        } else {
            let mut specs = Vec::new();
            while !self.at_env_clause_end(&[
                "ALPHABET",
                "SYMBOLIC",
                "CLASS",
                "CURRENCY",
                "DECIMAL-POINT",
                "CRT",
                "CURSOR",
                "CONSOLE",
                "SOURCE-COMPUTER",
                "OBJECT-COMPUTER",
                "SPECIAL-NAMES",
                "REPOSITORY",
                "INPUT-OUTPUT",
                "FILE-CONTROL",
                "I-O-CONTROL",
                "SELECT",
            ]) {
                if self.peek_word_str_at(1) == Some("IS") {
                    break;
                }
                self.skip_separators();
                let tok = self.peek();
                if let TokenKind::StringLit { prefix, .. } = tok.kind {
                    let is_nat_lit = matches!(
                        prefix,
                        crate::token::StringPrefix::NationalN
                            | crate::token::StringPrefix::NationalHexNX
                    );
                    let mismatch = match domain {
                        crate::ast::AlphabetDomain::Alphanumeric => is_nat_lit,
                        crate::ast::AlphabetDomain::National => !is_nat_lit,
                    };
                    if mismatch && mismatched_literal_span.is_none() {
                        mismatched_literal_span = Some(tok.span);
                    }
                }
                if let Some(atom) = self.eat_special_names_atom() {
                    specs.push(atom);
                } else {
                    self.advance();
                }
            }
            AlphabetKind::Custom(specs)
        };
        sn.alphabets.push(AlphabetDecl {
            name,
            domain,
            mismatched_literal_span,
            kind,
            span,
        });
    }

    /// Parses `SYMBOLIC [CHARACTERS | CONSTANT] ...`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    fn parse_symbolic_chars_clause(&mut self, sn: &mut SpecialNamesParagraph, span: SourceSpan) {
        /// Keywords terminating a `SYMBOLIC CHARACTERS` clause inside `SPECIAL-NAMES`.
        const STOP_WORDS: &[&str] = &[
            "CLASS",
            "ALPHABET",
            "SYMBOLIC",
            "CURRENCY",
            "DECIMAL-POINT",
            "CRT",
            "CURSOR",
            "CONSOLE",
            "LOCALE",
            "XML-SCHEMA",
            "CALL-CONVENTION",
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ];
        if self.consume_word("CONSTANT") {
            self.parse_symbolic_constant_clause(sn, span);
            return;
        }
        let _ignored = self.consume_any_word(&["CHARACTERS", "CHARACTER"]);
        let mut unsealed_start = sn.symbolic_chars.len();
        let mut pushed_any = false;
        while !self.at_end_or_period() && !self.at_env_clause_end(STOP_WORDS) {
            if let Some(w) = self.current_word()
                && (w.starts_with("SWITCH")
                    || w.starts_with("UPSI")
                    || (matches!(self.peek_word_str_at(1), Some("IS" | "ON" | "OFF"))
                        && !matches!(
                            self.peek_non_sep_at(2).map(|t| &t.kind),
                            Some(TokenKind::IntegerLit(_))
                        )))
            {
                break;
            }
            let mut names = Vec::new();
            while !self.at_end_or_period()
                && !self.at_env_clause_end(STOP_WORDS)
                && !matches!(self.current_word(), Some("IS" | "ARE" | "IN"))
                && let Some((nm, _, _)) = self.eat_word()
            {
                names.push(nm);
            }
            let _ignored = self.consume_any_word(&["IS", "ARE"]);
            let mut ordinals = Vec::new();
            while let TokenKind::IntegerLit(ord) = self.peek().kind {
                self.advance();
                ordinals.push(ord);
            }
            let has_in = self.consume_word("IN");
            let alphabet = if has_in {
                self.eat_word().map(|t| t.0)
            } else {
                None
            };
            if names.is_empty() && ordinals.is_empty() && !has_in {
                break;
            }
            sn.symbolic_chars.push(SymbolicCharDecl {
                names,
                ordinals,
                alphabet,
                span,
            });
            pushed_any = true;
            if has_in {
                for prev in sn.symbolic_chars.iter_mut().skip(unsealed_start) {
                    if prev.alphabet.is_none() {
                        prev.alphabet = alphabet;
                    }
                }
                unsealed_start = sn.symbolic_chars.len();
            }
        }
        if !pushed_any {
            sn.symbolic_chars.push(SymbolicCharDecl {
                names: Vec::new(),
                ordinals: Vec::new(),
                alphabet: None,
                span,
            });
        }
    }

    /// Parses `SYMBOLIC CONSTANT name [IS] literal ...` (`syn_misc/0102`).
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    fn parse_symbolic_constant_clause(&mut self, sn: &mut SpecialNamesParagraph, span: SourceSpan) {
        /// Keywords terminating a `SYMBOLIC CONSTANT` clause inside `SPECIAL-NAMES`.
        const STOP_WORDS: &[&str] = &[
            "CLASS",
            "ALPHABET",
            "SYMBOLIC",
            "CURRENCY",
            "DECIMAL-POINT",
            "CRT",
            "CURSOR",
            "CONSOLE",
            "LOCALE",
            "CALL-CONVENTION",
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ];
        let mf_strict = self.dialect.base_dialect == coblang_common::Dialect::MicroFocus
            && !self.is_explicitly_relaxed();
        let iso_unconformable = !self.is_explicitly_relaxed()
            && self.dialect.base_dialect.is_standard_cobol()
            && self
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::SymbolicConstant)
                != Some(&coblang_diag::FeatureDisposition::Ok);
        let mut last_sp = span.merge(self.current_span());
        let mut emitted_mf_err = false;
        while !self.at_end_or_period() && !self.at_env_clause_end(STOP_WORDS) {
            let name_sym = match self.peek().kind {
                TokenKind::Word { sym, .. } | TokenKind::IntegerLit(sym) => {
                    self.advance();
                    sym
                }
                _ => break,
            };
            let _ignored = self.consume_word("IS");
            let val_sp = self.current_span();
            last_sp = val_sp;
            let val_atom = match self.peek().kind.clone() {
                TokenKind::IntegerLit(sym) => {
                    self.advance();
                    crate::ast::data_div::ValueAtom::Integer(sym)
                }
                TokenKind::DecimalLit {
                    digits,
                    scale,
                    sign,
                } => {
                    self.advance();
                    crate::ast::data_div::ValueAtom::Decimal {
                        digits,
                        scale,
                        sign,
                    }
                }
                TokenKind::StringLit { bytes, prefix } => {
                    self.advance();
                    if mf_strict {
                        self.emit_mf_symbolic_string_diag(val_sp, &mut emitted_mf_err);
                    }
                    crate::ast::data_div::ValueAtom::String { bytes, prefix }
                }
                _ => break,
            };
            if !mf_strict {
                self.declared_data_names.insert(name_sym);
                sn.symbolic_constants
                    .push(crate::ast::SymbolicConstantDecl {
                        name: name_sym,
                        value: val_atom,
                        span: val_sp,
                    });
            }
        }
        if mf_strict && !emitted_mf_err {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0003Syntax,
                Some(last_sp),
                String::from("invalid SYMBOLIC clause"),
            ));
        } else if iso_unconformable {
            self.emit_iso_symbolic_constant_diag(last_sp);
        }
    }

    /// Emits Micro Focus diagnostics when a non-integer string literal appears in `SYMBOLIC CONSTANT`.
    ///
    /// # Arguments
    ///
    /// * `val_sp` - Span of the offending string literal.
    /// * `emitted_mf_err` - Tracks whether the leading `"invalid SYMBOLIC clause"` diagnostic was emitted.
    fn emit_mf_symbolic_string_diag(&mut self, val_sp: SourceSpan, emitted_mf_err: &mut bool) {
        if !*emitted_mf_err {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0003Syntax,
                Some(val_sp),
                String::from("invalid SYMBOLIC clause"),
            ));
            *emitted_mf_err = true;
        }
        self.sink.emit(coblang_diag::Diagnostic::error(
            coblang_diag::DiagnosticCode::E0003Syntax,
            Some(val_sp),
            String::from("integer value expected"),
        ));
    }

    /// Emits an ISO standard non-conformance error for `SYMBOLIC CONSTANT`.
    ///
    /// # Arguments
    ///
    /// * `last_sp` - Span of the `SYMBOLIC CONSTANT` clause.
    fn emit_iso_symbolic_constant_diag(&mut self, last_sp: SourceSpan) {
        let std_lbl = self.dialect.base_dialect.display_label();
        self.sink.emit(coblang_diag::Diagnostic::error(
            coblang_diag::DiagnosticCode::E0009DialectUnconformable,
            Some(last_sp),
            format!("SYMBOLIC CONSTANT does not conform to {std_lbl}"),
        ));
    }

    /// Parses `CLASS name IS low [THRU high] ... [IN alphabet]`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    fn parse_class_clause(&mut self, sn: &mut SpecialNamesParagraph, span: SourceSpan) {
        let Some((name, _, _)) = self.eat_word() else {
            return;
        };
        let _ignored = self.consume_word("IS");
        let mut ranges = Vec::new();
        let mut alphabet = None;
        while !self.at_env_clause_end(&[
            "CLASS",
            "ALPHABET",
            "SYMBOLIC",
            "CURRENCY",
            "DECIMAL-POINT",
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ]) {
            if self.consume_word("IN") {
                alphabet = self.eat_word().map(|t| t.0);
                break;
            }
            let Some(low) = self.eat_special_names_atom() else {
                break;
            };
            let high = if self.consume_any_word(&["THRU", "THROUGH"]) {
                self.eat_special_names_atom()
            } else {
                None
            };
            ranges.push(ClassRange { low, high });
        }
        self.declared_classes.insert(name);
        sn.classes.push(ClassDecl {
            name,
            ranges,
            alphabet,
            span,
        });
    }

    /// Parses a switch or device mnemonic clause starting with `sys_sym`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `sys_sym` - System switch or device symbol.
    /// * `span` - Clause start span.
    fn parse_switch_or_device_clause(
        &mut self,
        sn: &mut SpecialNamesParagraph,
        mut sys_sym: SymbolId,
        span: SourceSpan,
    ) {
        if self.at_word("IS") && self.is_keywordless_alphabet_rhs_at(1) {
            self.parse_alphabet_clause_with_name(sn, sys_sym, span);
            return;
        }
        if self.sym_str(sys_sym) == "SWITCH"
            && !matches!(self.current_word(), Some("IS" | "ON" | "OFF"))
            && let Some(tok) = self.tokens.get(self.pos).cloned()
        {
            let suffix_opt = match tok.kind {
                TokenKind::IntegerLit(next_sym) => Some(self.sym_str(next_sym).to_owned()),
                TokenKind::Word { sym: next_sym, .. } => {
                    let s = self.sym_str(next_sym);
                    let cand = format!("SWITCH {s}");
                    if s.len() == 1
                        || self.dialect.explicit_reserved_words.contains(&cand)
                        || self.dialect.base_dialect == coblang_common::Dialect::Acu
                    {
                        Some(s.to_owned())
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(suf) = suffix_opt {
                let combined = format!("SWITCH {suf}");
                self.advance();
                if let Ok(interned) = self.interner.intern(&combined) {
                    sys_sym = interned;
                }
            }
        }
        let _ignored = self.consume_word("IS");
        let mnemonic = if matches!(self.current_word(), Some("ON" | "OFF")) {
            None
        } else {
            self.eat_word().map(|t| t.0)
        };
        let mut on_condition = None;
        let mut off_condition = None;
        let mut status_clauses = Vec::new();
        while matches!(self.current_word(), Some("ON" | "OFF")) {
            let cl_sp = self.current_span();
            let is_on = self.consume_word("ON");
            if !is_on {
                let _ignored = self.consume_word("OFF");
            }
            let _ignored = self.consume_word("STATUS");
            let _ignored = self.consume_word("IS");
            let cond = self.eat_word().map(|t| t.0);
            if is_on {
                status_clauses.push((crate::ast::env_div::SwitchClauseKind::On, cl_sp));
                if let Some(c) = cond {
                    self.condition_names.insert(c);
                }
                on_condition = cond;
            } else {
                status_clauses.push((crate::ast::env_div::SwitchClauseKind::Off, cl_sp));
                if let Some(c) = cond {
                    self.condition_names.insert(c);
                }
                off_condition = cond;
            }
        }
        let sys_name = self.sym_str(sys_sym).to_owned();
        let is_switch = !status_clauses.is_empty()
            || sys_name.starts_with("SWITCH")
            || sys_name.starts_with("UPSI");
        if is_switch {
            sn.switches.push(SwitchDecl {
                system_name: sys_sym,
                mnemonic,
                on_condition,
                off_condition,
                status_clauses,
                span,
            });
        } else if let Some(mn) = mnemonic {
            sn.devices.push(DeviceMnemonicDecl {
                system_device: sys_sym,
                mnemonic: mn,
                span,
            });
        }
    }

    /// Returns `true` when token offset `offset` starts a COBOL-74 keyword-less `SPECIAL-NAMES` alphabet definition.
    ///
    /// # Arguments
    ///
    /// * `offset` - Non-separator lookahead offset (immediately following `IS`).
    #[must_use]
    fn is_keywordless_alphabet_rhs_at(&self, offset: usize) -> bool {
        match self.peek_non_sep_at(offset).map(|t| &t.kind) {
            Some(TokenKind::StringLit { .. } | TokenKind::IntegerLit(_)) => true,
            Some(TokenKind::Word { sym, .. }) => matches!(
                self.sym_str(*sym),
                "NATIVE" | "STANDARD-1" | "STANDARD-2" | "ASCII" | "EBCDIC"
            ),
            _ => false,
        }
    }

    /// Parses `REPOSITORY.` entries (`FUNCTION ALL INTRINSIC`, `FUNCTION name`, `PROGRAM name`, `CLASS name`, `INTERFACE name`).
    ///
    /// # Arguments
    ///
    /// * `repo` - Mutable [`RepositoryParagraph`].
    fn parse_repository(&mut self, repo: &mut RepositoryParagraph) {
        while !self.at_env_clause_end(&[
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "SPECIAL-NAMES",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ]) {
            if self.consume_word("FUNCTION") {
                if self.consume_word("ALL") {
                    let _ignored = self.consume_word("INTRINSIC");
                    repo.intrinsics = IntrinsicImportPolicy::AllIntrinsic;
                    self.bare_all_intrinsics = crate::parser::BareAllIntrinsics::Enabled;
                } else {
                    let mut names = Vec::new();
                    while !self.at_env_clause_end(&[
                        "FUNCTION",
                        "PROGRAM",
                        "CLASS",
                        "INTERFACE",
                        "INTRINSIC",
                    ]) {
                        let Some((nm, sp)) = self.eat_any_word_or_string_sym() else {
                            break;
                        };
                        let alias = if self.consume_word("AS") {
                            self.eat_any_word_or_string_sym().map(|p| p.0)
                        } else {
                            None
                        };
                        names.push((nm, alias, sp));
                    }
                    if self.consume_word("INTRINSIC") {
                        if repo.intrinsics == IntrinsicImportPolicy::ExplicitOnly {
                            repo.intrinsics = IntrinsicImportPolicy::SpecificIntrinsics(Vec::new());
                        }
                        for (nm, _, sp) in names {
                            let _ignored = self.bare_functions.insert(nm);
                            repo.intrinsic_spans.push((nm, sp));
                            if let IntrinsicImportPolicy::SpecificIntrinsics(v) =
                                &mut repo.intrinsics
                            {
                                v.push(nm);
                            }
                        }
                    } else {
                        for (nm, alias, sp) in names {
                            let _ignored = self.bare_functions.insert(nm);
                            let _ignored = self.repo_user_functions.insert(nm);
                            repo.functions.push((nm, alias));
                            repo.function_spans.push(sp);
                        }
                    }
                }
            } else if self.consume_word("PROGRAM") {
                if let Some((nm, sp)) = self.eat_any_word_or_string_sym() {
                    let alias = if self.consume_word("AS") {
                        self.eat_any_word_or_string_sym().map(|p| p.0)
                    } else {
                        None
                    };
                    repo.programs.push((nm, alias, sp));
                }
            } else if self.consume_word("CLASS") {
                if let Some((nm, sp)) = self.eat_any_word_or_string_sym() {
                    let alias = if self.consume_word("AS") {
                        self.eat_any_word_or_string_sym().map(|p| p.0)
                    } else {
                        None
                    };
                    let exp = self.parse_repository_expands_clause();
                    repo.classes.push((nm, alias));
                    repo.class_spans.push(sp);
                    repo.class_expands.push(exp);
                }
            } else if self.consume_word("INTERFACE") {
                if let Some((nm, sp)) = self.eat_any_word_or_string_sym() {
                    let alias = if self.consume_word("AS") {
                        self.eat_any_word_or_string_sym().map(|p| p.0)
                    } else {
                        None
                    };
                    let exp = self.parse_repository_expands_clause();
                    repo.interfaces.push((nm, alias));
                    repo.interface_spans.push(sp);
                    repo.interface_expands.push(exp);
                }
            } else {
                self.advance();
            }
        }
        repo.terminator_span = Some(self.current_span());
        let _ignored = self.consume_period();
    }

    /// Parses optional `EXPANDS base [USING param ...]` in a `REPOSITORY` `CLASS` / `INTERFACE` entry.
    fn parse_repository_expands_clause(&mut self) -> Option<crate::ast::RepositoryExpandsSpec> {
        let start = self.current_span();
        if !self.consume_word("EXPANDS") {
            return None;
        }
        let (template_name, mut end_sp) = self.eat_any_word_or_string_sym()?;
        let mut using_args = Vec::new();
        if self.consume_word("USING") {
            while !self.at_env_clause_end(&["FUNCTION", "PROGRAM", "CLASS", "INTERFACE"]) {
                let Some((arg_sym, arg_sp)) = self.eat_any_word_or_string_sym() else {
                    break;
                };
                using_args.push(arg_sym);
                end_sp = arg_sp;
            }
        }
        Some(crate::ast::RepositoryExpandsSpec {
            template_name,
            using_args,
            span: start.merge(end_sp),
        })
    }

    /// Parses `INPUT-OUTPUT SECTION.` (`FILE-CONTROL.` and `I-O-CONTROL.`).
    ///
    /// # Arguments
    ///
    /// * `io` - Mutable [`InputOutputSection`] AST node.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_input_output_section(&mut self, io: &mut InputOutputSection) -> Result<()> {
        while !self.at_eof() && !self.starts_after_env_division() {
            if self.consume_word("FILE-CONTROL") {
                let _ignored = self.consume_period();
                while self.at_word("SELECT") {
                    let entry = self.parse_select_entry()?;
                    io.file_control.push(entry);
                }
            } else if self.at_word("SELECT") {
                self.emit_missing_header(self.current_span(), "FILE-CONTROL");
                while self.at_word("SELECT") {
                    let entry = self.parse_select_entry()?;
                    io.file_control.push(entry);
                }
            } else if self.consume_word("I-O-CONTROL") {
                let _ignored = self.consume_period();
                self.parse_io_control(&mut io.io_control);
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Parses a single `SELECT [OPTIONAL] file-name ASSIGN TO ... .` entry.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_select_entry(&mut self) -> Result<FileControlEntry> {
        let start = self.current_span();
        self.advance();
        let optionality = if self.consume_word("OPTIONAL") {
            SelectOptionality::Optional
        } else {
            let _ignored = self.consume_word_pair("NOT", "OPTIONAL");
            SelectOptionality::Required
        };
        let file_name = if let Some(cur_w) = self.current_word()
            && (is_select_clause_keyword(Some(cur_w))
                || matches!(cur_w, "INPUT" | "OUTPUT" | "I-O" | "EXTEND"))
        {
            let is_mode_kw = matches!(cur_w, "INPUT" | "OUTPUT" | "I-O" | "EXTEND");
            self.emit_syntax_error(
                self.current_span(),
                &format!("syntax error, unexpected {cur_w}, expecting Identifier"),
            );
            self.advance();
            if !is_mode_kw && matches!(self.peek().kind, TokenKind::StringLit { .. }) {
                self.emit_syntax_error(self.current_span(), "syntax error, unexpected Literal");
                self.advance();
            }
            if is_mode_kw {
                self.interner.intern("__MISSING_FILE")?
            } else {
                self.interner.lookup("SELECT").unwrap_or(SymbolId::new(0))
            }
        } else if let Some((sym, _, _)) = self.eat_word() {
            sym
        } else {
            self.emit_syntax_error(start, "expected file-name after `SELECT`");
            self.interner.intern("__MISSING_FILE")?
        };

        let mut entry = FileControlEntry {
            file_name,
            optionality,
            assign_targets: Vec::new(),
            organization: FileOrganization::Sequential,
            access_mode: AccessMode::Sequential,
            record_key: None,
            alternate_keys: Vec::new(),
            relative_key: None,
            file_status: None,
            secondary_status: None,
            lock_mode: None,
            lock_batch_hint: coblang_common::FileLockBatchHint::None,
            sharing_mode: None,
            padding_char: None,
            collating_sequence: None,
            organization_clause_count: 0,
            syntax_meta: SelectSyntaxMeta::default(),
            span: start,
        };

        while !self.at_env_clause_end(&[]) {
            self.parse_select_clause(&mut entry);
        }
        let end = self.current_span();
        let _ignored = self.consume_period();
        entry.span = start.merge(end);
        Ok(entry)
    }

    /// Parses one sub-clause inside a `SELECT` file-control entry.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`FileControlEntry`].
    fn parse_select_clause(&mut self, entry: &mut FileControlEntry) {
        let file_name = entry.file_name;
        let cl_sp = self.current_span();
        if self.consume_word("ASSIGN") {
            let _ignored = self.consume_word("TO");
            let lead_using = self.consume_any_word(&["USING", "VARYING"]);
            if self.parse_assign_targets(
                file_name,
                lead_using,
                &mut entry.assign_targets,
                &mut entry.syntax_meta.assign_meta,
            ) && entry.organization_clause_count == 0
            {
                entry.organization = FileOrganization::LineSequential;
            }
        } else if self.consume_word("ORGANIZATION") {
            let _ignored = self.consume_word("IS");
            let org_sp = self.current_span();
            entry.syntax_meta.organization_span = Some(org_sp);
            entry.organization = self.parse_file_organization();
            if matches!(
                entry.organization,
                FileOrganization::Indexed | FileOrganization::Relative
            ) {
                self.reject_in_pre_cobol74("ORGANIZATION IS INDEXED/RELATIVE", org_sp);
            }
            entry.organization_clause_count = entry.organization_clause_count.saturating_add(1);
        } else if self.consume_word_pair("RELATIVE", "KEY")
            || (self.at_word("RELATIVE")
                && matches!(self.peek_word_str_at(1), Some(w) if w == "IS" || !is_select_clause_keyword(Some(w))))
        {
            self.reject_in_pre_cobol74("RELATIVE KEY clause", cl_sp);
            let _ignored = self.consume_word("RELATIVE");
            let _ignored = self.consume_word("KEY");
            let _ignored = self.consume_word("IS");
            entry.relative_key = Some(self.parse_simple_qualified_syms());
        } else if self.consume_word_pair("RECORD", "SEQUENTIAL") {
            entry.syntax_meta.organization_span = Some(cl_sp);
            entry.organization = FileOrganization::Sequential;
            entry.organization_clause_count = entry.organization_clause_count.saturating_add(1);
        } else if matches!(
            self.current_word(),
            Some("SEQUENTIAL" | "LINE" | "RELATIVE" | "INDEXED")
        ) {
            entry.syntax_meta.organization_span = Some(cl_sp);
            entry.organization = self.parse_file_organization();
            if matches!(
                entry.organization,
                FileOrganization::Indexed | FileOrganization::Relative
            ) {
                self.reject_in_pre_cobol74("ORGANIZATION IS INDEXED/RELATIVE", cl_sp);
            }
            entry.organization_clause_count = entry.organization_clause_count.saturating_add(1);
        } else if self.consume_word("ACCESS") {
            let _ignored = self.consume_word("MODE");
            let _ignored = self.consume_word("IS");
            let mode_sp = self.current_span();
            entry.access_mode = if self.consume_word("RANDOM") {
                AccessMode::Random
            } else if self.consume_word("DYNAMIC") {
                self.reject_in_pre_cobol74("ACCESS MODE IS DYNAMIC", mode_sp);
                AccessMode::Dynamic
            } else if self.consume_word("SEQUENTIAL") {
                AccessMode::Sequential
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected Identifier, expecting DYNAMIC or RANDOM or SEQUENTIAL",
                );
                if !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                    self.advance();
                }
                AccessMode::Sequential
            };
        } else if !self.try_parse_select_key_or_status_clause(cl_sp, entry) {
            self.parse_select_tail_or_obsolete_clause(cl_sp, entry);
        }
    }

    /// Parses `RECORD`, `ALTERNATE`, `FILE STATUS`, `LOCK`, or `SHARING` `SELECT` sub-clauses, returning `true` if matched.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Opening span of the candidate sub-clause.
    /// * `entry` - Mutable [`FileControlEntry`].
    fn try_parse_select_key_or_status_clause(
        &mut self,
        cl_sp: SourceSpan,
        entry: &mut FileControlEntry,
    ) -> bool {
        if self.consume_word("RECORD") {
            if self.consume_word("DELIMITER") {
                let _ignored = self.consume_word("IS");
                if let Some((rd_sym, rd_sp)) = self.eat_any_word_or_string_sym() {
                    let preceded_org = entry.organization_clause_count == 0;
                    entry
                        .syntax_meta
                        .record_delimiters
                        .push((rd_sym, rd_sp, preceded_org));
                }
            } else {
                let rk_span = self.current_span();
                let _ignored = self.consume_word("KEY");
                let _ignored = self.consume_word("IS");
                let (split_name, segments, seg_spans) = self.parse_key_segments_with_spans();
                self.consume_record_key_trailers(entry);
                entry.syntax_meta.record_key_seg_spans = seg_spans;
                entry.record_key = Some(RecordKeySpec {
                    split_name,
                    segments,
                    span: rk_span,
                });
            }
        } else if self.consume_word("ALTERNATE") {
            let (ak, seg_spans) = self.parse_alternate_key_clause_with_spans(entry);
            entry.syntax_meta.alt_key_seg_spans.push(seg_spans);
            entry.alternate_keys.push(ak);
        } else if self.consume_word_pair("FILE", "STATUS") || self.consume_word("STATUS") {
            if self.dialect.is_strict_standard_cobol()
                && matches!(
                    self.dialect.base_dialect,
                    coblang_common::Dialect::Cobol60
                        | coblang_common::Dialect::Cobol61
                        | coblang_common::Dialect::Cobol61Extended
                        | coblang_common::Dialect::Cobol65
                        | coblang_common::Dialect::Cobol68
                )
            {
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                    Some(cl_sp),
                    format!(
                        "FILE STATUS clause does not conform to {}",
                        self.dialect.base_dialect.display_label()
                    ),
                ));
            }
            entry.syntax_meta.file_status_span = Some(cl_sp);
            let _ignored = self.consume_word("IS");
            entry.file_status = Some(self.parse_simple_qualified_syms());
            if !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                let second = self.parse_simple_qualified_syms();
                if !second.is_empty() {
                    self.skip_separators();
                    entry.syntax_meta.secondary_status_span = Some(self.current_span());
                    entry.secondary_status = Some(second);
                }
            }
        } else if self.consume_word("LOCK") {
            let (l_mode, l_hint) = self.parse_lock_mode_clause(&mut entry.syntax_meta);
            entry.lock_mode = Some(l_mode);
            if l_hint != coblang_common::FileLockBatchHint::None {
                entry.lock_batch_hint = l_hint;
            }
        } else if self.consume_word("SHARING") {
            self.reject_in_pre_cobol2002("SHARING clause", cl_sp);
            let _ignored = self.consume_word("WITH");
            entry.sharing_mode = if self.consume_word("NO") {
                let _ignored = self.consume_word("OTHER");
                Some(SharingModeSpec::NoOther)
            } else if self.consume_word("READ") {
                let _ignored = self.consume_word("ONLY");
                Some(SharingModeSpec::ReadOnly)
            } else {
                let _ignored = self.consume_word("ALL");
                let _ignored = self.consume_word("OTHER");
                Some(SharingModeSpec::AllOther)
            };
        } else {
            return false;
        }
        true
    }

    /// Parses `PADDING`, `COLLATING`, `PASSWORD`, and obsolete (`FILE-LIMIT`, `TRACK-*`, `ACTUAL`) `SELECT` sub-clauses.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Opening span of the candidate sub-clause.
    /// * `entry` - Mutable [`FileControlEntry`].
    fn parse_select_tail_or_obsolete_clause(
        &mut self,
        cl_sp: SourceSpan,
        entry: &mut FileControlEntry,
    ) {
        if self.consume_word("PADDING") {
            let _ignored = self.consume_word("CHARACTER");
            let _ignored = self.consume_word("IS");
            entry.padding_char = self.eat_any_word_or_string_sym().map(|p| p.0);
        } else if self.at_word("COLLATING") {
            self.parse_collating_select_clause(entry);
        } else if self.consume_word("PASSWORD") {
            let _ignored = self.consume_word("IS");
            if let Some((pw_sym, _)) = self.eat_any_word_or_string_sym() {
                entry.syntax_meta.password_clauses.push((pw_sym, cl_sp));
            }
        } else if self.consume_any_word(&["FILE-LIMIT", "FILE-LIMITS"]) {
            let _ignored = self.consume_any_word(&["IS", "ARE"]);
            while !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                self.advance();
            }
            self.skip_separators();
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("FILE-LIMIT", self.current_span()));
        } else if self.consume_word("TRACK-AREA") {
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("TRACK-AREA", cl_sp));
            let _ignored = self.consume_word("IS");
            while !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                self.advance();
            }
        } else if self.consume_word("TRACK-LIMIT") {
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("TRACK-LIMIT", cl_sp));
            let _ignored = self.consume_word("IS");
            while !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                self.advance();
            }
        } else if self.consume_word("ACTUAL") {
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("ACTUAL KEY", cl_sp));
            let _ignored = self.consume_word("KEY");
            let _ignored = self.consume_word("IS");
            let ak_path = self.parse_simple_qualified_syms();
            if !ak_path.is_empty() {
                entry.syntax_meta.actual_key = Some((ak_path, cl_sp));
            }
        } else {
            self.advance();
        }
    }

    /// Consumes optional `[WITH NO DUPLICATES]` / `[PASSWORD IS sym]` trailers on a primary `RECORD KEY`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`FileControlEntry`] receiving password metadata.
    fn consume_record_key_trailers(&mut self, entry: &mut FileControlEntry) {
        loop {
            let sp = self.current_span();
            if self.consume_word("WITH") {
                let _ignored = self.consume_word("NO");
                let _ignored = self.consume_word("DUPLICATES");
            } else if self.consume_word_pair("NO", "DUPLICATES") || self.consume_word("DUPLICATES")
            {
                // Allowed noise on primary RECORD KEY.
            } else if self.consume_word("PASSWORD") {
                let _ignored = self.consume_word("IS");
                if let Some((pw_sym, _)) = self.eat_any_word_or_string_sym() {
                    entry.syntax_meta.password_clauses.push((pw_sym, sp));
                }
            } else {
                break;
            }
        }
    }

    /// Parses `COLLATING [SEQUENCE] [OF|FOR] [ALPHANUMERIC|NATIONAL|<key>] [IS] <alphabet>` inside `SELECT`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`FileControlEntry`].
    fn parse_collating_select_clause(&mut self, entry: &mut FileControlEntry) {
        let col_sp = self.current_span();
        self.advance();
        let _ignored = self.consume_word("SEQUENCE");
        let had_of_for = self.consume_any_word(&["OF", "FOR"]);
        if self.consume_word("NATIONAL") {
            let _ignored = self.consume_word("IS");
            let _ignored = self.eat_word();
            entry.syntax_meta.national_collating_spans.push(col_sp);
        } else if self.consume_word("ALPHANUMERIC") || !had_of_for {
            let _ignored = self.consume_word("IS");
            entry.collating_sequence = self.eat_word().map(|t| t.0);
            entry.syntax_meta.collating_span = Some(col_sp);
        } else if let Some((key_sym, _, _)) = self.eat_word() {
            let _ignored = self.consume_word("IS");
            if let Some((alpha_sym, _, _)) = self.eat_word() {
                entry
                    .syntax_meta
                    .key_collating_clauses
                    .push((key_sym, alpha_sym, col_sp));
            }
        }
    }

    /// Parses `LOCK [MODE] [IS] {EXCLUSIVE|AUTOMATIC|MANUAL} [WITH LOCK ON ...] [MASS-UPDATE|BULK-ADDITION]`.
    ///
    /// # Arguments
    ///
    /// * `meta` - Mutable [`SelectSyntaxMeta`] receiving vendor compatibility warnings.
    fn parse_lock_mode_clause(
        &mut self,
        meta: &mut SelectSyntaxMeta,
    ) -> (LockModeSpec, coblang_common::FileLockBatchHint) {
        let _ignored = self.consume_word("MODE");
        let _ignored = self.consume_word("IS");
        let mode = if self.consume_word("EXCLUSIVE") {
            LockModeSpec::Exclusive
        } else if self.consume_word("AUTOMATIC") {
            LockModeSpec::Automatic
        } else {
            let _ignored = self.consume_word("MANUAL");
            LockModeSpec::Manual
        };
        let mut batch_hint = coblang_common::FileLockBatchHint::None;
        loop {
            let sp = self.current_span();
            if self.consume_word("MASS-UPDATE") {
                batch_hint = coblang_common::FileLockBatchHint::MassUpdate;
                meta.unimplemented_clauses.push(("WITH MASS-UPDATE", sp));
                continue;
            }
            if self.consume_word("BULK-ADDITION") {
                batch_hint = coblang_common::FileLockBatchHint::BulkAddition;
                meta.unimplemented_clauses.push(("WITH BULK-ADDITION", sp));
                continue;
            }
            if self.consume_word("MULTIPLE") {
                meta.lock_cardinality = crate::ast::LockRecordCardinality::MultipleRecords;
                continue;
            }
            if self.consume_any_word(&["WITH", "LOCK", "ON", "RECORDS", "ROLLBACK"]) {
                continue;
            }
            if self.at_word("RECORD")
                && !self.at_word_pair("RECORD", "KEY")
                && !self.at_word_pair("RECORD", "DELIMITER")
                && !self.at_word_pair("RECORD", "SEQUENTIAL")
            {
                self.advance();
                continue;
            }
            break;
        }
        (mode, batch_hint)
    }

    /// Parses one or more targets in `ASSIGN TO ...`.
    ///
    /// # Arguments
    ///
    /// * `default_file_sym` - Enclosing `SELECT` file connector symbol (fallback for standalone `DISK`/`PRINTER`).
    /// * `lead_using` - Whether `USING` or `VARYING` immediately followed `ASSIGN [TO]`.
    /// * `targets` - Output target list.
    /// * `assign_meta` - Output per-target syntax metadata list.
    fn parse_assign_targets(
        &mut self,
        default_file_sym: SymbolId,
        mut lead_using: bool,
        targets: &mut Vec<AssignTarget>,
        assign_meta: &mut Vec<AssignTargetMeta>,
    ) -> bool {
        let mut saw_line_advancing = false;
        while !self.at_end_or_period()
            && (!is_select_clause_keyword(self.current_word())
                || self.at_word_pair("LINE", "ADVANCING"))
        {
            let target_off = self.current_span().start.as_u32();
            if self.consume_word_pair("LINE", "ADVANCING") {
                saw_line_advancing = true;
                let _ignored = self.consume_word("FILE");
            }
            let kw_sp = self.current_span();
            let (flavor, mut modifier) = self.parse_assign_flavor_and_modifier(&mut lead_using);
            if self.consume_word_pair("LINE", "ADVANCING") {
                saw_line_advancing = true;
                let _ignored = self.consume_word("FILE");
            }
            if modifier == AssignModifier::Unspecified
                && let Some(&(_, dir_mod)) = self
                    .word_directives
                    .assign_directives
                    .iter()
                    .rfind(|&&(off, _)| off <= target_off)
            {
                modifier = dir_mod;
            }
            if matches!(modifier, AssignModifier::Disk | AssignModifier::Printer)
                && flavor == AssignClauseFlavor::Standard
                && (self.at_end_or_period() || is_select_clause_keyword(self.current_word()))
            {
                targets.push(AssignTarget::Name {
                    sym: default_file_sym,
                    modifier,
                });
                assign_meta.push(AssignTargetMeta {
                    flavor,
                    diag_span: kw_sp,
                });
                break;
            }
            if matches!(self.peek().kind, TokenKind::StringLit { .. }) {
                let (lit, lit_sp) = self
                    .eat_any_word_or_string_sym()
                    .unwrap_or((SymbolId::new(0), kw_sp));
                if modifier == AssignModifier::Printer {
                    targets.push(AssignTarget::Name {
                        sym: lit,
                        modifier: AssignModifier::Printer,
                    });
                } else {
                    targets.push(AssignTarget::Literal(lit));
                }
                assign_meta.push(AssignTargetMeta {
                    flavor,
                    diag_span: lit_sp,
                });
            } else if let Some((sym, var_sp, _)) = self.eat_word() {
                if matches!(self.sym_str(sym), "DISPLAY" | "KEYBOARD") {
                    targets.push(AssignTarget::Device(sym));
                } else {
                    targets.push(AssignTarget::Name { sym, modifier });
                }
                let next_sp = self.current_span();
                self.emit_assign_flavor_diagnostic(flavor, kw_sp, next_sp);
                assign_meta.push(AssignTargetMeta {
                    flavor,
                    diag_span: var_sp,
                });
            } else {
                break;
            }
        }
        saw_line_advancing
    }

    /// Consumes optional `USING`/`VARYING`, `DYNAMIC`, `EXTERNAL`, `DISK [FROM]`, or `PRINTER` prefixes on an `ASSIGN` target.
    ///
    /// # Arguments
    ///
    /// * `lead_using` - Mutable flag indicating a leading `USING` / `VARYING` before the first target.
    fn parse_assign_flavor_and_modifier(
        &mut self,
        lead_using: &mut bool,
    ) -> (AssignClauseFlavor, AssignModifier) {
        let mut flavor = if *lead_using {
            *lead_using = false;
            AssignClauseFlavor::UsingOrVarying
        } else if self.consume_any_word(&["USING", "VARYING"]) {
            AssignClauseFlavor::UsingOrVarying
        } else {
            AssignClauseFlavor::Standard
        };
        let modifier = if flavor == AssignClauseFlavor::UsingOrVarying {
            AssignModifier::Dynamic
        } else if self.consume_word("DYNAMIC") {
            let _ignored = self.consume_word("DISK");
            flavor = AssignClauseFlavor::ExplicitDynamicOrExternal;
            AssignModifier::Dynamic
        } else if self.consume_word("EXTERNAL") {
            let _ignored = self.consume_word("DISK");
            flavor = AssignClauseFlavor::ExplicitDynamicOrExternal;
            AssignModifier::External
        } else if self.consume_word("DISK") {
            if self.consume_any_word(&["USING", "VARYING"]) {
                flavor = AssignClauseFlavor::UsingOrVarying;
                AssignModifier::Dynamic
            } else if self.consume_word("FROM") {
                flavor = AssignClauseFlavor::DiskFrom;
                AssignModifier::Disk
            } else {
                AssignModifier::Disk
            }
        } else if self.consume_word("PRINTER") {
            AssignModifier::Printer
        } else {
            AssignModifier::Unspecified
        };
        (flavor, modifier)
    }

    /// Dispatches dialect feature-rule checks for `USING`/`VARYING`, `DISK FROM`, or `EXTERNAL`/`DYNAMIC` `ASSIGN` targets.
    ///
    /// # Arguments
    ///
    /// * `flavor` - Parsed [`AssignClauseFlavor`].
    /// * `kw_sp` - Span of the leading `ASSIGN` target modifier keyword.
    /// * `next_sp` - Span immediately following the consumed target identifier.
    fn emit_assign_flavor_diagnostic(
        &mut self,
        flavor: AssignClauseFlavor,
        kw_sp: SourceSpan,
        next_sp: SourceSpan,
    ) {
        match flavor {
            AssignClauseFlavor::UsingOrVarying => {
                self.emit_assign_syntax_feature_rule(
                    coblang_diag::FeatureRuleKey::AssignUsingVariable,
                    "ASSIGN USING/VARYING variable used",
                    next_sp,
                );
            }
            AssignClauseFlavor::DiskFrom => {
                self.emit_assign_syntax_feature_rule(
                    coblang_diag::FeatureRuleKey::AssignDiskFrom,
                    "ASSIGN DISK FROM used",
                    next_sp,
                );
            }
            AssignClauseFlavor::ExplicitDynamicOrExternal => {
                self.emit_assign_syntax_feature_rule(
                    coblang_diag::FeatureRuleKey::AssignExtDyn,
                    "ASSIGN EXTERNAL/DYNAMIC used",
                    kw_sp,
                );
            }
            AssignClauseFlavor::Standard => {}
        }
    }

    /// Emits a dialect feature-rule warning or error for syntactic `ASSIGN` sub-clauses.
    ///
    /// # Arguments
    ///
    /// * `rule_key` - `.conf` feature key.
    /// * `msg` - Diagnostic message.
    /// * `span` - Source span at reduction point.
    fn emit_assign_syntax_feature_rule(
        &mut self,
        rule_key: coblang_diag::FeatureRuleKey,
        msg: &str,
        span: SourceSpan,
    ) {
        let Some(&disp) = self.dialect.feature_rules.get(&rule_key) else {
            return;
        };
        match disp {
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable => {
                self.emit_syntax_error(span, msg);
            }
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Archaic
            | coblang_diag::FeatureDisposition::Obsolete => {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Others,
                    Some(span),
                    String::from(msg),
                ));
            }
        }
    }

    /// Parses `{[LINE] SEQUENTIAL | RELATIVE | INDEXED}`.
    fn parse_file_organization(&mut self) -> FileOrganization {
        if self.consume_word("LINE") {
            let _ignored = self.consume_word("SEQUENTIAL");
            FileOrganization::LineSequential
        } else if self.consume_word("RELATIVE") {
            FileOrganization::Relative
        } else if self.at_word("INDEXED") {
            let idx_sp = self.current_span();
            self.advance();
            self.check_era_feature(
                coblang_diag::FeatureRuleKey::IndexedOrganization,
                "ORGANIZATION IS INDEXED",
                idx_sp,
            );
            FileOrganization::Indexed
        } else {
            let _ignored = self.consume_word("RECORD");
            let _ignored = self.consume_word("BINARY");
            let _ignored = self.consume_word("SEQUENTIAL");
            FileOrganization::Sequential
        }
    }

    /// Parses `ALTERNATE [RECORD] [KEY] [IS] ... [WITH [NO] DUPLICATES] [PASSWORD IS ...] [SUPPRESS WHEN ...]`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Enclosing [`FileControlEntry`] receiving optional `PASSWORD` clauses.
    fn parse_alternate_key_clause_with_spans(
        &mut self,
        entry: &mut FileControlEntry,
    ) -> (AlternateKeySpec, Vec<SourceSpan>) {
        let ak_span = self.current_span();
        let _ignored = self.consume_word("RECORD");
        let _ignored = self.consume_word("KEY");
        let _ignored = self.consume_word("IS");
        let (split_name, segments, seg_spans) = self.parse_key_segments_with_spans();
        let mut duplicates = DuplicatePolicy::Unique;
        let mut suppression = None;
        loop {
            let sp = self.current_span();
            if self.consume_word("WITH") {
                if self.consume_word_pair("NO", "DUPLICATES") {
                    duplicates = DuplicatePolicy::Unique;
                } else if self.consume_word("DUPLICATES") {
                    duplicates = DuplicatePolicy::WithDuplicates;
                }
            } else if self.consume_word_pair("NO", "DUPLICATES") {
                duplicates = DuplicatePolicy::Unique;
            } else if self.consume_word("DUPLICATES") {
                duplicates = DuplicatePolicy::WithDuplicates;
            } else if self.consume_word("PASSWORD") {
                let _ignored = self.consume_word("IS");
                if let Some((pw_sym, _)) = self.eat_any_word_or_string_sym() {
                    entry.syntax_meta.password_clauses.push((pw_sym, sp));
                }
            } else if self.consume_word("SUPPRESS") {
                let _ignored = self.consume_word("WHEN");
                let is_all = self.consume_word("ALL");
                if let Some((lit_sym, _)) = self.eat_any_word_or_string_sym() {
                    suppression = Some(if is_all {
                        AltKeySuppression::WhenAll(lit_sym)
                    } else {
                        AltKeySuppression::WhenLiteral(lit_sym)
                    });
                }
            } else {
                break;
            }
        }
        (
            AlternateKeySpec {
                split_name,
                segments,
                duplicates,
                suppression,
                span: ak_span,
            },
            seg_spans,
        )
    }

    /// Parses primary or split key segments alongside each segment's starting [`SourceSpan`].
    fn parse_key_segments_with_spans(
        &mut self,
    ) -> (Option<SymbolId>, Vec<Vec<SymbolId>>, Vec<SourceSpan>) {
        let first_sp = self.current_span();
        let first = self.parse_simple_qualified_syms();
        if self.peek().kind == TokenKind::Eq || self.consume_word("SOURCE") {
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            } else {
                let _ignored = self.consume_word("IS");
            }
            let mut segs = Vec::new();
            let mut spans = Vec::new();
            while !self.at_split_key_end() {
                let seg_sp = self.current_span();
                let seg = self.parse_simple_qualified_syms();
                if seg.is_empty() {
                    break;
                }
                segs.push(seg);
                spans.push(seg_sp);
            }
            (first.first().copied(), segs, spans)
        } else if first.is_empty() {
            (None, Vec::new(), Vec::new())
        } else {
            if !self.at_split_key_end() {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected Identifier, expecting SEQUENTIAL",
                );
                while !self.at_split_key_end() {
                    self.advance();
                }
            }
            (None, vec![first], vec![first_sp])
        }
    }

    /// Returns `true` when at `.`, EOF, a `SELECT` clause keyword, `WITH`/`NO`/`DUPLICATES`, `PASSWORD`, or `SUPPRESS`.
    #[must_use]
    fn at_split_key_end(&self) -> bool {
        self.at_end_or_period()
            || is_select_clause_keyword(self.current_word())
            || matches!(
                self.current_word(),
                Some("WITH" | "NO" | "DUPLICATES" | "SUPPRESS" | "PASSWORD")
            )
    }

    /// Parses `base [{IN|OF} qual ...]` into `Vec<SymbolId>`.
    pub(crate) fn parse_simple_qualified_syms(&mut self) -> Vec<SymbolId> {
        let mut path = Vec::new();
        let Some((base, _, _)) = self.eat_word() else {
            return path;
        };
        path.push(base);
        while self.consume_any_word(&["IN", "OF"]) {
            if let Some((q, _, _)) = self.eat_word() {
                path.push(q);
            } else {
                break;
            }
        }
        path
    }

    /// Parses `I-O-CONTROL.` clauses (`SAME [RECORD | SORT | SORT-MERGE] AREA FOR ...`).
    ///
    /// # Arguments
    ///
    /// * `ioc` - Mutable [`IoControlParagraph`].
    fn parse_io_control(&mut self, ioc: &mut IoControlParagraph) {
        while !self.at_eof() && !self.starts_after_env_division() {
            if self.consume_period() {
                continue;
            }
            if self.consume_word("SAME") {
                let sp = self.current_span();
                let kind = if self.consume_word("RECORD") {
                    SameAreaKind::RecordArea
                } else if self.consume_any_word(&["SORT", "SORT-MERGE"]) {
                    SameAreaKind::SortMergeArea
                } else {
                    SameAreaKind::BufferArea
                };
                let _ignored = self.consume_word("AREA");
                let _ignored = self.consume_word("FOR");
                let mut files = Vec::new();
                while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                    if let Some((f, _, _)) = self.eat_word() {
                        files.push(f);
                    } else {
                        break;
                    }
                }
                ioc.same_areas.push(SameAreaClause {
                    kind,
                    files,
                    span: sp,
                });
            } else if self.at_word("APPLY") {
                self.advance();
                if self.consume_word("COMMIT") {
                    let _ignored = self.consume_word("ON");
                    while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                        if let Some((sym, sp, _)) = self.eat_word() {
                            ioc.apply_commit_targets.push((sym, sp));
                        } else {
                            break;
                        }
                    }
                } else {
                    while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                        self.advance();
                    }
                    self.skip_separators();
                    ioc.obsolete_clauses
                        .push(("DOS/VS APPLY phrase", self.current_span()));
                }
            } else if self.at_word("MULTIPLE") {
                let mult_sp = self.current_span();
                self.advance();
                ioc.obsolete_clauses.push(("MULTIPLE FILE TAPE", mult_sp));
                while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                    self.advance();
                }
            } else if self.at_word("RERUN") {
                let rr_sp = self.current_span();
                self.advance();
                ioc.obsolete_clauses.push(("RERUN", rr_sp));
                while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                    self.advance();
                }
            } else {
                self.advance();
            }
        }
    }

    /// Returns `true` if the current token is `TokenKind::Period`.
    #[must_use]
    pub(crate) fn at_period(&self) -> bool {
        self.peek_non_sep_at(0)
            .is_some_and(|t| t.kind == TokenKind::Period)
    }

    /// Returns `true` when at EOF, `.`, or the start of an `IDENTIFICATION`/major-division header.
    #[must_use]
    fn at_id_clause_end(&self) -> bool {
        self.at_end_or_period() || self.starts_division_or_id_para()
    }

    /// Returns `true` when at EOF, post-`ENVIRONMENT` boundary, or any word in `stop_words`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Paragraph header words terminating the current paragraph.
    #[must_use]
    fn at_env_para_stop(&self, stop_words: &[&str]) -> bool {
        self.at_eof()
            || self.starts_after_env_division()
            || self.current_word().is_some_and(|w| stop_words.contains(&w))
    }

    /// Returns `true` when at EOF, `.`, post-`ENVIRONMENT` boundary, or any word in `stop_words`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause/paragraph header words terminating the current clause.
    #[must_use]
    fn at_env_clause_end(&self, stop_words: &[&str]) -> bool {
        self.at_end_or_period() || self.at_env_para_stop(stop_words)
    }

    /// Returns `true` when positioned at `ENVIRONMENT`, `DATA`, `PROCEDURE`, or `END <unit>`.
    #[must_use]
    pub(crate) fn starts_major_division(&self) -> bool {
        (matches!(
            self.current_word(),
            Some("ENVIRONMENT" | "DATA" | "PROCEDURE")
        ) && self.peek_word_at(1, "DIVISION"))
            || self.starts_after_env_division()
    }

    /// Returns `true` when positioned at `OPTIONS`, `AUTHOR`..`REMARKS`, or a major division.
    #[must_use]
    fn starts_division_or_id_para(&self) -> bool {
        matches!(
            self.current_word(),
            Some(
                "OPTIONS"
                    | "AUTHOR"
                    | "INSTALLATION"
                    | "DATE-WRITTEN"
                    | "DATE-COMPILED"
                    | "SECURITY"
                    | "REMARKS"
            )
        ) || self.starts_major_division()
    }

    /// Returns `true` when positioned at `DATA DIVISION`, `PROCEDURE DIVISION`, `FACTORY`, `OBJECT`, or `END <unit>`.
    #[must_use]
    pub(crate) fn starts_after_env_division(&self) -> bool {
        (matches!(self.current_word(), Some("DATA" | "PROCEDURE"))
            && self.peek_word_at(1, "DIVISION"))
            || (matches!(
                self.current_word(),
                Some(
                    "FILE"
                        | "WORKING-STORAGE"
                        | "LOCAL-STORAGE"
                        | "LINKAGE"
                        | "REPORT"
                        | "SCREEN"
                        | "COMMUNICATION"
                )
            ) && self.peek_word_at(1, "SECTION"))
            || matches!(self.current_word(), Some("FACTORY" | "OBJECT"))
            || self.starts_nested_program()
            || self.at_end_unit_header()
    }

    /// Returns the canonical uppercase string of the `offset`-th non-separator word token.
    ///
    /// # Arguments
    ///
    /// * `offset` - Logical token offset.
    #[must_use]
    pub(crate) fn peek_word_str_at(&self, offset: usize) -> Option<&str> {
        let tok = self.peek_non_sep_at(offset)?;
        if let TokenKind::Word { sym, .. } = tok.kind {
            let resolved = self.kw_str(sym);
            (!resolved.is_empty()).then_some(resolved)
        } else {
            None
        }
    }
}

/// Checks whether `w` begins a new `SELECT` sub-clause.
///
/// # Arguments
///
/// * `w` - Optional current uppercase keyword.
#[must_use]
fn is_select_clause_keyword(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "ASSIGN"
                | "ORGANIZATION"
                | "SEQUENTIAL"
                | "LINE"
                | "RELATIVE"
                | "INDEXED"
                | "ACCESS"
                | "RECORD"
                | "ALTERNATE"
                | "FILE"
                | "FILE-LIMIT"
                | "FILE-LIMITS"
                | "TRACK-AREA"
                | "TRACK-LIMIT"
                | "ACTUAL"
                | "PASSWORD"
                | "STATUS"
                | "LOCK"
                | "PADDING"
                | "COLLATING"
                | "RESERVE"
                | "SHARING"
                | "SELECT"
        )
    )
}
