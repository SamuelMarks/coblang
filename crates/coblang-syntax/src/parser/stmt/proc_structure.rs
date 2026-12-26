//! Cohesive `proc_structure` submodule for `stmt`.

use super::{SectionScope, SegmentSignPresence, is_block_terminator_word};
use crate::ast::data_div::GlobalVisibility;
use crate::ast::proc_div::{
    CorrespondingMode, DeclarativeSection, Paragraph, ParamOptionality, PassingMode,
    ProcedureDivision, ProcedureHeader, ProcedureSection, Sentence, Stmt, UseClause, UsingParam,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan};

impl Parser<'_> {
    /// Parses optional `PROCEDURE DIVISION [USING ...] [RETURNING ...] [CHAINING ...].`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_optional_procedure_division(&mut self) -> Result<ProcedureDivision> {
        let start = self.current_span();
        let header = if self.consume_word_pair("PROCEDURE", "DIVISION") {
            let hdr = self.parse_procedure_header();
            self.consume_header_period();
            hdr
        } else if self.starts_proc_division_body_without_header() {
            self.emit_missing_header(start, "PROCEDURE DIVISION");
            ProcedureHeader::default()
        } else {
            return Ok(ProcedureDivision::default());
        };

        let declaratives = if self.consume_word("DECLARATIVES") {
            let _ignored = self.consume_period();
            self.parse_declaratives()?
        } else {
            Vec::new()
        };

        let mut initial_sentences = Vec::new();
        let mut paragraphs = Vec::new();
        let mut sections = Vec::new();

        self.parse_sentences_until_header(&mut initial_sentences)?;

        while !self.at_eof() && !self.starts_after_proc_division() {
            if self.at_section_header() {
                sections.push(self.parse_procedure_section()?);
            } else if self.at_paragraph_header() {
                paragraphs.push(self.parse_paragraph()?);
            } else {
                self.advance();
            }
        }

        self.check_procedure_control_flow(&initial_sentences, &paragraphs, &sections);

        Ok(ProcedureDivision {
            header,
            declaratives,
            initial_sentences,
            paragraphs,
            sections,
            span: Some(start.merge(self.current_span())),
        })
    }

    /// Returns `true` when positioned at a `PROCEDURE DIVISION` statement, paragraph, section, or residual body token without its division header.
    #[must_use]
    pub(super) fn starts_proc_division_body_without_header(&self) -> bool {
        !self.at_eof()
            && !self.starts_after_proc_division()
            && !matches!(
                self.current_word(),
                Some(
                    "IDENTIFICATION"
                        | "ID"
                        | "PROGRAM-ID"
                        | "FUNCTION-ID"
                        | "CLASS-ID"
                        | "INTERFACE-ID"
                        | "FACTORY"
                        | "OBJECT"
                        | "METHOD-ID"
                        | "ENVIRONMENT"
                        | "DATA"
                        | "END"
                )
            )
    }

    /// Parses `[conv] [USING ...] [CHAINING ...] [RETURNING/GIVING ...] [WITH ... LINKAGE]` on `PROCEDURE DIVISION`.
    pub(super) fn parse_procedure_header(&mut self) -> ProcedureHeader {
        use crate::parser::stmt_diag::ConvSite;

        let mut header = ProcedureHeader::default();
        let leading = self.try_eat_leading_call_convention(ConvSite::ProcedureDiv);
        while !self.at_end_or_period() {
            if self.try_eat_with_linkage_clause(ConvSite::ProcedureDiv, leading) {
                continue;
            }
            if self.consume_word("USING") {
                header.using_params = self.parse_formal_using_list();
            } else if self.consume_word("CHAINING") {
                while !self.at_end_or_period()
                    && !matches!(
                        self.current_word(),
                        Some("RETURNING" | "GIVING" | "RAISING")
                    )
                    && !self.at_with_linkage_start()
                    && let Some((sym, _, _)) = self.eat_word()
                {
                    header.chaining_params.push(sym);
                }
            } else if self.consume_any_word(&["RETURNING", "GIVING"]) {
                let kw_sp = self.current_span();
                if self.consume_any_word(&["OMITTED", "NOTHING"]) {
                    header.returning_omitted = Some(kw_sp);
                } else {
                    header.returning = self.eat_word().map(|t| t.0);
                }
            } else if self.at_word("RAISING") {
                let r_sp = self.current_span();
                self.advance();
                header.raising_span = Some(r_sp);
                header.raising = self.parse_raising_clause_targets(r_sp);
            } else {
                self.advance();
            }
        }
        header
    }

    /// Parses `[LAST [EXCEPTION] | [EXCEPTION] OBJECT [FACTORY [OF]] cls | [EXCEPTION] [CONDITION] ec_or_cls] ...` after `RAISING`.
    ///
    /// # Arguments
    ///
    /// * `r_sp` - Source span of the `RAISING` keyword.
    pub(super) fn parse_raising_clause_targets(
        &mut self,
        r_sp: SourceSpan,
    ) -> Vec<crate::ast::proc_div::RaisingTarget> {
        if self.dialect.is_strict_standard_cobol()
            && self
                .dialect
                .base_dialect
                .standard_era()
                .is_some_and(|e| e < coblang_common::StandardEra::Cobol2014)
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(r_sp),
                String::from("PROCEDURE DIVISION RAISING does not conform to active dialect"),
            ));
        }
        let mut out = Vec::new();
        while !self.at_end_or_period()
            && !matches!(
                self.current_word(),
                Some("USING" | "RETURNING" | "GIVING" | "CHAINING")
            )
            && !self.at_with_linkage_start()
        {
            if self.at_word("LAST") {
                let sp = self.current_span();
                self.advance();
                let _ignored = self.consume_word("EXCEPTION");
                out.push(crate::ast::proc_div::RaisingTarget::Last(sp));
                continue;
            }
            let _had_exc = self.consume_word("EXCEPTION");
            let had_cond = self.consume_word("CONDITION");
            let had_obj = self.consume_word("OBJECT");
            let is_factory = if self.consume_word("FACTORY") {
                let _ignored = self.consume_word("OF");
                true
            } else {
                false
            };
            let Some((sym, sp, _)) = self.eat_word() else {
                break;
            };
            let upper = self.sym_str(sym);
            if had_obj || is_factory || (!had_cond && !upper.starts_with("EC-")) {
                out.push(crate::ast::proc_div::RaisingTarget::ExceptionObject {
                    class_sym: sym,
                    is_factory,
                    span: sp,
                });
            } else {
                out.push(crate::ast::proc_div::RaisingTarget::Condition {
                    ec_sym: sym,
                    span: sp,
                });
            }
        }
        out
    }

    /// Returns `true` when positioned at `WITH <convention> LINKAGE`.
    #[must_use]
    pub(super) fn at_with_linkage_start(&self) -> bool {
        self.at_word("WITH") && self.peek_word_at(2, "LINKAGE")
    }

    /// Parses formal `[BY REFERENCE|VALUE|CONTENT] [OPTIONAL] name ...` parameter list.
    pub(super) fn parse_formal_using_list(&mut self) -> Vec<UsingParam> {
        let mut params = Vec::new();
        let mut seen_by_ref = std::collections::BTreeSet::new();
        let mut mode = PassingMode::ByReference;
        while !self.at_end_or_period()
            && !matches!(
                self.current_word(),
                Some("RETURNING" | "GIVING" | "CHAINING" | "RAISING")
            )
            && !self.at_with_linkage_start()
        {
            let _ignored = self.consume_word("BY");
            if self.consume_word("VALUE") {
                mode = PassingMode::ByValue;
                continue;
            }
            if self.consume_word("CONTENT") {
                mode = PassingMode::ByContent;
                continue;
            }
            if self.consume_word("REFERENCE") {
                mode = PassingMode::ByReference;
                continue;
            }
            let optionality = if self.consume_word("OPTIONAL") {
                ParamOptionality::Optional
            } else {
                ParamOptionality::Required
            };
            let had_sign_mod = self.consume_any_word(&["UNSIGNED", "SIGNED"]);
            if had_sign_mod || self.consume_word("SIZE") {
                let _ignored = self.consume_word("SIZE");
                let _ignored = self.consume_word("IS");
                if !self.consume_any_word(&["AUTO", "DEFAULT"])
                    && matches!(self.peek().kind, TokenKind::IntegerLit(_))
                {
                    self.advance();
                }
            }
            let Some((name, span, _)) = self.eat_word() else {
                break;
            };
            if mode == PassingMode::ByReference && !seen_by_ref.insert(name) {
                let orig = self
                    .interner
                    .resolve_original(name)
                    .unwrap_or("")
                    .to_owned();
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0003Syntax,
                    Some(span),
                    format!("duplicate USING BY REFERENCE item '{orig}'"),
                ));
            }
            params.push(UsingParam {
                mode,
                optionality,
                name,
                span,
            });
        }
        params
    }

    /// Returns `true` when positioned at `END DECLARATIVES`.
    #[must_use]
    pub(super) fn at_end_declaratives(&self) -> bool {
        self.at_word_pair("END", "DECLARATIVES")
    }

    /// Parses `DECLARATIVES. ... END DECLARATIVES.`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_declaratives(&mut self) -> Result<Vec<DeclarativeSection>> {
        let mut out = Vec::new();
        while !self.at_eof() && !self.at_end_declaratives() && !self.starts_after_proc_division() {
            let Some((name, span)) = self.eat_any_word_or_string_sym() else {
                self.advance();
                continue;
            };
            let _ignored = self.consume_word("SECTION");
            let _ignored = self.parse_section_segment_priority(SectionScope::Declaratives);
            let _ignored = self.consume_period();
            let use_clause = if self.at_word("USE") {
                let u = self.parse_use_clause()?;
                let _ignored = self.consume_period();
                u
            } else {
                UseClause::AfterException {
                    global: GlobalVisibility::Local,
                    targets: Vec::new(),
                }
            };

            let mut initial_sentences = Vec::new();
            let mut paragraphs = Vec::new();
            self.parse_sentences_until_header(&mut initial_sentences)?;
            while !self.at_section_or_decl_end() {
                paragraphs.push(self.parse_paragraph()?);
            }
            out.push(DeclarativeSection {
                name,
                use_clause,
                initial_sentences,
                paragraphs,
                span,
            });
        }
        if self.consume_word_pair("END", "DECLARATIVES") {
            let _ignored = self.consume_period();
        }
        Ok(out)
    }

    /// Parses `USE [GLOBAL] AFTER ...` / `USE [GLOBAL] BEFORE REPORTING ...` / `USE FOR DEBUGGING ...`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_use_clause(&mut self) -> Result<UseClause> {
        let use_start = self.current_span();
        let _ignored = self.consume_word("USE");
        let global = if self.at_word("GLOBAL") {
            let g_sp = self.current_span();
            self.advance();
            self.reject_in_pre_cobol85("USE GLOBAL clause", g_sp);
            GlobalVisibility::Global
        } else {
            GlobalVisibility::Local
        };
        if self.consume_word("BEFORE") {
            let _ignored = self.consume_word("REPORTING");
            let (group, g_sp) = self.eat_word().map_or(
                (coblang_common::SymbolId::new(0), use_start),
                |(s, sp, _)| (s, sp),
            );
            return Ok(UseClause::BeforeReporting {
                global,
                group,
                use_span: use_start.merge(g_sp),
            });
        }
        if self.consume_word_pair("FOR", "DEBUGGING") || self.consume_word("DEBUGGING") {
            let _ignored = self.consume_word("ON");
            let mut targets = Vec::new();
            while !self.at_end_or_period() {
                self.tick()?;
                if self.at_word_pair("ALL", "PROCEDURES") {
                    let sp = self.current_span();
                    self.advance();
                    let end_sp = self.current_span();
                    self.advance();
                    targets.push(crate::ast::DebugUseTarget::AllProcedures(sp.merge(end_sp)));
                } else if self.consume_word("ALL") {
                    if (self.dialect.base_dialect != coblang_common::Dialect::Acu
                        && !self
                            .dialect
                            .explicit_not_reserved_words
                            .contains("REFERENCES"))
                        || self.dialect.explicit_reserved_words.contains("REFERENCES")
                        || self.dialect.reserved_words.contains("REFERENCES")
                    {
                        let _ignored = self.consume_word("REFERENCES");
                    }
                    let _ignored = self.consume_word("OF");
                    let dref = self.parse_data_ref()?;
                    targets.push(crate::ast::DebugUseTarget::AllReferencesOf(dref));
                } else if self.current_word().is_some() {
                    let dref = self.parse_data_ref()?;
                    targets.push(crate::ast::DebugUseTarget::Target(dref));
                } else {
                    self.advance();
                }
            }
            return Ok(UseClause::ForDebugging { targets });
        }
        let _ignored = self.consume_word("AFTER");
        let _ignored = self.consume_word("STANDARD");
        let _ignored = self.consume_any_word(&["EXCEPTION", "ERROR"]);
        let _ignored = self.consume_word("PROCEDURE");
        let _ignored = self.consume_word("ON");
        let mut targets = Vec::new();
        let mut next_is_object = false;
        while !self.at_end_or_period() {
            self.tick()?;
            if self.consume_word("CONDITION") {
                next_is_object = false;
                continue;
            }
            if self.consume_word("OBJECT") {
                next_is_object = true;
                continue;
            }
            if let Some((sym, _, _)) = self.eat_word() {
                if next_is_object {
                    let orig = self
                        .interner
                        .resolve_original(sym)
                        .unwrap_or("OBJECT")
                        .to_owned();
                    let tagged = self.interner.intern(&format!("__OO_EXC_OBJ__:{orig}"))?;
                    targets.push(tagged);
                } else {
                    targets.push(sym);
                }
            } else {
                self.advance();
            }
        }
        Ok(UseClause::AfterException { global, targets })
    }

    /// Parses a named `ProcedureSection` (`name SECTION [priority]. ...`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_procedure_section(&mut self) -> Result<ProcedureSection> {
        let start = self.current_span();
        if let Some(sec_kw) = self.current_word().filter(|w| {
            matches!(
                *w,
                "WORKING-STORAGE"
                    | "LOCAL-STORAGE"
                    | "LINKAGE"
                    | "FILE"
                    | "REPORT"
                    | "SCREEN"
                    | "COMMUNICATION"
                    | "CONFIGURATION"
                    | "INPUT-OUTPUT"
            )
        }) {
            let kw_owned = sec_kw.to_owned();
            self.emit_syntax_error(start, &format!("syntax error, unexpected {kw_owned}"));
        }
        let (name, _) = self
            .eat_any_word_or_string_sym()
            .unwrap_or((coblang_common::SymbolId::new(0), start));
        let _ignored = self.consume_word("SECTION");
        let segment_priority = self.parse_section_segment_priority(SectionScope::MainBody);
        let _ignored = self.consume_period();

        let mut initial_sentences = Vec::new();
        let mut paragraphs = Vec::new();
        self.parse_sentences_until_header(&mut initial_sentences)?;
        while !self.at_section_or_decl_end() {
            paragraphs.push(self.parse_paragraph()?);
        }
        Ok(ProcedureSection {
            name,
            segment_priority,
            initial_sentences,
            paragraphs,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses and validates an optional `SECTION <segment-priority>` number.
    ///
    /// # Arguments
    ///
    /// * `scope` - Enclosing [`SectionScope`] (`Declaratives` vs `MainBody`).
    pub(super) fn parse_section_segment_priority(&mut self, scope: SectionScope) -> Option<u8> {
        let seg_sp = self.current_span();
        let (val, had_sign) = if matches!(self.peek().kind, TokenKind::Plus | TokenKind::Minus) {
            self.advance();
            (self.eat_u32_lit().unwrap_or(0), SegmentSignPresence::Signed)
        } else if let TokenKind::IntegerLit(sym) = self.peek().kind {
            let text = self.sym_str(sym);
            let signed = if text.starts_with('+') || text.starts_with('-') {
                SegmentSignPresence::Signed
            } else {
                SegmentSignPresence::Unsigned
            };
            let parsed = text
                .trim_start_matches(['+', '-'])
                .parse::<u32>()
                .unwrap_or(0);
            self.advance();
            (parsed, signed)
        } else {
            return None;
        };
        if had_sign == SegmentSignPresence::Signed {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0003Syntax,
                Some(seg_sp),
                String::from("unsigned integer value expected"),
            ));
        }
        self.diagnose_section_segment_priority(val, scope, seg_sp);
        u8::try_from(val).ok()
    }

    /// Emits era- and scope-appropriate diagnostics on a parsed section `segment-number`.
    ///
    /// # Arguments
    ///
    /// * `val` - Parsed unsigned segment priority number.
    /// * `scope` - Whether the section resides in `DECLARATIVES` or main `PROCEDURE DIVISION`.
    /// * `seg_sp` - Token span of the segment number.
    pub(super) fn diagnose_section_segment_priority(
        &mut self,
        val: u32,
        scope: SectionScope,
        seg_sp: SourceSpan,
    ) {
        if self.dialect.base_dialect.is_pre_cobol85() {
            let invalid_seg = match scope {
                SectionScope::Declaratives => val >= 50,
                SectionScope::MainBody => val > 99,
            };
            if invalid_seg {
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0003Syntax,
                    Some(seg_sp),
                    String::from("SECTION segment-number out of valid range"),
                ));
            }
        } else if self.dialect.base_dialect == coblang_common::Dialect::Cobol85 {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Obsolete,
                Some(seg_sp),
                String::from("section segments is obsolete in COBOL 85"),
            ));
            match scope {
                SectionScope::Declaratives => {
                    if val >= 50 {
                        self.sink.emit(coblang_diag::Diagnostic::error(
                            coblang_diag::DiagnosticCode::E0003Syntax,
                            Some(seg_sp),
                            String::from(
                                "SECTION segment-number in DECLARATIVES must be less than 50",
                            ),
                        ));
                    }
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Unfinished,
                        Some(seg_sp),
                        String::from("SECTION segment within DECLARATIVES is not implemented"),
                    ));
                }
                SectionScope::MainBody => {
                    if val > 99 {
                        self.sink.emit(coblang_diag::Diagnostic::error(
                            coblang_diag::DiagnosticCode::E0003Syntax,
                            Some(seg_sp),
                            String::from("SECTION segment-number must be less than or equal to 99"),
                        ));
                    }
                }
            }
        } else if matches!(
            self.dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::SectionSegments)
                .copied(),
            Some(
                coblang_diag::FeatureDisposition::Unconformable
                    | coblang_diag::FeatureDisposition::Error
            )
        ) && !self.dialect.is_cobc_flavor()
            && !self.dialect.is_gcobol_flavor()
            && !self.is_explicitly_relaxed()
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(seg_sp),
                format!(
                    "section segment-number does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        } else {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Others,
                Some(seg_sp),
                String::from("section segments ignored"),
            ));
        }
    }

    /// Parses a named `Paragraph` (`name. sentence...`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_paragraph(&mut self) -> Result<Paragraph> {
        let start = self.current_span();
        let (name, _) = self
            .eat_any_word_or_string_sym()
            .unwrap_or((coblang_common::SymbolId::new(0), start));
        let _ignored = self.consume_period();

        let mut sentences = Vec::new();
        if self.is_note_verb_enabled() && self.at_word("NOTE") {
            let note_sp = self.current_span();
            self.check_era_feature(coblang_diag::FeatureRuleKey::NoteStatement, "NOTE", note_sp);
            while !self.at_sentence_boundary() {
                self.advance();
            }
        } else {
            self.parse_sentences_until_header(&mut sentences)?;
        }
        Ok(Paragraph {
            name,
            sentences,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses zero or more period-terminated [`Sentence`]s until a section, paragraph, or unit boundary.
    ///
    /// # Arguments
    ///
    /// * `out` - Output [`Sentence`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_sentences_until_header(&mut self, out: &mut Vec<Sentence>) -> Result<()> {
        while !self.at_sentence_boundary() {
            let sent_start = self.current_span();
            let mut statements = Vec::new();
            let mut suppress_missing_period = false;
            while !self.at_period() && !self.at_sentence_boundary() {
                if self.at_word_pair("PROCEDURE", "DIVISION") {
                    self.emit_syntax_error(
                        self.current_span(),
                        "syntax error, unexpected PROCEDURE",
                    );
                    self.advance();
                    self.advance();
                    let _ignored = self.parse_procedure_header();
                    let _ignored = self.consume_period();
                    suppress_missing_period = true;
                    break;
                }
                let errs_before = self.sink.error_count();
                if let Some(stmt) = self.parse_one_stmt()? {
                    if self.sink.error_count() > errs_before && self.at_section_header() {
                        suppress_missing_period = true;
                    }
                    statements.push(stmt);
                } else if let Some(cw) = self.current_word() {
                    let bad_kw = cw.to_owned();
                    self.emit_syntax_error(
                        self.current_span(),
                        &format!("syntax error, unexpected {bad_kw}"),
                    );
                    self.advance();
                } else if matches!(self.peek().kind, TokenKind::IntegerLit(_)) {
                    let err_sp = self
                        .peek_non_sep_at(1)
                        .map_or_else(|| self.current_span(), |t| t.span);
                    self.emit_syntax_error(
                        err_sp,
                        "syntax error, unexpected Identifier, expecting SECTION or .",
                    );
                    self.consume_to_period();
                    suppress_missing_period = true;
                    break;
                } else {
                    let tok_lbl = match &self.peek().kind {
                        TokenKind::Star => "*",
                        TokenKind::Slash => "/",
                        TokenKind::Lt => "<",
                        TokenKind::Eq => "=",
                        TokenKind::Gt => ">",
                        TokenKind::Plus => "+",
                        TokenKind::Minus => "-",
                        TokenKind::StringLit { .. }
                        | TokenKind::DecimalLit { .. }
                        | TokenKind::FloatLit(_) => "Literal",
                        _ => "token",
                    };
                    self.emit_syntax_error(
                        self.current_span(),
                        &format!("syntax error, unexpected {tok_lbl}"),
                    );
                    self.advance();
                    while !self.at_end_or_period()
                        && !self.at_sentence_boundary()
                        && !self.current_word_and_sym().is_some_and(|(w, sym)| {
                            !matches!(w, "PIC" | "PICTURE")
                                && (self.is_active_verb_starter(w, sym)
                                    || is_block_terminator_word(w))
                        })
                    {
                        self.advance();
                    }
                    suppress_missing_period = true;
                    if self.at_period() {
                        break;
                    }
                }
            }
            let sent_end = self.current_span();
            let had_period = self.consume_period();
            if !statements.is_empty() {
                if !had_period && !suppress_missing_period {
                    self.emit_optional_period_warning(sent_end);
                }
                out.push(Sentence {
                    statements,
                    span: sent_start.merge(sent_end),
                });
            }
        }
        Ok(())
    }

    /// Parses a single COBOL statement (returning `None` on block/scope terminators like `ELSE`, `WHEN`, `END-*`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_one_stmt(&mut self) -> Result<Option<Stmt>> {
        self.skip_separators();
        let TokenKind::Word { sym, .. } = self.peek().kind else {
            return Ok(None);
        };
        if self.is_active_block_terminator(self.kw_str(sym), sym) {
            return Ok(None);
        }
        self.tick()?;
        self.enter_depth()?;
        let res = self.parse_one_stmt_inner(sym);
        self.exit_depth();
        res.map(Some)
    }

    /// Dispatches a verified non-terminator COBOL statement verb inside [`Self::parse_one_stmt`]'s depth guard.
    ///
    /// # Arguments
    ///
    /// * `verb_sym` - Interned symbol ID of the verb at cursor.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_one_stmt_inner(
        &mut self,
        verb_sym: coblang_common::SymbolId,
    ) -> Result<Stmt> {
        let start = self.current_span();
        if let Some(simple) = self.try_parse_inline_simple_stmt(verb_sym, start) {
            return Ok(simple);
        }
        if let Some(def) = self.defined_macro_verbs.get(&verb_sym).cloned() {
            return self.expand_defined_macro_verb_stmt(&def, start);
        }
        let stmt = match self.kw_str(verb_sym) {
            "ACCEPT" => self.parse_accept_stmt(start)?,
            "ADD" => self.parse_add_stmt(start)?,
            "ALLOCATE" => self.parse_allocate_stmt(start)?,
            "ALTER" => self.parse_alter_stmt(start)?,
            "CALL" => self.parse_call_stmt(start)?,
            "CANCEL" => self.parse_cancel_stmt(start)?,
            "CLOSE" => self.parse_close_stmt(start),
            "COMPUTE" => self.parse_compute_stmt(start)?,
            "CONTINUE" => self.parse_continue_stmt(start)?,
            "DEFINE" if self.is_define_verb_enabled() => self.parse_define_macro_verb_stmt(start),
            "DELETE" => self.parse_delete_stmt(start)?,
            "DESTROY" if self.is_acu_handle_word_enabled() => self.parse_destroy_stmt(start),
            "DISABLE" | "ENABLE" => self.parse_comm_enable_disable_stmt(start)?,
            "DISPLAY" => self.parse_display_stmt(start)?,
            "DIVIDE" => self.parse_divide_stmt(start)?,
            "ENTER" if self.is_enter_verb_enabled() => self.parse_enter_stmt(start)?,
            "ENTRY" => self.parse_entry_stmt(start)?,
            "EVALUATE" => self.parse_evaluate_stmt(start)?,
            "EXAMINE" => self.parse_examine_stmt(start)?,
            "EXHIBIT" => self.parse_exhibit_stmt(start)?,
            "EXIT" => self.parse_exit_stmt(start)?,
            "FREE" => self.parse_free_stmt(start)?,
            "GENERATE" => self.parse_generate_stmt(start)?,
            "GO" => self.parse_goto_stmt(start)?,
            "GOBACK" => self.parse_goback_stmt(start)?,
            "IF" => self.parse_if_stmt(start)?,
            "INITIALIZE" => self.parse_initialize_stmt(start)?,
            "INITIATE" => self.parse_initiate_stmt(start),
            "INQUIRE" | "MODIFY" => self.parse_gui_modify_inquire_stmt(start),
            "INSPECT" => self.parse_inspect_stmt(start)?,
            "INVOKE" => self.parse_invoke_stmt(start)?,
            "JSON" => self.parse_json_stmt(start)?,
            "MERGE" => self.parse_merge_stmt(start)?,
            "MOVE" => self.parse_move_stmt(start)?,
            "MULTIPLY" => self.parse_multiply_stmt(start)?,
            "NOTE" if self.is_note_verb_enabled() => self.parse_note_stmt(start),
            "OPEN" => self.parse_open_stmt(start)?,
            "PERFORM" => self.parse_perform_stmt(start)?,
            "PURGE" => self.parse_comm_purge_stmt(start)?,
            "RAISE" => self.parse_raise_stmt(start)?,
            "READ" => self.parse_read_stmt(start)?,
            "RECEIVE" if self.starts_iso2023_mcs_receive() => self.parse_mcs_receive_stmt(start)?,
            "RECEIVE" => self.parse_comm_receive_stmt(start)?,
            "RELEASE" => self.parse_release_stmt(start)?,
            "RESUME" => self.parse_resume_stmt(start)?,
            "RETURN" => self.parse_return_stmt(start)?,
            "REWRITE" => self.parse_rewrite_stmt(start)?,
            "SEARCH" => self.parse_search_stmt(start)?,
            "SEEK" if self.is_seek_verb_enabled() => self.parse_seek_stmt(start)?,
            "SEND" if self.starts_iso2023_mcs_send() => self.parse_mcs_send_stmt(start)?,
            "SEND" => self.parse_comm_send_stmt(start)?,
            "SET" => self.parse_set_stmt(start)?,
            "SORT" => self.parse_sort_stmt(start)?,
            "START" => self.parse_start_stmt(start)?,
            "STOP" => self.parse_stop_stmt(start)?,
            "STRING" => self.parse_string_stmt(start)?,
            "SUBTRACT" => self.parse_subtract_stmt(start)?,
            "TERMINATE" => self.parse_terminate_stmt(start),
            "TRANSFORM"
                if (!self.dialect.is_strict_standard_cobol()
                    && self.dialect.base_dialect != coblang_common::Dialect::Ibm)
                    || self.dialect.explicit_reserved_words.contains("TRANSFORM") =>
            {
                self.parse_transform_stmt(start)?
            }
            "UNLOCK" => self.parse_unlock_stmt(start)?,
            "UNSTRING" => self.parse_unstring_stmt(start)?,
            "VALIDATE" => self.parse_validate_stmt(start)?,
            "WAIT" => self.parse_wait_stmt(start)?,
            "WRITE" => self.parse_write_stmt(start)?,
            "XML" => self.parse_xml_stmt(start)?,
            _ => self.recover_invalid_stmt_verb(verb_sym, start),
        };
        Ok(stmt)
    }

    /// Emits syntax diagnostics and synchronizes to the end of the current statement when
    /// `verb_sym` is not a valid statement verb in the active dialect.
    ///
    /// # Arguments
    ///
    /// * `verb_sym` - Unrecognized or disabled verb symbol at cursor.
    /// * `start` - Opening span of the statement.
    pub(super) fn recover_invalid_stmt_verb(
        &mut self,
        verb_sym: coblang_common::SymbolId,
        start: SourceSpan,
    ) -> Stmt {
        let bad_canon = self.sym_str(verb_sym).to_owned();
        if bad_canon == "TRANSFORM"
            && self.dialect.is_strict_standard_cobol()
            && !matches!(
                self.dialect.base_dialect,
                coblang_common::Dialect::Cobol85
                    | coblang_common::Dialect::Cobol2002
                    | coblang_common::Dialect::Cobol2014
            )
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(start),
                format!(
                    "TRANSFORM does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
        if (self.word_directives.unreserved_syms.contains(&verb_sym) || bad_canon == "TRANSFORM")
            && let Some(next_tok) = self.peek_non_sep_at(1).cloned()
        {
            let unexpected_lbl = match next_tok.kind {
                TokenKind::StringLit { .. }
                | TokenKind::IntegerLit(_)
                | TokenKind::DecimalLit { .. } => Some("Literal"),
                TokenKind::Word { sym: nsym, .. } if self.kw_str(nsym) != "SECTION" => {
                    Some("Identifier")
                }
                _ => None,
            };
            if let Some(kind_lbl) = unexpected_lbl {
                self.emit_syntax_error(
                    next_tok.span,
                    &format!("syntax error, unexpected {kind_lbl}, expecting SECTION or ."),
                );
                while !self.at_end_or_period()
                    && !self.current_word().is_some_and(is_block_terminator_word)
                {
                    self.advance();
                }
                return Stmt::Continue {
                    after_seconds: None,
                    span: start,
                };
            }
        }
        let bad = bad_canon;
        if matches!(bad.as_str(), "SECTION" | "PROCEDURE") {
            self.emit_syntax_error(start, &format!("syntax error, unexpected {bad}"));
        } else {
            self.emit_syntax_error(start, &format!("unknown or invalid COBOL verb `{bad}`"));
        }
        self.advance();
        if matches!(bad.as_str(), "PIC" | "PICTURE")
            && let TokenKind::PictureString(psym) = self.peek().kind
            && self.interner.resolve_original(psym).is_ok_and(|s| {
                s.starts_with('(') || s.as_bytes().first().is_some_and(u8::is_ascii_control)
            })
        {
            let p_sp = self.current_span();
            if self
                .interner
                .resolve_original(psym)
                .is_ok_and(|s| s.as_bytes().first().is_some_and(u8::is_ascii_control))
            {
                self.emit_syntax_error(p_sp, "'P' is not defined");
            }
            self.emit_syntax_error(
                p_sp,
                "PICTURE string must contain at least one valid symbol",
            );
            self.emit_syntax_error(p_sp, "invalid repetition count in PICTURE string");
        }
        while !self.at_end_or_period() && !self.current_word().is_some_and(is_block_terminator_word)
        {
            self.advance();
        }
        Stmt::Continue {
            after_seconds: None,
            span: start,
        }
    }

    /// Parses one-keyword / directive statements (`COMMIT`, `ROLLBACK`, `NEXT SENTENCE`, `READY/RESET TRACE`, `SUPPRESS`, `EJECT`/`SKIP*`/`TITLE`).
    ///
    /// # Arguments
    ///
    /// * `verb_sym` - Interned leading verb symbol.
    /// * `start` - Opening span of the statement.
    pub(super) fn try_parse_inline_simple_stmt(
        &mut self,
        verb_sym: coblang_common::SymbolId,
        start: SourceSpan,
    ) -> Option<Stmt> {
        match self.kw_str(verb_sym) {
            "COMMIT" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::TransactionStatement,
                    "COMMIT",
                    start,
                );
                self.advance();
                Some(Stmt::Commit { span: start })
            }
            "ROLLBACK" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::TransactionStatement,
                    "ROLLBACK",
                    start,
                );
                self.advance();
                Some(Stmt::Rollback { span: start })
            }
            "NEXT" => {
                self.advance();
                let _ignored = self.consume_word("SENTENCE");
                self.diagnose_next_sentence(start);
                Some(Stmt::NextSentence {
                    span: start.merge(self.current_span()),
                })
            }
            "READY" | "RESET" => {
                if !self.peek_word_at(1, "TRACE") {
                    return None;
                }
                let verb_kw = self.kw_str(verb_sym).to_owned();
                if self.dialect.is_strict_standard_cobol()
                    && !self.dialect.explicit_reserved_words.contains("TRACE")
                {
                    self.sink.emit(coblang_diag::Diagnostic::error(
                        coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                        Some(start),
                        format!(
                            "{verb_kw} TRACE does not conform to {}",
                            self.dialect.base_dialect.display_label()
                        ),
                    ));
                }
                self.advance();
                let trace_span = self.current_span();
                self.advance();
                Some(Stmt::Continue {
                    after_seconds: None,
                    span: start.merge(trace_span),
                })
            }
            "SUPPRESS" => {
                self.advance();
                let _ignored = self.consume_word("PRINTING");
                Some(Stmt::Suppress { span: start })
            }
            "EJECT" | "SKIP1" | "SKIP2" | "SKIP3" => {
                self.advance();
                Some(Stmt::Continue {
                    after_seconds: None,
                    span: start,
                })
            }
            "TITLE" if !self.declared_data_names.contains(&verb_sym) => {
                self.advance();
                if matches!(self.peek().kind, TokenKind::StringLit { .. }) {
                    self.advance();
                }
                Some(Stmt::Continue {
                    after_seconds: None,
                    span: start.merge(self.current_span()),
                })
            }
            _ => None,
        }
    }

    /// Parses an imperative or nested-conditional statement sequence up to period, `END-*`, `ELSE`, `WHEN`, or handler keywords.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Additional contextual stop keywords (e.g. `&["ELSE", "END-IF"]`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_stmt_block(&mut self, stop_words: &[&str]) -> Result<Vec<Stmt>> {
        let mut stmts = Vec::new();
        while !self.at_period() && !self.at_sentence_boundary() {
            if let Some(cw) = self.current_word()
                && (stop_words.contains(&cw) || self.starts_compound_handler())
            {
                break;
            }
            if let Some(s) = self.parse_one_stmt()? {
                stmts.push(s);
            } else {
                break;
            }
        }
        Ok(stmts)
    }

    /// Checks for multi-word handler boundaries (`NOT ON SIZE ERROR`, `ON EXCEPTION`, `AT END`, `INVALID KEY`).
    #[must_use]
    pub(super) fn starts_compound_handler(&self) -> bool {
        if self.at_word("NOT") {
            let next = self.peek_word_str_at(1);
            let third = self.peek_word_str_at(2);
            return matches!(
                (next, third),
                (
                    Some(
                        "SIZE"
                            | "EXCEPTION"
                            | "OVERFLOW"
                            | "INVALID"
                            | "AT"
                            | "END"
                            | "END-OF-PAGE"
                            | "EOP"
                    ),
                    _
                ) | (Some("ON"), Some("SIZE" | "EXCEPTION" | "OVERFLOW"))
            );
        }
        (self.at_word("ON")
            && matches!(
                self.peek_word_str_at(1),
                Some("SIZE" | "EXCEPTION" | "OVERFLOW")
            ))
            || self.at_word_pair("INVALID", "KEY")
            || self.at_word_pair("SIZE", "ERROR")
            || self.at_word_pair("NO", "DATA")
            || self.at_word_pair("WITH", "DATA")
            || (self.at_word("AT")
                && matches!(
                    self.peek_word_str_at(1),
                    Some("END" | "END-OF-PAGE" | "EOP")
                ))
    }

    /// Parses `ACCEPT target [FROM ...] [ON EXCEPTION ...] [END-ACCEPT]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ACCEPT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_accept_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.parse_accept_stmt_m19(start)
    }

    /// Parses `ADD [CORR] a ... [TO b ...] [GIVING c ...] [ON SIZE ERROR ...] [END-ADD]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ADD` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_add_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mode = if self.consume_any_word(&["CORRESPONDING", "CORR"]) {
            CorrespondingMode::Corresponding
        } else if self.consume_word("TABLE") {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(start),
                String::from("ADD TABLE is not implemented"),
            ));
            CorrespondingMode::Table
        } else {
            CorrespondingMode::Standard
        };
        let mut operands = Vec::new();
        while !self.at_end_or_period() && !matches!(self.current_word(), Some("TO" | "GIVING")) {
            operands.push(self.parse_expr()?);
        }
        let mut to_giving_mid = None;
        let mut to_targets = Vec::new();
        if self.consume_word("TO") {
            if self.lookahead_has_giving_before_end() {
                to_giving_mid = Some(self.parse_expr()?);
            } else {
                to_targets = self.parse_rounded_targets(&["GIVING", "SIZE", "END-ADD"])?;
            }
        }
        let giving_targets = if self.consume_word("GIVING") {
            self.parse_rounded_targets(&["SIZE", "END-ADD"])?
        } else {
            Vec::new()
        };
        let size_error = self.parse_size_error_handlers("END-ADD")?;
        let _ignored = self.consume_scope_terminator("END-ADD");
        if let Some((h_sym, h_sp)) = self
            .first_handle_in_exprs(&operands)
            .or_else(|| self.first_handle_in_rounded_targets(&to_targets))
            .or_else(|| {
                to_giving_mid
                    .as_ref()
                    .and_then(|e| self.first_handle_in_expr(e))
            })
            .or_else(|| self.first_handle_in_rounded_targets(&giving_targets))
        {
            self.emit_handle_not_allowed(h_sym, h_sp);
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        Ok(Stmt::Add {
            mode,
            operands,
            to_giving_mid,
            to_targets,
            giving_targets,
            size_error,
            span: start.merge(self.current_span()),
        })
    }
}
