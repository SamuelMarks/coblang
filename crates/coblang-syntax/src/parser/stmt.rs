//! `PROCEDURE DIVISION`, `DECLARATIVES`, section/paragraph, and 47-verb statement parser.

#![deny(clippy::indexing_slicing)]

use coblang_common::{Result, SourceSpan};
use coblang_pp::MarginZone;

use crate::ast::data_div::{GlobalVisibility, KeyOrder};
use crate::ast::proc_div::{
    AllocateInitClause, AllocateTargetUnit, BoundSide, CloseDispositionSpec, CorrespondingMode,
    DeclarativeSection, DeleteKind, DivideOrientation, DuplicateMatchMode, EvaluateObject,
    EvaluateSubject, EvaluateWhenBranch, EventHandlers, ExhibitChangedMode, ExhibitNamedMode,
    ExitKind, Expr, FileRetryPhrase, InitializeFillerMode, InitializeValueMode, InspectBound,
    InspectOperation, InspectQualifier, JsonBoolClause, JsonDetailPresence, LocaleDefaultKind,
    LocaleSourceAst, MarkupNameClause, MarkupNameTarget, MarkupSuppressClause, MarkupSuppressCond,
    MarkupSuppressGenericKind, MarkupSuppressNodeKind, MarkupSuppressSubject, NegationMode,
    OpenMode, OpenOptionSpec, Paragraph, ParamOptionality, PassingMode, PerformControl,
    PerformTestPosition, PerformVaryingClause, ProcedureDivision, ProcedureHeader,
    ProcedureSection, QualifiedName, ReadDirection, ReadLockSpec, RewriteLockSpec, RoundedTarget,
    RoundingSpec, SearchMode, Sentence, SetAction, SizeErrorHandlers, StartPositionSpec,
    StepDirection, Stmt, StopKind, StringSourceGroup, TruthValue, UnstringDelimiter,
    UnstringTarget, UseClause, UsingParam, WriteHandlerKind, WriteTargetMode, XmlAttrPresence,
    XmlDeclPresence, XmlNationalReturn, XmlNodeTypeClause, XmlTypeClause, XmlValidatingTargetKind,
};
use crate::ast::proc_div::{DataRef, DataRefModifier};
use crate::parser::Parser;
use crate::token::TokenKind;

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
    fn starts_proc_division_body_without_header(&self) -> bool {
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
    fn parse_procedure_header(&mut self) -> ProcedureHeader {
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
    fn parse_raising_clause_targets(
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
    fn at_with_linkage_start(&self) -> bool {
        self.at_word("WITH") && self.peek_word_at(2, "LINKAGE")
    }

    /// Parses formal `[BY REFERENCE|VALUE|CONTENT] [OPTIONAL] name ...` parameter list.
    fn parse_formal_using_list(&mut self) -> Vec<UsingParam> {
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
    fn at_end_declaratives(&self) -> bool {
        self.at_word_pair("END", "DECLARATIVES")
    }

    /// Parses `DECLARATIVES. ... END DECLARATIVES.`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_declaratives(&mut self) -> Result<Vec<DeclarativeSection>> {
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
    fn parse_use_clause(&mut self) -> Result<UseClause> {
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
    fn parse_procedure_section(&mut self) -> Result<ProcedureSection> {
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
    fn parse_section_segment_priority(&mut self, scope: SectionScope) -> Option<u8> {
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
    fn diagnose_section_segment_priority(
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
    fn parse_paragraph(&mut self) -> Result<Paragraph> {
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
    fn parse_sentences_until_header(&mut self, out: &mut Vec<Sentence>) -> Result<()> {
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
    fn parse_one_stmt_inner(&mut self, verb_sym: coblang_common::SymbolId) -> Result<Stmt> {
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
    fn recover_invalid_stmt_verb(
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
    fn try_parse_inline_simple_stmt(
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
    fn starts_compound_handler(&self) -> bool {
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
    fn parse_accept_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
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
    fn parse_add_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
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

    /// Parses `ALLOCATE {expr CHARACTERS | item} [INITIALIZED [TO expr]] [RETURNING ptr]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ALLOCATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_allocate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::AllocateStatement,
            "ALLOCATE",
            start,
        );
        self.advance();
        let target = self.parse_expr()?;
        let unit = if self.consume_word("CHARACTERS") {
            AllocateTargetUnit::ExplicitCharacters
        } else {
            AllocateTargetUnit::BasedOrDefault
        };
        let mut initialized = AllocateInitClause::Uninitialized;
        let mut returning = None;
        while !self.at_clause_boundary(&["END-ALLOCATE"]) {
            if self.consume_word("INITIALIZED") {
                initialized = if self.consume_word("TO") {
                    AllocateInitClause::InitializedTo(self.parse_expr()?)
                } else {
                    AllocateInitClause::InitializedDefault
                };
            } else if self.consume_word("LOC") {
                let _ignored = self.consume_word("IS");
                let _ignored = self.parse_expr()?;
            } else if self.consume_word("RETURNING") {
                returning = Some(self.parse_data_ref()?);
            } else {
                break;
            }
        }
        let _ignored = self.consume_word("END-ALLOCATE");
        Ok(Stmt::Allocate {
            target,
            unit,
            initialized,
            returning,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `ALTER p1 TO [PROCEED TO] p2 ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ALTER` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_alter_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut pairs = Vec::new();
        while !self.at_clause_boundary(&[]) {
            let p1 = self.parse_qualified_name()?;
            let _ignored = self.consume_word("TO");
            let _ignored = self.consume_word("PROCEED");
            let _ignored = self.consume_word("TO");
            let p2 = self.parse_qualified_name()?;
            pairs.push((p1, p2));
        }
        Ok(Stmt::Alter {
            pairs,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `CALL callee [USING ...] [RETURNING ...] [ON EXCEPTION/OVERFLOW ...] [END-CALL]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CALL` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_call_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        use crate::parser::stmt_diag::ConvSite;

        self.check_era_feature(coblang_diag::FeatureRuleKey::CallStatement, "CALL", start);
        self.advance();
        if self.at_word_pair("IN", "THREAD")
            || (self.is_acu_thread_enabled() && self.at_word("THREAD"))
        {
            return self.parse_call_thread_stmt(start);
        }
        let _ignored = self.consume_word("PROTOTYPE");
        let mut async_target = self.try_parse_async_clause(&[])?;
        let leading = self.try_eat_leading_call_convention(ConvSite::CallStmt);
        let callee = self.parse_expr()?;
        if async_target.is_none() {
            async_target = self.try_parse_async_clause(&[
                "USING",
                "RETURNING",
                "GIVING",
                "ON",
                "EXCEPTION",
                "OVERFLOW",
                "NOT",
                "END-CALL",
            ])?;
        }
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::CallStmt, leading);
        let args = self.parse_call_using_args()?;
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::CallStmt, leading);
        if async_target.is_none() {
            async_target = self.try_parse_async_clause(&[
                "RETURNING",
                "GIVING",
                "ON",
                "EXCEPTION",
                "OVERFLOW",
                "NOT",
                "END-CALL",
            ])?;
        }
        let returning = if self.consume_any_word(&["RETURNING", "GIVING"]) {
            if self.consume_any_word(&["OMITTED", "NOTHING"]) {
                crate::ast::proc_div::CallReturning::Omitted
            } else {
                crate::ast::proc_div::CallReturning::Target(self.parse_data_ref()?)
            }
        } else {
            crate::ast::proc_div::CallReturning::Implicit
        };
        if async_target.is_none() {
            async_target =
                self.try_parse_async_clause(&["ON", "EXCEPTION", "OVERFLOW", "NOT", "END-CALL"])?;
        }
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::CallStmt, leading);
        self.skip_separators();
        let handlers = self.parse_call_handlers()?;
        if !handlers.on_event.is_empty() {
            self.emit_call_static_on_exception_warning(leading, start);
        }
        let _ignored = self.consume_scope_terminator("END-CALL");
        let span = start.merge(self.current_span());
        if let Some(target) = async_target {
            return Ok(Self::build_async_call_stmt(crate::ast::AsyncCallStmtAst {
                callee,
                args,
                returning,
                target,
                handlers,
                span,
            }));
        }
        Ok(Stmt::Call {
            callee,
            args,
            returning,
            handlers,
            span,
        })
    }

    /// Parses the optional `USING ...` argument list of a `CALL` statement.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_call_using_args(&mut self) -> Result<Vec<crate::ast::proc_div::CallArg>> {
        let mut args = Vec::new();
        if !self.consume_word("USING") {
            return Ok(args);
        }
        let mut sticky_mode = PassingMode::ByReference;
        let mut seen_by_ref = std::collections::BTreeSet::new();
        while !self.at_call_arg_boundary(&[
            "ASYNC",
            "RETURNING",
            "GIVING",
            "ON",
            "EXCEPTION",
            "OVERFLOW",
            "NOT",
            "END-CALL",
        ]) && !self.at_with_linkage_start()
        {
            let arg = self.parse_single_call_arg(sticky_mode)?;
            if let crate::ast::proc_div::CallArg::Value { mode, expr } = &arg {
                sticky_mode = *mode;
                if *mode == PassingMode::ByReference
                    && let Expr::Data(dref) = expr
                    && dref.modifier == DataRefModifier::Plain
                    && dref.subscripts.is_empty()
                    && dref.refmod.is_none()
                    && dref.name.qualifiers.is_empty()
                    && !seen_by_ref.insert(dref.name.base)
                {
                    let orig = self
                        .interner
                        .resolve_original(dref.name.base)
                        .unwrap_or("")
                        .to_owned();
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Others,
                        Some(dref.span),
                        format!("duplicate USING BY REFERENCE item '{orig}'"),
                    ));
                }
            }
            args.push(arg);
        }
        Ok(args)
    }

    /// Emits `STATIC CALL` vs `ON EXCEPTION` conflict warnings on `CALL` statements.
    ///
    /// # Arguments
    ///
    /// * `leading` - Parsed leading `STATIC`/`DYNAMIC` call convention on `CALL`.
    /// * `start` - Opening span of the `CALL` statement.
    fn emit_call_static_on_exception_warning(
        &mut self,
        leading: crate::parser::stmt_diag::LeadingConvPresence,
        start: SourceSpan,
    ) {
        if leading == crate::parser::stmt_diag::LeadingConvPresence::Static {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Others,
                Some(start),
                String::from("ON EXCEPTION ignored because of STATIC CALL"),
            ));
        } else if leading == crate::parser::stmt_diag::LeadingConvPresence::Absent
            && self
                .word_directives
                .call_conv_directives
                .iter()
                .rev()
                .find(|(off, _)| *off <= start.start.as_u32())
                .is_some_and(|(_, k)| {
                    *k == crate::parser::word_directives::CallConvDirectiveKind::Static
                })
        {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Others,
                Some(start),
                String::from("STATIC CALL convention ignored because of ON EXCEPTION"),
            ));
        }
    }

    /// Parses `CANCEL target ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CANCEL` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_cancel_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            targets.push(self.parse_expr()?);
        }
        Ok(Stmt::Cancel {
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `CLOSE file [WITH LOCK | REEL | UNIT ...] ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CLOSE` verb.
    fn parse_close_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        if self.consume_word("WINDOW") {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(start),
                String::from("GRAPHICAL WINDOW is not implemented"),
            ));
            while !self.at_clause_boundary(&[]) {
                self.advance();
            }
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        }
        let mut files = Vec::new();
        let mut dispositions = Vec::new();
        while !self.at_clause_boundary(&[]) {
            let Some((f, _, _)) = self.eat_word() else {
                break;
            };
            let mut disp = CloseDispositionSpec::Standard;
            loop {
                if self.consume_any_word(&["REEL", "UNIT"]) {
                    let _ignored = self.consume_word("FOR");
                    disp = if self.consume_word("REMOVAL") {
                        CloseDispositionSpec::ReelUnitForRemoval
                    } else {
                        CloseDispositionSpec::ReelUnit
                    };
                } else if self.consume_word("FOR") {
                    if self.consume_word("REMOVAL") {
                        disp = CloseDispositionSpec::ReelUnitForRemoval;
                    }
                } else if self.consume_word("WITH") {
                    if self.consume_word("LOCK") {
                        disp = CloseDispositionSpec::WithLock;
                    } else if self.consume_word_pair("NO", "REWIND") || self.consume_word("NO") {
                        let _ignored = self.consume_word("REWIND");
                        disp = CloseDispositionSpec::WithNoRewind;
                    }
                } else if self.consume_word_pair("NO", "REWIND") {
                    disp = CloseDispositionSpec::WithNoRewind;
                } else if self.consume_word("LOCK") {
                    disp = CloseDispositionSpec::WithLock;
                } else {
                    break;
                }
            }
            files.push(f);
            dispositions.push(disp);
        }
        Stmt::Close {
            files,
            dispositions,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `COMPUTE dst [ROUNDED] ... = expr [ON SIZE ERROR ...] [END-COMPUTE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `COMPUTE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_compute_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut targets = Vec::new();
        while !self.at_end_or_period()
            && self.peek().kind != TokenKind::Eq
            && !self.at_word("EQUAL")
            && !self.at_compute_codasyl_assign_op()
        {
            targets.push(self.parse_single_rounded_target()?);
        }
        if self.peek().kind == TokenKind::Eq || self.consume_word("EQUAL") {
            let _ignored = self.consume_word("TO");
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            }
        } else if self.at_compute_codasyl_assign_op() {
            let op_sp = self.current_span();
            let op_kw = self.current_word().unwrap_or("EQUALS");
            if self.dialect.is_strict_standard_cobol()
                && !matches!(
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
                    Some(op_sp),
                    format!(
                        "`COMPUTE ... {op_kw}` does not conform to {}",
                        self.dialect.base_dialect.display_label()
                    ),
                ));
            }
            self.advance();
        } else {
            self.emit_syntax_error(self.current_span(), "expected `=` in COMPUTE statement");
        }
        let expr = self.parse_expr()?;
        let size_error = self.parse_size_error_handlers("END-COMPUTE")?;
        let _ignored = self.consume_scope_terminator("END-COMPUTE");
        if let Some((h_sym, h_sp)) = self
            .first_handle_in_rounded_targets(&targets)
            .or_else(|| self.first_handle_in_expr(&expr))
        {
            self.emit_handle_not_allowed(h_sym, h_sp);
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        Ok(Stmt::Compute {
            targets,
            expr,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `CONTINUE [AFTER expr [SECONDS]]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CONTINUE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_continue_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let after_sp = self.current_span();
        let after_seconds = if self.consume_word("AFTER") {
            let e = self.parse_expr()?;
            let _ignored = self.consume_any_word(&["SECONDS", "SECOND"]);
            let non_conform = self.dialect.base_dialect == coblang_common::Dialect::Cobol2014
                || self
                    .dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::ContinueAfter)
                    .copied()
                    == Some(coblang_diag::FeatureDisposition::Unconformable);
            if non_conform && !self.is_explicitly_relaxed() {
                let lbl = self.dialect.base_dialect.display_label();
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                    Some(after_sp),
                    format!("AFTER phrase in CONTINUE statement does not conform to {lbl}"),
                ));
                None
            } else {
                Some(e)
            }
        } else {
            None
        };
        Ok(Stmt::Continue {
            after_seconds,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses ACUCOBOL `DESTROY handle ...`, emitting an `Unfinished` graphical control warning.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DESTROY` verb.
    fn parse_destroy_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("GRAPHICAL CONTROL is not implemented"),
        ));
        while !self.at_clause_boundary(&[]) {
            self.advance();
        }
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses ACUCOBOL `MODIFY` or `INQUIRE` graphical control property statements.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `MODIFY` or `INQUIRE`.
    fn parse_gui_modify_inquire_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        while !self.at_clause_boundary(&["END-MODIFY", "END-INQUIRE"]) {
            self.advance();
        }
        let _ignored = self.consume_any_word(&["END-MODIFY", "END-INQUIRE"]);
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `DELETE file [RECORD] [INVALID KEY ...] [END-DELETE]` or `DELETE FILE file ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DELETE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_delete_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol74("DELETE statement", start);
        self.advance();
        let kind = if self.consume_word("FILE") {
            DeleteKind::PhysicalFile
        } else {
            DeleteKind::Record
        };
        let mut files = Vec::new();
        if kind == DeleteKind::PhysicalFile {
            while !self.at_clause_boundary(&["INVALID", "ON", "EXCEPTION", "NOT", "END-DELETE"])
                && let Some((f, _, _)) = self.eat_word()
            {
                files.push(f);
            }
        } else if let Some((f, _, _)) = self.eat_word() {
            files.push(f);
            let _ignored = self.consume_word("RECORD");
            while !self.at_clause_boundary(&["INVALID", "ON", "EXCEPTION", "NOT", "END-DELETE"]) {
                if self.consume_word("RETRY") {
                    let _ignored = self.parse_retry_phrase(&[
                        "WITH",
                        "NO",
                        "LOCK",
                        "INVALID",
                        "ON",
                        "EXCEPTION",
                        "NOT",
                        "END-DELETE",
                    ])?;
                } else if self.consume_any_word(&["WITH", "NO", "LOCK"]) {
                    // Consume optional DELETE lock modifiers.
                } else {
                    break;
                }
            }
        }
        let handlers = self.parse_invalid_key_or_exception_handlers("END-DELETE")?;
        let _ignored = self.consume_scope_terminator("END-DELETE");
        Ok(Stmt::Delete {
            files,
            kind,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `DISPLAY expr ... [UPON dev] [WITH NO ADVANCING] [ON EXCEPTION ...] [END-DISPLAY]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DISPLAY` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_display_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.parse_display_stmt_m19(start)
    }

    /// Parses `DIVIDE a {INTO | BY} b [GIVING ...] [REMAINDER ...] [ON SIZE ERROR ...] [END-DIVIDE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DIVIDE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_divide_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let lhs = self.parse_expr()?;
        let orientation = if self.consume_word("BY") {
            DivideOrientation::By
        } else {
            let _ignored = self.consume_word("INTO");
            DivideOrientation::Into
        };
        let mut rhs = None;
        let mut into_targets = Vec::new();
        if orientation == DivideOrientation::By || self.lookahead_has_giving_before_end() {
            rhs = Some(self.parse_expr()?);
        } else {
            into_targets =
                self.parse_rounded_targets(&["GIVING", "REMAINDER", "SIZE", "END-DIVIDE"])?;
        }
        let giving_targets = if self.consume_word("GIVING") {
            self.parse_rounded_targets(&["REMAINDER", "SIZE", "END-DIVIDE"])?
        } else {
            Vec::new()
        };
        let remainder = if self.consume_word("REMAINDER") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let size_error = self.parse_size_error_handlers("END-DIVIDE")?;
        let _ignored = self.consume_scope_terminator("END-DIVIDE");
        Ok(Stmt::Divide {
            orientation,
            lhs,
            rhs,
            into_targets,
            giving_targets,
            remainder,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Emits the dialect diagnostic for `ENTRY FOR GO TO` and `GO TO ENTRY` (`goto-entry`).
    ///
    /// # Arguments
    ///
    /// * `span` - Diagnostic anchor [`SourceSpan`].
    fn emit_goto_entry_dialect_diag(&mut self, span: SourceSpan) {
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::GotoEntry)
            .or_else(|| {
                self.dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::EntryForGoto)
            })
            .copied()
            .unwrap_or_else(|| match self.dialect.base_dialect {
                coblang_common::Dialect::Gnu | coblang_common::Dialect::Default => {
                    coblang_diag::FeatureDisposition::Warning
                }
                _ if !self.is_explicitly_relaxed() => {
                    coblang_diag::FeatureDisposition::Unconformable
                }
                _ => coblang_diag::FeatureDisposition::Warning,
            });
        match disp {
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Archaic
            | coblang_diag::FeatureDisposition::Obsolete => {
                if !self
                    .dialect
                    .driver_flags
                    .contains(coblang_diag::DriverDialectFlag::SuppressDialectWarnings)
                {
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Others,
                        Some(span),
                        String::from("ENTRY FOR GO TO used"),
                    ));
                }
            }
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable => {
                let lbl = self.dialect.base_dialect.display_label();
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                    Some(span),
                    format!("ENTRY FOR GO TO does not conform to {lbl}"),
                ));
            }
        }
    }

    /// Parses `ENTRY [conv] "name" [USING ...] [WITH ... LINKAGE]` or `ENTRY FOR GO [TO] name`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ENTRY` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_entry_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        use crate::parser::stmt_diag::ConvSite;

        self.advance();
        if self.at_word("FOR") && self.peek_word_at(1, "GO") {
            self.advance();
            self.advance();
            let _ignored = self.consume_word("TO");
            let (entry_name, _) = if let Some(p) = self.eat_any_word_or_string_sym() {
                p
            } else {
                (self.interner.intern("__MISSING_ENTRY")?, start)
            };
            self.emit_goto_entry_dialect_diag(start);
            return Ok(Stmt::EntryForGoTo {
                entry_name,
                span: start.merge(self.current_span()),
            });
        }
        self.check_era_feature(coblang_diag::FeatureRuleKey::EntryStatement, "ENTRY", start);
        let leading = self.try_eat_leading_call_convention(ConvSite::EntryStmt);
        let (entry_name, _) = if let Some(p) = self.eat_any_word_or_string_sym() {
            p
        } else {
            (self.interner.intern("__MISSING_ENTRY")?, start)
        };
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::EntryStmt, leading);
        let using_params = if self.consume_word("USING") {
            self.parse_formal_using_list()
        } else {
            Vec::new()
        };
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::EntryStmt, leading);
        if self.consume_any_word(&["RETURNING", "GIVING"])
            && !self.consume_any_word(&["OMITTED", "NOTHING"])
        {
            let _ignored = self.eat_word();
        }
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::EntryStmt, leading);
        Ok(Stmt::Entry {
            entry_name,
            using_params,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `EVALUATE subject [ALSO ...] WHEN ... [WHEN OTHER ...] [END-EVALUATE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `EVALUATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_evaluate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::EvaluateStatement,
            "EVALUATE",
            start,
        );
        self.advance();
        let mut subjects = vec![self.parse_evaluate_subject()?];
        while self.consume_word("ALSO") {
            subjects.push(self.parse_evaluate_subject()?);
        }

        let mut branches = Vec::new();
        let mut when_other = Vec::new();

        while self.at_word("WHEN") {
            if self.peek_word_at(1, "OTHER") {
                let when_other_span = self.current_span();
                self.advance();
                self.advance();
                when_other = self.parse_stmt_block(&["END-EVALUATE"])?;
                if when_other.is_empty() {
                    self.emit_configured_missing_statement(when_other_span, "WHEN OTHER");
                }
                break;
            }
            let diag_idx_before_when = self.sink.diagnostics().len();
            let mut last_when_span = self.current_span();
            let mut alternatives = Vec::new();
            while self.at_word("WHEN") && !self.peek_word_at(1, "OTHER") {
                last_when_span = self.current_span();
                self.advance();
                let mut col_idx = 0_usize;
                let mut tuple = vec![self.parse_evaluate_object(subjects.get(col_idx))?];
                while self.consume_word("ALSO") {
                    col_idx += 1;
                    tuple.push(self.parse_evaluate_object(subjects.get(col_idx))?);
                }
                let mut had_multi_or_err = false;
                if subjects.len() == 1 {
                    while self.consume_word("OR") {
                        let extra = self.parse_evaluate_object(subjects.first())?;
                        alternatives.push(vec![extra]);
                    }
                } else {
                    while self.at_word("OR") {
                        let or_span = self.current_span();
                        self.advance();
                        if !had_multi_or_err {
                            self.emit_syntax_error(or_span, "invalid conditional expression");
                            had_multi_or_err = true;
                        }
                        let _ignored = self.parse_evaluate_object(subjects.first())?;
                    }
                }
                if !had_multi_or_err && tuple.len() != subjects.len() {
                    self.emit_syntax_error(last_when_span, "wrong number of WHEN parameters");
                }
                alternatives.push(tuple);
                if self.at_word("ELSE") {
                    self.emit_syntax_error(self.current_span(), "syntax error, unexpected ELSE");
                    self.advance();
                    if let Some((_, id_sp, _)) = self.eat_word() {
                        self.emit_syntax_error(id_sp, "syntax error, unexpected Identifier");
                    }
                }
            }
            let when_had_syntax_err = self
                .sink
                .diagnostics()
                .get(diag_idx_before_when..)
                .is_some_and(|slice| slice.iter().any(|d| d.message.starts_with("syntax error")));
            let body = self.parse_stmt_block(&["WHEN", "END-EVALUATE"])?;
            if when_had_syntax_err {
                self.emit_syntax_error(last_when_span, "WHEN without imperative statement");
            } else if body.is_empty() {
                if self.at_word("WHEN") {
                    if self.is_explicitly_relaxed() {
                        self.sink.emit(coblang_diag::Diagnostic::warning(
                            coblang_diag::DiagnosticCode::W0006GeneralWarning,
                            coblang_diag::WarningGroup::Others,
                            Some(last_when_span),
                            String::from("fall-through to WHEN OTHER"),
                        ));
                    } else {
                        self.emit_syntax_error(
                            last_when_span,
                            "fall-through to WHEN OTHER is not allowed",
                        );
                    }
                } else {
                    self.emit_missing_when_statement(self.current_span());
                }
            }
            branches.push(EvaluateWhenBranch { alternatives, body });
        }

        let _ignored = self.consume_scope_terminator("END-EVALUATE");
        Ok(Stmt::Evaluate {
            subjects,
            branches,
            when_other,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses one `EVALUATE` selection subject (`TRUE`, `FALSE`, condition, or value expression).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_evaluate_subject(&mut self) -> Result<EvaluateSubject> {
        if self.at_word("TRUE") || self.at_word("FALSE") || self.subject_is_boolean_condition() {
            Ok(EvaluateSubject::Condition(self.parse_condition()?))
        } else {
            Ok(EvaluateSubject::Expr(self.parse_expr()?))
        }
    }

    /// Parses one `WHEN` selection object (`ANY`, `TRUE`/`FALSE`, partial predicate, `[NOT] low [THRU high]`, or condition).
    ///
    /// # Arguments
    ///
    /// * `subj_opt` - Corresponding `EVALUATE` column subject, if present.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_evaluate_object(
        &mut self,
        subj_opt: Option<&EvaluateSubject>,
    ) -> Result<EvaluateObject> {
        if self.consume_word("ANY") {
            return Ok(EvaluateObject::Any);
        }
        if self.at_word("TRUE") || self.at_word("FALSE") {
            return Ok(EvaluateObject::Condition(self.parse_condition()?));
        }
        if let Some(EvaluateSubject::Expr(subj_expr)) = subj_opt
            && self.starts_eval_post_subject_predicate()
        {
            let start = self.current_span();
            let cond = self.parse_post_subject_condition(subj_expr.clone(), start)?;
            return Ok(EvaluateObject::Condition(cond));
        }
        let saved = self.pos;
        let negated = if self.consume_word("NOT") {
            NegationMode::Negated
        } else {
            NegationMode::Positive
        };
        if self.when_object_is_boolean_condition(subj_opt) {
            self.pos = saved;
            return Ok(EvaluateObject::Condition(self.parse_condition()?));
        }
        let low = self.parse_expr()?;
        let high = if self.consume_any_word(&["THRU", "THROUGH"]) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(EvaluateObject::Range { negated, low, high })
    }

    /// Returns `true` when `WHEN` starts a partial sign, class, or relational predicate (`WHEN NEGATIVE`, `WHEN = "A"`, `WHEN < 32`, `WHEN IS ZERO`).
    #[must_use]
    fn starts_eval_post_subject_predicate(&self) -> bool {
        let mut idx = self.pos;
        let had_is = if matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Word { sym, .. }) if self.sym_str(*sym) == "IS"
        ) {
            idx += 1;
            true
        } else {
            false
        };
        if matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Word { sym, .. }) if self.sym_str(*sym) == "NOT"
        ) {
            idx += 1;
        }
        let Some(tok) = self.tokens.get(idx) else {
            return false;
        };
        match tok.kind {
            TokenKind::Eq
            | TokenKind::Ne
            | TokenKind::Lt
            | TokenKind::Le
            | TokenKind::Gt
            | TokenKind::Ge => true,
            TokenKind::Word { sym, .. } => {
                let w = self.sym_str(sym);
                matches!(
                    w,
                    "POSITIVE"
                        | "NEGATIVE"
                        | "NUMERIC"
                        | "ALPHABETIC"
                        | "ALPHABETIC-LOWER"
                        | "ALPHABETIC-UPPER"
                        | "EQUAL"
                        | "EQUALS"
                        | "GREATER"
                        | "LESS"
                ) || (had_is && matches!(w, "ZERO" | "ZEROS" | "ZEROES"))
            }
            _ => false,
        }
    }

    /// Checks whether a `WHEN` object should be parsed as a full boolean [`crate::ast::Condition`]
    /// rather than a value/range operand, accounting for compound `WHEN val1 OR val2` under `EVALUATE expr`.
    ///
    /// # Arguments
    ///
    /// * `subj_opt` - Corresponding selection subject, if any.
    #[must_use]
    fn when_object_is_boolean_condition(&self, subj_opt: Option<&EvaluateSubject>) -> bool {
        if matches!(subj_opt, Some(EvaluateSubject::Condition(_))) {
            if matches!(self.peek().kind, TokenKind::IntegerLit(_)) {
                let next_is_range_or_body = self.peek_word_str_at(1).is_some_and(|w| {
                    matches!(w, "THRU" | "THROUGH" | "ALSO" | "WHEN" | "END-EVALUATE")
                        || is_verb_starter(Some(w))
                });
                if next_is_range_or_body {
                    return false;
                }
            }
            return true;
        }
        if !matches!(subj_opt, Some(EvaluateSubject::Expr(_))) {
            return self.subject_is_boolean_condition();
        }
        let mut idx = self.pos;
        let mut depth = 0_u32;
        while let Some(tok) = self.tokens.get(idx) {
            match tok.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Eq
                | TokenKind::Ne
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge => {
                    if depth == 0 {
                        return true;
                    }
                }
                TokenKind::Word { sym, .. } if depth == 0 => {
                    let w = self.sym_str(sym);
                    if matches!(w, "OR" | "AND" | "ALSO" | "WHEN" | "END-EVALUATE")
                        || is_verb_starter(Some(w))
                    {
                        return false;
                    }
                    if matches!(
                        w,
                        "EQUAL" | "EQUALS" | "GREATER" | "LESS" | "NUMERIC" | "ALPHABETIC"
                    ) {
                        return true;
                    }
                }
                TokenKind::Period => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Checks whether upcoming tokens before `ALSO`/`WHEN`/`END-EVALUATE` contain relational/boolean operators.
    #[must_use]
    fn subject_is_boolean_condition(&self) -> bool {
        let mut idx = self.pos;
        let mut depth = 0_u32;
        while let Some(tok) = self.tokens.get(idx) {
            match tok.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Eq
                | TokenKind::Ne
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge => {
                    if depth == 0 {
                        return true;
                    }
                }
                TokenKind::Word { sym, .. } if depth == 0 => {
                    let w = self.sym_str(sym);
                    if matches!(w, "ALSO" | "WHEN" | "END-EVALUATE") || is_verb_starter(Some(w)) {
                        return false;
                    }
                    if matches!(
                        w,
                        "AND"
                            | "OR"
                            | "EQUAL"
                            | "EQUALS"
                            | "GREATER"
                            | "LESS"
                            | "NUMERIC"
                            | "ALPHABETIC"
                    ) {
                        return true;
                    }
                }
                TokenKind::Period => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Parses `EXHIBIT [NAMED] [CHANGED] expr ... [UPON device]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `EXHIBIT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_exhibit_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        if self.dialect.is_strict_standard_cobol()
            && !self.dialect.explicit_reserved_words.contains("EXHIBIT")
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(start),
                format!(
                    "EXHIBIT does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
        self.advance();
        let mut named = ExhibitNamedMode::ValuesOnly;
        let mut changed = ExhibitChangedMode::Always;
        loop {
            if self.consume_word("NAMED") {
                named = ExhibitNamedMode::Named;
            } else if self.consume_word("CHANGED") {
                changed = ExhibitChangedMode::ChangedOnly;
            } else {
                break;
            }
        }
        let mut operands = Vec::new();
        while !self.at_clause_boundary(&["UPON"]) {
            operands.push(self.parse_expr()?);
        }
        let upon = if self.consume_word("UPON") {
            self.eat_word().map(|t| t.0)
        } else {
            None
        };
        Ok(Stmt::Exhibit {
            named,
            changed,
            operands,
            upon,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `EXIT [PROGRAM | PARAGRAPH | SECTION | PERFORM [CYCLE] | FUNCTION | METHOD]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `EXIT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_exit_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let kind = if self.consume_word("PROGRAM") {
            let ret = if self.consume_any_word(&["RETURNING", "GIVING"]) {
                Some(self.parse_expr()?)
            } else {
                if self.consume_word("RAISING") {
                    let _ignored = self.consume_word("EXCEPTION");
                    let _ignored = self.consume_word("LAST");
                    let _ignored = self.eat_word();
                }
                None
            };
            ExitKind::Program(ret)
        } else if self.consume_word("PARAGRAPH") {
            self.reject_in_pre_cobol2002("EXIT PARAGRAPH", start);
            ExitKind::Paragraph
        } else if self.consume_word("SECTION") {
            self.reject_in_pre_cobol2002("EXIT SECTION", start);
            ExitKind::Section
        } else if self.consume_word("PERFORM") {
            self.reject_in_pre_cobol2002("EXIT PERFORM", start);
            if self.consume_word("CYCLE") {
                ExitKind::PerformCycle
            } else {
                ExitKind::PerformBreak
            }
        } else if self.consume_word("FUNCTION") {
            self.reject_in_pre_cobol2002("EXIT FUNCTION", start);
            ExitKind::Function
        } else if self.consume_word("METHOD") {
            self.reject_in_pre_cobol2002("EXIT METHOD", start);
            ExitKind::Method
        } else {
            if let TokenKind::Word { area, .. } = self.peek().kind
                && area != MarginZone::AreaA
                && !self.current_word().is_some_and(is_block_terminator_word)
                && !is_verb_starter(self.current_word())
                && !self.at_section_header()
            {
                let bad_sp = self.current_span();
                self.emit_syntax_error(bad_sp, "syntax error, unexpected Identifier");
                while !self.at_end_or_period()
                    && !self.current_word().is_some_and(is_block_terminator_word)
                {
                    self.advance();
                }
            }
            ExitKind::PlainEndpoint
        };
        Ok(Stmt::Exit {
            kind,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `FREE target ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `FREE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_free_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::AllocateStatement,
            "FREE",
            start,
        );
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            targets.push(self.parse_data_ref()?);
        }
        Ok(Stmt::Free {
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `GENERATE report-or-group`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `GENERATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_generate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReportWriter,
            "GENERATE",
            start,
        );
        self.advance();
        let target = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_GENERATE")?
        };
        Ok(Stmt::Generate {
            target,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `GO [TO] [proc ...] [DEPENDING [ON] expr]` or `GO [TO] ENTRY name ... [DEPENDING [ON] expr]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `GO` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_goto_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let _ignored = self.consume_word("TO");
        if self.consume_word("ENTRY") {
            let mut targets = Vec::new();
            while !self.at_eof()
                && (matches!(self.peek().kind, TokenKind::StringLit { .. })
                    || !self.at_clause_boundary(&["DEPENDING"]))
            {
                let Some(pair) = self.eat_any_word_or_string_sym() else {
                    break;
                };
                targets.push(pair);
            }
            let depending_on = if self.consume_word("DEPENDING") {
                let _ignored = self.consume_word("ON");
                Some(self.parse_expr()?)
            } else {
                None
            };
            let diag_sp = self.current_span();
            self.emit_goto_entry_dialect_diag(diag_sp);
            return Ok(Stmt::GoToEntry {
                targets,
                depending_on,
                span: start.merge(diag_sp),
            });
        }
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&["DEPENDING"]) {
            targets.push(self.parse_qualified_name()?);
        }
        let depending_on = if self.consume_word("DEPENDING") {
            let _ignored = self.consume_word("ON");
            Some(self.parse_expr()?)
        } else {
            None
        };
        if targets.is_empty() && depending_on.is_none() {
            self.check_era_feature(
                coblang_diag::FeatureRuleKey::GotoStatementWithoutName,
                "GO TO without procedure-name",
                start,
            );
        }
        Ok(Stmt::GoTo {
            targets,
            depending_on,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `GOBACK [RETURNING/GIVING expr]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `GOBACK` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_goback_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol2002("GOBACK statement", start);
        self.advance();
        let has_status = if self.consume_any_word(&["RETURNING", "GIVING"]) {
            true
        } else if self.consume_word("WITH") {
            let _ignored = self.consume_any_word(&["NORMAL", "ERROR"]);
            let _ignored = self.consume_word("STATUS");
            true
        } else {
            false
        };
        let returning = if has_status && !self.at_clause_boundary(&[]) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Stmt::Goback {
            returning,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `IF cond [THEN] ... [ELSE ...] [END-IF]` (binding `ELSE` to innermost open `IF`!).
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `IF` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_if_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let errs_before = self.sink.error_count();
        let condition = self.parse_condition()?;
        let had_cond_err = self.sink.error_count() > errs_before;
        let _ignored = self.consume_word("THEN");
        let pre85 = self.dialect.base_dialect.is_pre_cobol85();
        let stops: &[&str] = if pre85 {
            &["ELSE", "OTHERWISE", "END-IF"]
        } else {
            &["ELSE", "END-IF"]
        };
        let then_body = self.parse_stmt_block(stops)?;
        if then_body.is_empty() {
            if had_cond_err {
                self.emit_syntax_error(start, "IF without imperative statement");
            } else {
                self.emit_configured_missing_statement(start, "IF");
            }
        }
        let else_body = if self.consume_word("ELSE") || (pre85 && self.consume_word("OTHERWISE")) {
            self.parse_stmt_block(stops)?
        } else {
            Vec::new()
        };
        let _ignored = self.consume_scope_terminator("END-IF");
        Ok(Stmt::If {
            condition,
            then_body,
            else_body,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `INITIALIZE target ... [WITH FILLER] [ALL|cat TO VALUE] [REPLACING ...] [DEFAULT]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INITIALIZE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_initialize_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::InitializeStatement,
            "INITIALIZE",
            start,
        );
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[
            "WITH",
            "FILLER",
            "ALL",
            "THEN",
            "REPLACING",
            "DEFAULT",
            "TO",
            "VALUE",
        ]) && self.starts_init_category_to_value().is_none()
        {
            targets.push(self.parse_data_ref()?);
        }

        let mut filler = InitializeFillerMode::ExcludeFiller;
        let mut value_mode = InitializeValueMode::CategoryDefault;
        let mut replacing = Vec::new();

        while !self.at_clause_boundary(&[]) {
            let _ignored = self.consume_any_word(&["WITH", "THEN"]);
            if self.consume_word("FILLER") {
                filler = InitializeFillerMode::IncludeFiller;
            } else if self.consume_word("DEFAULT") {
                if matches!(
                    value_mode,
                    InitializeValueMode::DefinedValue
                        | InitializeValueMode::CategoryDefinedValue(_)
                ) {
                    value_mode = InitializeValueMode::DefinedValueThenDefault;
                }
            } else if let Some(cat_sym) = self.starts_init_category_to_value() {
                self.advance();
                let _ignored = self.consume_word("DATA");
                let _ignored = self.consume_word("TO");
                let _ignored = self.consume_word("VALUE");
                value_mode = InitializeValueMode::CategoryDefinedValue(cat_sym);
            } else if self.consume_any_word(&["ALL", "VALUE", "TO"]) {
                if self.consume_word("DEFAULT") {
                    if matches!(
                        value_mode,
                        InitializeValueMode::DefinedValue
                            | InitializeValueMode::CategoryDefinedValue(_)
                    ) {
                        value_mode = InitializeValueMode::DefinedValueThenDefault;
                    }
                } else {
                    let _ignored = self.consume_word("TO");
                    let _ignored = self.consume_word("VALUE");
                    value_mode = InitializeValueMode::DefinedValue;
                }
            } else if self.consume_word("REPLACING") {
                while !self.at_clause_boundary(&["WITH", "THEN", "DEFAULT"])
                    && let Some((cat_sym, _, _)) = self.eat_word()
                {
                    let _ignored = self.consume_word("DATA");
                    let _ignored = self.consume_word("BY");
                    let rep = self.parse_expr()?;
                    replacing.push((cat_sym, rep));
                }
            } else {
                break;
            }
        }

        if filler == InitializeFillerMode::IncludeFiller
            || value_mode != InitializeValueMode::CategoryDefault
        {
            self.reject_in_pre_cobol2002("INITIALIZE WITH FILLER / TO VALUE / DEFAULT", start);
        }

        Ok(Stmt::Initialize {
            targets,
            filler,
            value_mode,
            replacing,
            span: start.merge(self.current_span()),
        })
    }

    /// Returns `Some(sym)` when the upcoming tokens form `<init-category> [DATA] TO [VALUE]`.
    #[must_use]
    fn starts_init_category_to_value(&self) -> Option<coblang_common::SymbolId> {
        let TokenKind::Word { sym, .. } = self.peek().kind else {
            return None;
        };
        let is_cat = matches!(
            self.kw_str(sym),
            "ALPHABETIC"
                | "ALPHANUMERIC"
                | "ALPHANUMERIC-EDITED"
                | "NUMERIC"
                | "NUMERIC-EDITED"
                | "NATIONAL"
                | "NATIONAL-EDITED"
                | "UTF-8"
                | "BOOLEAN"
                | "BIT"
                | "DATA-POINTER"
                | "PROGRAM-POINTER"
                | "FUNCTION-POINTER"
                | "OBJECT-REFERENCE"
        );
        if is_cat
            && (self.peek_word_at(1, "TO")
                || (self.peek_word_at(1, "DATA") && self.peek_word_at(2, "TO")))
        {
            Some(sym)
        } else {
            None
        }
    }

    /// Parses `INITIATE report ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INITIATE` verb.
    fn parse_initiate_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReportWriter,
            "INITIATE",
            start,
        );
        self.advance();
        let mut reports = Vec::new();
        while !self.at_clause_boundary(&[])
            && let Some((r, _, _)) = self.eat_word()
        {
            reports.push(r);
        }
        Stmt::Initiate {
            reports,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `INSPECT target TALLYING / REPLACING / CONVERTING ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INSPECT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_inspect_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        use crate::parser::stmt_diag::InspectScanDir;

        self.check_era_feature(
            coblang_diag::FeatureRuleKey::InspectStatement,
            "INSPECT",
            start,
        );
        self.advance();
        let mut scan_dir = if self.consume_word("BACKWARD") {
            InspectScanDir::Backward
        } else {
            InspectScanDir::Forward
        };
        let target = self.parse_expr()?;
        if self.consume_word("BACKWARD") {
            scan_dir = InspectScanDir::Backward;
        }
        let mut operations = Vec::new();

        while !self.at_end_or_period() {
            if self.consume_word("TALLYING") {
                self.parse_inspect_tallying_clauses(scan_dir, &mut operations)?;
            } else if self.consume_word("REPLACING") {
                while let Some(raw_qual) = self.try_eat_inspect_qualifier() {
                    let qual = orient_inspect_qualifier(raw_qual, scan_dir);
                    if qual == InspectQualifier::Characters {
                        let _ignored = self.consume_word("BY");
                        let by = self.parse_expr()?;
                        let bounds = self.parse_inspect_bounds()?;
                        operations.push(InspectOperation::Replacing {
                            qualifier: qual,
                            pattern: None,
                            by,
                            bounds,
                        });
                    } else {
                        loop {
                            let pattern = Some(self.parse_expr()?);
                            let _ignored = self.consume_word("BY");
                            let by = self.parse_expr()?;
                            let bounds = self.parse_inspect_bounds()?;
                            operations.push(InspectOperation::Replacing {
                                qualifier: qual,
                                pattern,
                                by,
                                bounds,
                            });
                            if self.at_clause_boundary(&[
                                "CHARACTERS",
                                "ALL",
                                "LEADING",
                                "FIRST",
                                "TRAILING",
                                "TALLYING",
                                "REPLACING",
                                "CONVERTING",
                            ]) {
                                break;
                            }
                        }
                    }
                }
            } else if self.at_word("CONVERTING") {
                let conv_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("INSPECT CONVERTING", conv_sp);
                let from = self.parse_expr()?;
                let _ignored = self.consume_word("TO");
                let to = self.parse_expr()?;
                let bounds = self.parse_inspect_bounds()?;
                operations.push(InspectOperation::Converting { from, to, bounds });
            } else {
                break;
            }
        }

        Ok(Stmt::Inspect {
            target,
            operations,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses one or more `counter FOR {CHARACTERS | {ALL|LEADING|FIRST|TRAILING} pat ...}` clauses in `INSPECT TALLYING`.
    ///
    /// # Arguments
    ///
    /// * `scan_dir` - Forward or `BACKWARD` scan orientation.
    /// * `operations` - Output [`InspectOperation`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_inspect_tallying_clauses(
        &mut self,
        scan_dir: crate::parser::stmt_diag::InspectScanDir,
        operations: &mut Vec<InspectOperation>,
    ) -> Result<()> {
        while !self.at_clause_boundary(&["REPLACING", "CONVERTING"]) {
            let counter = self.parse_data_ref()?;
            let had_for = self.consume_word("FOR");
            let before_len = operations.len();
            self.parse_inspect_tallying_qualifiers(&counter, scan_dir, operations)?;
            if operations.len() == before_len {
                self.emit_syntax_error(self.current_span(), "TALLYING clause is incomplete");
                if had_for && !self.at_clause_boundary(&["REPLACING", "CONVERTING"]) {
                    while !self.at_clause_boundary(&["FOR", "REPLACING", "CONVERTING"]) {
                        self.advance();
                    }
                    if self.consume_word("FOR") {
                        self.emit_syntax_error(
                            self.current_span(),
                            "missing CHARACTERS/ALL/LEADING/TRAILING phrase after FOR phrase",
                        );
                        self.parse_inspect_tallying_qualifiers(&counter, scan_dir, operations)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Parses qualified `TALLYING` phrases for `counter`.
    ///
    /// # Arguments
    ///
    /// * `counter` - Target tallying counter [`DataRef`].
    /// * `scan_dir` - Forward or `BACKWARD` scan orientation.
    /// * `operations` - Output [`InspectOperation`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_inspect_tallying_qualifiers(
        &mut self,
        counter: &DataRef,
        scan_dir: crate::parser::stmt_diag::InspectScanDir,
        operations: &mut Vec<InspectOperation>,
    ) -> Result<()> {
        while let Some(raw_qual) = self.try_eat_inspect_qualifier() {
            let qual = orient_inspect_qualifier(raw_qual, scan_dir);
            if qual == InspectQualifier::Characters {
                let bounds = self.parse_inspect_bounds()?;
                operations.push(InspectOperation::Tallying {
                    counter: counter.clone(),
                    qualifier: qual,
                    pattern: None,
                    bounds,
                });
                continue;
            }
            loop {
                let pattern = if matches!(
                    self.current_word(),
                    Some("ALL" | "LEADING" | "TRAILING" | "FIRST")
                ) {
                    self.emit_syntax_error(
                        self.current_span(),
                        "missing value between ALL/LEADING/TRAILING words",
                    );
                    None
                } else if self.at_clause_boundary(&[
                    "REPLACING",
                    "CONVERTING",
                    "TALLYING",
                    "CHARACTERS",
                ]) {
                    self.emit_syntax_error(self.current_span(), "TALLYING clause is incomplete");
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                let bounds = self.parse_inspect_bounds()?;
                let stopped = pattern.is_none();
                operations.push(InspectOperation::Tallying {
                    counter: counter.clone(),
                    qualifier: qual,
                    pattern,
                    bounds,
                });
                if stopped
                    || self.at_clause_boundary(&[
                        "CHARACTERS",
                        "ALL",
                        "LEADING",
                        "FIRST",
                        "TRAILING",
                        "TALLYING",
                        "REPLACING",
                        "CONVERTING",
                        "FOR",
                    ])
                    || self.starts_next_tallying_counter_for()
                {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Returns `true` when the upcoming tokens form `<data-ref> FOR` (starting a new `TALLYING` counter).
    #[must_use]
    fn starts_next_tallying_counter_for(&self) -> bool {
        if !self
            .peek_non_sep_at(0)
            .is_some_and(|first| matches!(first.kind, TokenKind::Word { .. }))
        {
            return false;
        }
        let mut off = 1;
        while matches!(self.peek_word_str_at(off), Some("IN" | "OF")) {
            off += 2;
        }
        while let Some(tok) = self.peek_non_sep_at(off) {
            if tok.kind != TokenKind::LParen {
                break;
            }
            let mut depth = 1_u32;
            off += 1;
            while depth > 0 {
                let Some(inner) = self.peek_non_sep_at(off) else {
                    return false;
                };
                match inner.kind {
                    TokenKind::LParen => depth += 1,
                    TokenKind::RParen => depth -= 1,
                    TokenKind::Eof => return false,
                    _ => {}
                }
                off += 1;
            }
        }
        self.peek_word_str_at(off) == Some("FOR")
    }

    /// Consumes `CHARACTERS`, `ALL`, `LEADING`, `FIRST`, or `TRAILING` in `INSPECT`.
    fn try_eat_inspect_qualifier(&mut self) -> Option<InspectQualifier> {
        if self.consume_word("CHARACTERS") {
            Some(InspectQualifier::Characters)
        } else if self.consume_word("ALL") {
            Some(InspectQualifier::All)
        } else if self.consume_word("LEADING") {
            Some(InspectQualifier::Leading)
        } else if self.consume_word("FIRST") {
            Some(InspectQualifier::First)
        } else if self.consume_word("TRAILING") {
            Some(InspectQualifier::Trailing)
        } else {
            None
        }
    }

    /// Parses zero or more `[BEFORE|AFTER [INITIAL] expr]` window clauses in `INSPECT`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_inspect_bounds(&mut self) -> Result<Vec<InspectBound>> {
        use crate::parser::stmt_diag::InspectBoundsSeen;

        let mut bounds = Vec::new();
        let mut seen = InspectBoundsSeen::Neither;
        while matches!(self.current_word(), Some("BEFORE" | "AFTER")) {
            let kw_sp = self.current_span();
            let side = if self.consume_word("BEFORE") {
                if seen.mark_before() {
                    self.emit_syntax_error(kw_sp, "syntax error, unexpected BEFORE");
                }
                BoundSide::Before
            } else {
                let _ignored = self.consume_word("AFTER");
                if seen.mark_after() {
                    self.emit_syntax_error(kw_sp, "syntax error, unexpected AFTER");
                }
                BoundSide::After
            };
            let _ignored = self.consume_word("INITIAL");
            let pattern = self.parse_expr()?;
            bounds.push(InspectBound { side, pattern });
        }
        Ok(bounds)
    }

    /// Parses `INVOKE receiver method [USING ...] [RETURNING ...] [END-INVOKE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INVOKE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_invoke_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::OoCobol, "INVOKE", start);
        self.advance();
        let receiver = self.parse_expr()?;
        let method = self.parse_expr()?;
        let mut args = Vec::new();
        if self.consume_word("USING") {
            let mut mode = PassingMode::ByReference;
            while !self.at_call_arg_boundary(&["RETURNING", "END-INVOKE"]) {
                let arg = self.parse_single_call_arg(mode)?;
                if let crate::ast::proc_div::CallArg::Value { mode: m, .. } = &arg {
                    mode = *m;
                }
                args.push(arg);
            }
        }
        let returning = if self.consume_word("RETURNING") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let _ignored = self.consume_word("END-INVOKE");
        Ok(Stmt::Invoke {
            receiver,
            method,
            args,
            returning,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `JSON GENERATE ...` or `JSON PARSE ... [END-JSON]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `JSON` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_json_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::JsonStatement, "JSON", start);
        self.advance();
        if self.consume_word("GENERATE") {
            let destination = self.parse_data_ref()?;
            let _ignored = self.consume_word("FROM");
            let source = self.parse_markup_source_ref()?;
            let mut count_in = None;
            let mut name_mappings = Vec::new();
            let mut suppress_clauses = Vec::new();
            let mut converting_clauses = Vec::new();
            let stop = &[
                "COUNT",
                "NAME",
                "SUPPRESS",
                "CONVERTING",
                "ON",
                "EXCEPTION",
                "NOT",
                "END-JSON",
            ];
            while !self.at_markup_boundary(&["ON", "EXCEPTION", "NOT", "END-JSON"]) {
                if self.consume_word("COUNT") {
                    let _ignored = self.consume_word("IN");
                    count_in = Some(self.parse_data_ref()?);
                } else if self.consume_word("NAME") {
                    let _ignored = self.consume_word("OF");
                    self.parse_markup_name_clauses(stop, &mut name_mappings)?;
                } else if self.consume_word("SUPPRESS") {
                    self.parse_markup_suppress_clauses(stop, &mut suppress_clauses)?;
                } else if self.consume_word("CONVERTING") {
                    self.parse_json_converting_clauses(stop, &mut converting_clauses)?;
                } else {
                    self.advance();
                }
            }
            let handlers = self.parse_event_handlers("EXCEPTION", "END-JSON")?;
            let _ignored = self.consume_word("END-JSON");
            Ok(Stmt::JsonGenerate {
                destination,
                source,
                count_in,
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: start.merge(self.current_span()),
            })
        } else {
            let _ignored = self.consume_word("PARSE");
            let source = self.parse_expr()?;
            let _ignored = self.consume_word("INTO");
            let destination = self.parse_data_ref()?;
            let mut detail = JsonDetailPresence::Standard;
            let mut name_mappings = Vec::new();
            let mut suppress_clauses = Vec::new();
            let mut converting_clauses = Vec::new();
            let stop = &[
                "WITH",
                "DETAIL",
                "NAME",
                "SUPPRESS",
                "CONVERTING",
                "ON",
                "EXCEPTION",
                "NOT",
                "END-JSON",
            ];
            while !self.at_markup_boundary(&["ON", "EXCEPTION", "NOT", "END-JSON"]) {
                if self.consume_word("WITH") {
                    if self.consume_word("DETAIL") {
                        detail = JsonDetailPresence::WithDetail;
                    }
                } else if self.consume_word("DETAIL") {
                    detail = JsonDetailPresence::WithDetail;
                } else if self.consume_word("NAME") {
                    let _ignored = self.consume_word("OF");
                    self.parse_markup_name_clauses(stop, &mut name_mappings)?;
                } else if self.consume_word("SUPPRESS") {
                    self.parse_markup_suppress_clauses(stop, &mut suppress_clauses)?;
                } else if self.consume_word("CONVERTING") {
                    self.parse_json_converting_clauses(stop, &mut converting_clauses)?;
                } else {
                    self.advance();
                }
            }
            let handlers = self.parse_event_handlers("EXCEPTION", "END-JSON")?;
            let _ignored = self.consume_word("END-JSON");
            Ok(Stmt::JsonParse {
                source,
                destination,
                detail,
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: start.merge(self.current_span()),
            })
        }
    }

    /// Parses a CODASYL `NOTE` commentary sentence, consuming tokens until `.` or sentence boundary.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `NOTE` verb.
    fn parse_note_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.check_era_feature(coblang_diag::FeatureRuleKey::NoteStatement, "NOTE", start);
        self.advance();
        while !self.at_period() && !self.at_sentence_boundary() {
            self.advance();
        }
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `MERGE sd-file ON KEY ... USING ... {GIVING ... | OUTPUT PROCEDURE ...}`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `MERGE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_merge_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::MergeStatement, "MERGE", start);
        self.advance();
        let sd_file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_MERGE")?
        };
        let keys = self.parse_sort_merge_keys()?;
        let mut collating_sequence = None;
        let mut using_files = Vec::new();
        let mut giving_files = Vec::new();
        let mut output_proc = None;

        while !self.at_clause_boundary(&[]) {
            if self.consume_word("COLLATING") || self.at_word("SEQUENCE") {
                let _ignored = self.consume_word("SEQUENCE");
                let _ignored = self.consume_word("IS");
                collating_sequence = self.eat_word().map(|t| t.0);
            } else if self.consume_word("USING") {
                while !self.at_clause_boundary(&["GIVING", "OUTPUT"])
                    && let Some((f, _, _)) = self.eat_word()
                {
                    using_files.push(f);
                }
            } else if self.consume_word("GIVING") {
                while !self.at_clause_boundary(&["OUTPUT"])
                    && let Some((f, _, _)) = self.eat_word()
                {
                    giving_files.push(f);
                }
            } else if self.consume_word("OUTPUT") {
                let _ignored = self.consume_word("PROCEDURE");
                let _ignored = self.consume_word("IS");
                output_proc = Some(self.parse_proc_range()?);
            } else {
                break;
            }
        }

        Ok(Stmt::Merge {
            sd_file,
            keys,
            collating_sequence,
            using_files,
            giving_files,
            output_proc,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `MOVE [CORRESPONDING|CORR] src TO dst ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `MOVE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_move_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mode = if self.consume_any_word(&["CORRESPONDING", "CORR"]) {
            CorrespondingMode::Corresponding
        } else {
            CorrespondingMode::Standard
        };
        let source = self.parse_expr()?;
        if !self.consume_word("TO") {
            self.emit_syntax_error(self.current_span(), "expected `TO` in MOVE statement");
        }
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            if !targets.is_empty()
                && let Some(sec_sym) = self.section_header_sym()
            {
                let sec_sp = self.current_span();
                let sec_orig = self
                    .interner
                    .resolve_original(sec_sym)
                    .unwrap_or("?")
                    .to_owned();
                let kw_sp = self.peek_non_sep_at(1).map_or(sec_sp, |t| t.span);
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0004UndefinedSymbol,
                    Some(sec_sp),
                    format!("'{sec_orig}' is not defined"),
                ));
                self.emit_syntax_error(kw_sp, "syntax error, unexpected SECTION");
                break;
            }
            if matches!(
                self.peek().kind,
                TokenKind::StringLit { .. }
                    | TokenKind::IntegerLit(_)
                    | TokenKind::DecimalLit { .. }
                    | TokenKind::FloatLit(_)
            ) {
                self.emit_syntax_error(
                    start,
                    "invalid `MOVE` target: literal is not a receiving item",
                );
                self.advance();
                continue;
            }
            let dref = self.parse_data_ref()?;
            if targets.is_empty() && self.peek().kind == TokenKind::DoubleColon {
                self.advance();
                if let Some((prop_sym, prop_sp)) = self.eat_any_word_or_string_sym() {
                    let prop_orig = self
                        .interner
                        .resolve_original(prop_sym)
                        .unwrap_or("PROP")
                        .to_owned();
                    let tag = format!("__PROP_SET__:{prop_orig}");
                    let m_expr = Expr::Literal {
                        atom: crate::ast::data_div::ValueAtom::String {
                            bytes: tag.into_bytes(),
                            prefix: crate::token::StringPrefix::Plain,
                        },
                        span: prop_sp,
                    };
                    return Ok(Stmt::Invoke {
                        receiver: Expr::Data(dref),
                        method: m_expr,
                        args: vec![crate::ast::CallArg::Value {
                            mode: PassingMode::ByContent,
                            expr: source,
                        }],
                        returning: None,
                        span: start.merge(prop_sp),
                    });
                }
            }
            targets.push(dref);
        }
        Ok(Stmt::Move {
            mode,
            source,
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `MULTIPLY a BY b ... [GIVING dst ...] [ON SIZE ERROR ...] [END-MULTIPLY]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `MULTIPLY` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_multiply_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let lhs = self.parse_expr()?;
        if !self.consume_word("BY") {
            self.emit_syntax_error(self.current_span(), "expected `BY` in MULTIPLY statement");
        }
        let mut rhs = None;
        let mut by_targets = Vec::new();
        if self.lookahead_has_giving_before_end() {
            rhs = Some(self.parse_expr()?);
        } else {
            by_targets = self.parse_rounded_targets(&["GIVING", "SIZE", "END-MULTIPLY"])?;
        }
        let giving_targets = if self.consume_word("GIVING") {
            self.parse_rounded_targets(&["SIZE", "END-MULTIPLY"])?
        } else {
            Vec::new()
        };
        let size_error = self.parse_size_error_handlers("END-MULTIPLY")?;
        let _ignored = self.consume_scope_terminator("END-MULTIPLY");
        Ok(Stmt::Multiply {
            lhs,
            rhs,
            by_targets,
            giving_targets,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `OPEN {INPUT | OUTPUT | I-O | EXTEND} file ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `OPEN` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_open_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut entries = Vec::new();
        let mut options = Vec::new();
        let mut retries = Vec::new();
        let mut mode = OpenMode::Input;
        let mut sticky_opt = OpenOptionSpec::Standard;
        let mut sticky_retry = FileRetryPhrase::None;
        while !self.at_clause_boundary(&[]) {
            if self.consume_word("EXCLUSIVE") {
                sticky_opt = OpenOptionSpec::SharingNoOther;
            } else if self.consume_word("SHARING") {
                sticky_opt = self.parse_sharing_phrase_option();
            } else if self.consume_word("RETRY") {
                sticky_retry =
                    self.parse_retry_phrase(&["INPUT", "OUTPUT", "I-O", "EXTEND", "SHARING"])?;
            } else if self.consume_word("INPUT") {
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Input;
            } else if self.consume_word("OUTPUT") {
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Output;
            } else if self.consume_word("I-O") {
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Io;
            } else if self.at_word("EXTEND") {
                let ext_sp = self.current_span();
                self.advance();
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
                        Some(ext_sp),
                        format!(
                            "OPEN EXTEND does not conform to {}",
                            self.dialect.base_dialect.display_label()
                        ),
                    ));
                }
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Extend;
            } else if let Some((f, _, _)) = self.eat_word() {
                let (mut opt, mut entry_retry) = self.parse_open_entry_option()?;
                if sticky_opt != OpenOptionSpec::Standard && opt == OpenOptionSpec::Standard {
                    opt = sticky_opt;
                }
                if entry_retry == FileRetryPhrase::None && sticky_retry != FileRetryPhrase::None {
                    entry_retry = sticky_retry.clone();
                }
                entries.push((mode, f));
                options.push(opt);
                retries.push(entry_retry);
            } else {
                break;
            }
        }
        Ok(Stmt::Open {
            entries,
            options,
            retries,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `[WITH] {NO OTHER | READ ONLY | ALL OTHER}` immediately following `SHARING`.
    fn parse_sharing_phrase_option(&mut self) -> OpenOptionSpec {
        let _ignored = self.consume_word("WITH");
        if self.consume_word("NO") {
            let _ignored = self.consume_word("OTHER");
            OpenOptionSpec::SharingNoOther
        } else if self.consume_word("READ") {
            let _ignored = self.consume_word("ONLY");
            OpenOptionSpec::SharingReadOnly
        } else {
            let _ignored = self.consume_word("ALL");
            let _ignored = self.consume_word("OTHER");
            OpenOptionSpec::SharingAllOther
        }
    }

    /// Parses optional trailing `WITH NO REWIND` / `REVERSED` / `WITH LOCK` / `SHARING ...` / `RETRY ...` on one `OPEN` entry.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_open_entry_option(&mut self) -> Result<(OpenOptionSpec, FileRetryPhrase)> {
        let mut opt = OpenOptionSpec::Standard;
        let mut retry = FileRetryPhrase::None;
        loop {
            let opt_sp = self.current_span();
            if self.consume_word("REVERSED") {
                opt = OpenOptionSpec::Reversed;
            } else if self.consume_word("EXCLUSIVE") {
                opt = OpenOptionSpec::SharingNoOther;
            } else if self.consume_word("SHARING") {
                self.reject_in_pre_cobol2002("OPEN SHARING phrase", opt_sp);
                opt = self.parse_sharing_phrase_option();
            } else if self.consume_word("RETRY") {
                retry = self
                    .parse_retry_phrase(&["INPUT", "OUTPUT", "I-O", "EXTEND", "WITH", "SHARING"])?;
            } else if self.consume_word("ALLOWING") {
                if self.consume_word("NO") {
                    let _ignored = self.consume_any_word(&["OTHER", "OTHERS"]);
                    opt = OpenOptionSpec::SharingNoOther;
                } else if self.consume_word("READERS") {
                    opt = OpenOptionSpec::SharingReadOnly;
                } else if self.consume_any_word(&["UPDATERS", "WRITERS", "ALL"]) {
                    opt = OpenOptionSpec::SharingAllOther;
                }
            } else if self.consume_word_pair("FOR", "LOCK") || self.consume_word("LOCK") {
                opt = OpenOptionSpec::WithLock;
            } else if self.consume_word("BULK-ADDITION") {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Unfinished,
                    Some(opt_sp),
                    String::from("WITH BULK-ADDITION is not implemented"),
                ));
            } else if self.consume_word("MASS-UPDATE") {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Unfinished,
                    Some(opt_sp),
                    String::from("WITH MASS-UPDATE is not implemented"),
                ));
            } else if self.consume_any_word(&["LEAVE", "REREAD", "DISP"]) {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0002Obsolete,
                    coblang_diag::WarningGroup::Obsolete,
                    Some(opt_sp),
                    String::from("OPEN LEAVE/REREAD/DISP is obsolete in GnuCOBOL"),
                ));
            } else if self.consume_word("WITH") {
                let w_sp = self.current_span();
                if self.consume_word("LOCK") {
                    opt = OpenOptionSpec::WithLock;
                } else if self.consume_word("BULK-ADDITION") {
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Unfinished,
                        Some(w_sp),
                        String::from("WITH BULK-ADDITION is not implemented"),
                    ));
                } else if self.consume_word("MASS-UPDATE") {
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Unfinished,
                        Some(w_sp),
                        String::from("WITH MASS-UPDATE is not implemented"),
                    ));
                } else if self.consume_word("NO") {
                    if self.consume_word("REWIND") {
                        opt = OpenOptionSpec::WithNoRewind;
                    } else {
                        let _ignored = self.consume_word("OTHER");
                    }
                }
            } else if self.consume_word_pair("NO", "REWIND") {
                opt = OpenOptionSpec::WithNoRewind;
            } else {
                break;
            }
        }
        Ok((opt, retry))
    }

    /// Parses `[FOREVER | [FOR] <expr> [SECOND | SECONDS | TIMES]]` immediately following `RETRY`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Uppercase keywords terminating the `RETRY` clause when no count expression is present.
    ///
    /// # Errors
    ///
    /// Propagates expression parsing errors.
    fn parse_retry_phrase(&mut self, stop_words: &[&str]) -> Result<FileRetryPhrase> {
        if self.consume_word("FOREVER") {
            return Ok(FileRetryPhrase::Forever);
        }
        let _ignored = self.consume_word("FOR");
        if self.at_clause_boundary(stop_words) {
            return Ok(FileRetryPhrase::Forever);
        }
        let count = self.parse_expr()?;
        if self.consume_any_word(&["SECOND", "SECONDS"]) {
            Ok(FileRetryPhrase::Seconds(count))
        } else {
            let _ignored = self.consume_word("TIMES");
            Ok(FileRetryPhrase::Times(count))
        }
    }

    /// Parses inline (`PERFORM [control] body END-PERFORM`) and out-of-line (`PERFORM p1 [THRU p2] [control]`) `PERFORM`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `PERFORM` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_perform_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        if self.at_word("THREAD") {
            return self.parse_perform_thread_stmt(start);
        }
        if self.at_word("ASYNC") {
            return self.parse_leading_async_perform(start);
        }
        if self.starts_inline_perform() {
            self.reject_in_pre_cobol85("inline PERFORM", start);
            let control = self.parse_perform_control()?;
            self.inline_perform_depth = self.inline_perform_depth.saturating_add(1);
            let body_res = self.parse_stmt_block(&["END-PERFORM"]);
            self.inline_perform_depth = self.inline_perform_depth.saturating_sub(1);
            let body = body_res?;
            let end_sp = self.current_span();
            if self.consume_scope_terminator("END-PERFORM") {
                if body.is_empty() {
                    self.emit_configured_missing_statement(end_sp, "inline PERFORM");
                }
            } else if body.is_empty() && self.is_explicitly_relaxed() && self.at_period() {
                self.emit_configured_missing_statement(end_sp, "inline PERFORM");
            } else {
                self.emit_syntax_error(end_sp, "syntax error, unexpected ., expecting END-PERFORM");
            }
            Ok(Stmt::PerformInline {
                control,
                body,
                span: start.merge(self.current_span()),
            })
        } else {
            let (proc_start, thru) = self.parse_proc_range()?;
            if let Some(target) = self.try_parse_async_clause(&["END-PERFORM"])? {
                return Ok(self.finish_out_of_line_async_perform(start, proc_start, thru, target));
            }
            let control = self.parse_perform_control()?;
            if self.inline_perform_depth == 0 {
                let _ignored = self.consume_scope_terminator("END-PERFORM");
            }
            Ok(Stmt::PerformOutofLine {
                start: proc_start,
                thru,
                control,
                span: start.merge(self.current_span()),
            })
        }
    }

    /// Checks whether the tokens right after `PERFORM` begin an inline `PERFORM` rather than a procedure name.
    #[must_use]
    fn starts_inline_perform(&self) -> bool {
        // `PERFORM 5 TIMES body... END-PERFORM` vs `PERFORM 0100.` (`0100` is an integer paragraph name!).
        if matches!(self.peek().kind, TokenKind::IntegerLit(_)) {
            return self.peek_word_at(1, "TIMES")
                && !self.peek_at(2).is_some_and(|t| t.kind == TokenKind::Period);
        }
        let Some(cw) = self.current_word() else {
            return true;
        };
        if matches!(
            cw,
            "UNTIL" | "VARYING" | "WITH" | "TEST" | "END-PERFORM" | "FOREVER"
        ) || is_verb_starter(Some(cw))
        {
            return true;
        }
        // `PERFORM WS-COUNT [(sub...)] TIMES body... END-PERFORM` where `TIMES` is followed by inline statements!
        if let Some(after_times_idx) = self.find_inline_times_after_data_ref() {
            let after_w = self.tokens.get(after_times_idx).and_then(|t| {
                if let TokenKind::Word { sym, .. } = t.kind {
                    Some(self.sym_str(sym))
                } else {
                    None
                }
            });
            return is_verb_starter(after_w) || after_w == Some("END-PERFORM");
        }
        false
    }

    /// Scans past `<ident> [IN/OF <ident> ...] [(sub...)]` to locate a following `TIMES` keyword,
    /// returning the raw token index immediately after `TIMES`.
    #[must_use]
    fn find_inline_times_after_data_ref(&self) -> Option<usize> {
        let mut idx = self.pos + 1;
        if matches!(self.current_word(), Some("LENGTH" | "BYTE-LENGTH"))
            && let Some(TokenKind::Word { sym, .. }) = self.tokens.get(idx).map(|t| &t.kind)
            && !matches!(self.sym_str(*sym), "IN" | "OF" | "TIMES")
        {
            idx += 1;
        }
        while let Some(TokenKind::Word { sym, .. }) = self.tokens.get(idx).map(|t| &t.kind) {
            if !matches!(self.sym_str(*sym), "IN" | "OF") {
                break;
            }
            idx += 1;
            if !matches!(
                self.tokens.get(idx).map(|t| &t.kind),
                Some(TokenKind::Word { .. })
            ) {
                return None;
            }
            idx += 1;
        }
        while self
            .tokens
            .get(idx)
            .is_some_and(|t| t.kind == TokenKind::LParen)
        {
            let mut depth = 1_u32;
            idx += 1;
            while let Some(tok) = self.tokens.get(idx) {
                match tok.kind {
                    TokenKind::LParen => depth += 1,
                    TokenKind::RParen => {
                        depth -= 1;
                        if depth == 0 {
                            idx += 1;
                            break;
                        }
                    }
                    TokenKind::Period | TokenKind::Eof => return None,
                    _ => {}
                }
                idx += 1;
            }
        }
        if matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Word { sym, .. }) if self.sym_str(*sym) == "TIMES"
        ) {
            Some(idx + 1)
        } else {
            None
        }
    }

    /// Parses `[n TIMES | [WITH TEST BEFORE|AFTER] {UNTIL {EXIT | cond} | VARYING ...}]`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_perform_control(&mut self) -> Result<PerformControl> {
        let mut test_pos = PerformTestPosition::Before;
        let test_sp = self.current_span();
        let _ignored = self.consume_word("WITH");
        if self.consume_word("TEST") {
            self.reject_in_pre_cobol85("PERFORM WITH TEST BEFORE/AFTER", test_sp);
            if self.consume_word("AFTER") {
                test_pos = PerformTestPosition::After;
            } else {
                let _ignored = self.consume_word("BEFORE");
            }
        }
        if self.consume_word("FOREVER") {
            let f_sp = self.current_span();
            return Ok(PerformControl::Until {
                test_pos,
                condition: crate::ast::proc_div::Condition::BooleanConst {
                    value: TruthValue::False,
                    span: f_sp,
                },
            });
        }
        if self.consume_word("UNTIL") {
            let condition = if self.consume_word("EXIT") {
                crate::ast::proc_div::Condition::BooleanConst {
                    value: TruthValue::False,
                    span: self.current_span(),
                }
            } else {
                self.parse_condition()?
            };
            return Ok(PerformControl::Until {
                test_pos,
                condition,
            });
        }
        if self.consume_word("VARYING") {
            let mut clauses = vec![self.parse_varying_clause()?];
            while self.at_word("AFTER") {
                let aft_sp = self.current_span();
                self.advance();
                clauses.push(self.parse_varying_clause()?);
                if clauses.len() == 4 {
                    self.reject_in_pre_cobol85(
                        "more than two AFTER clauses in PERFORM VARYING",
                        aft_sp,
                    );
                }
            }
            return Ok(PerformControl::Varying { test_pos, clauses });
        }
        // Check `<expr> TIMES`
        if !self.at_clause_boundary(&[]) {
            let saved = self.pos;
            let count_expr = self.parse_expr()?;
            if self.consume_word("TIMES") {
                self.validate_perform_times_expr(&count_expr);
                return Ok(PerformControl::Times(count_expr));
            }
            self.pos = saved;
        }
        Ok(PerformControl::Once)
    }

    /// Diagnoses invalid `PERFORM <name>(...) TIMES` when `<name>` is not a declared table item.
    ///
    /// # Arguments
    ///
    /// * `count_expr` - Parsed repetition count expression before `TIMES`.
    fn validate_perform_times_expr(&mut self, count_expr: &Expr) {
        if let Expr::Data(dref) = count_expr
            && (!dref.subscripts.is_empty() || dref.refmod.is_some())
            && !self.declared_data_names.contains(&dref.name.base)
        {
            self.emit_syntax_error(dref.span, "syntax error, unexpected (");
        }
    }

    /// Parses `counter FROM expr [BY expr] UNTIL cond`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_varying_clause(&mut self) -> Result<PerformVaryingClause> {
        let counter = self.parse_data_ref()?;
        let _ignored = self.consume_word("FROM");
        let from = self.parse_expr()?;
        let by = if self.consume_word("BY") {
            self.parse_expr()?
        } else {
            let sp = self.current_span();
            if self.dialect.base_dialect == coblang_common::Dialect::Cobol85
                && self.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Strict
            {
                self.emit_syntax_error(
                    sp,
                    "PERFORM VARYING without BY phrase does not conform to COBOL 85",
                );
            }
            let one_sym = self.interner.intern("1")?;
            Expr::Literal {
                atom: crate::ast::data_div::ValueAtom::Integer(one_sym),
                span: sp,
            }
        };
        let _ignored = self.consume_word("UNTIL");
        let until = self.parse_condition()?;
        Ok(PerformVaryingClause {
            counter,
            from,
            by,
            until,
        })
    }

    /// Parses `proc-1 [{THRU | THROUGH} proc-2]`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_proc_range(&mut self) -> Result<(QualifiedName, Option<QualifiedName>)> {
        let p1 = self.parse_qualified_name()?;
        let p2 = if self.consume_any_word(&["THRU", "THROUGH"]) {
            Some(self.parse_qualified_name()?)
        } else {
            None
        };
        Ok((p1, p2))
    }

    /// Parses `RAISE [EXCEPTION ec-name | obj]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RAISE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_raise_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::EcException, "RAISE", start);
        self.advance();
        let _ignored = self.consume_word("EXCEPTION");
        let target = if self.at_clause_boundary(&[]) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        Ok(Stmt::Raise {
            target,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `READ file [NEXT|PREVIOUS] [RECORD] [INTO dst] [KEY IS k] [AT END / INVALID KEY ...] [END-READ]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `READ` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_read_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_READ_FILE")?
        };
        let mut direction = if self.consume_word("PREVIOUS") {
            self.reject_in_pre_cobol2002("READ PREVIOUS", start);
            ReadDirection::Previous
        } else if self.consume_word("NEXT") {
            ReadDirection::ExplicitNext
        } else {
            ReadDirection::NextOrDefault
        };
        let _ignored = self.consume_word("RECORD");
        let mut into = None;
        let mut key = None;
        let mut lock_mode = ReadLockSpec::Default;
        let mut retry = FileRetryPhrase::None;

        while !self.at_clause_boundary(&["AT", "END", "INVALID", "NOT", "END-READ"]) {
            if self.consume_word("INTO") {
                into = Some(self.parse_data_ref()?);
            } else if self.consume_word("KEY") {
                let _ignored = self.consume_word("IS");
                key = Some(self.parse_data_ref()?);
                direction = ReadDirection::Random;
            } else if self.consume_word("IGNORING") || self.consume_word("IGNORE") {
                let _ignored = self.consume_word("LOCK");
                lock_mode = ReadLockSpec::IgnoreLock;
            } else if self.consume_word("WITH") {
                if self.consume_word("NO") {
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = ReadLockSpec::WithNoLock;
                } else if self.consume_word("KEPT") {
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = ReadLockSpec::WithKeptLock;
                } else if self.consume_word("LOCK") {
                    lock_mode = ReadLockSpec::WithLock;
                } else {
                    let _ignored = self.consume_word("WAIT");
                }
            } else if self.consume_word_pair("NO", "LOCK") {
                lock_mode = ReadLockSpec::WithNoLock;
            } else if self.consume_word("LOCK") {
                lock_mode = ReadLockSpec::WithLock;
            } else if self.consume_word("ADVANCING") {
                let _ignored = self.consume_word("ON");
                if self.consume_word("LOCK") {
                    lock_mode = ReadLockSpec::AdvancingOnLock;
                }
            } else if self.consume_word("RETRY") {
                retry = self.parse_retry_phrase(&[
                    "WITH", "NO", "LOCK", "WAIT", "AT", "END", "INVALID", "NOT", "END-READ",
                ])?;
            } else if self.consume_word("WAIT") {
                // Consume optional WAIT modifier.
            } else {
                break;
            }
        }
        let handlers = self.parse_read_or_return_handlers("END-READ")?;
        let _ignored = self.consume_scope_terminator("END-READ");
        Ok(Stmt::Read {
            file,
            direction,
            into,
            key,
            lock_mode,
            retry,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `RELEASE record [FROM src]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RELEASE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_release_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let record = self.parse_data_ref()?;
        let from = if self.consume_word("FROM") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Stmt::Release {
            record,
            from,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `RESUME [AT NEXT STATEMENT | AT proc-name]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RESUME` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_resume_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::EcException, "RESUME", start);
        self.advance();
        let _ignored = self.consume_word("AT");
        let target = if self.consume_word("NEXT") {
            let _ignored = self.consume_word("STATEMENT");
            None
        } else if !self.at_clause_boundary(&[]) {
            Some(self.parse_qualified_name()?)
        } else {
            None
        };
        Ok(Stmt::Resume {
            target,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `RETURN sd-file [RECORD] [INTO dst] [AT END ...] [END-RETURN]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RETURN` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_return_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let sd_file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_RETURN_SD")?
        };
        let _ignored = self.consume_word("RECORD");
        let into = if self.consume_word("INTO") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        self.skip_separators();
        let header_end_span = self.current_span();
        let handlers = self.parse_read_or_return_handlers("END-RETURN")?;
        let _ignored = self.consume_scope_terminator("END-RETURN");
        Ok(Stmt::Return {
            sd_file,
            into,
            handlers,
            header_end_span,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `REWRITE record [FROM src] [INVALID KEY ...] [END-REWRITE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `REWRITE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_rewrite_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol74("REWRITE statement", start);
        self.advance();
        let target_mode = if self.consume_word("FILE") {
            self.reject_in_pre_cobol2002("REWRITE FILE", start);
            WriteTargetMode::FileName
        } else {
            WriteTargetMode::RecordName
        };
        let record = self.parse_data_ref()?;
        let from = if self.consume_word("FROM") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let mut lock_mode = RewriteLockSpec::Default;
        let mut retry = FileRetryPhrase::None;
        while !self.at_clause_boundary(&["INVALID", "ON", "EXCEPTION", "NOT", "END-REWRITE"]) {
            if self.consume_word("RETRY") {
                retry = self.parse_retry_phrase(&[
                    "WITH",
                    "NO",
                    "LOCK",
                    "KEPT",
                    "INVALID",
                    "ON",
                    "EXCEPTION",
                    "NOT",
                    "END-REWRITE",
                ])?;
            } else if self.consume_word("WITH") {
                if self.consume_word("NO") {
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = RewriteLockSpec::WithNoLock;
                } else {
                    let _ignored = self.consume_word("KEPT");
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = RewriteLockSpec::WithKeptLock;
                }
            } else if self.consume_word_pair("NO", "LOCK") {
                lock_mode = RewriteLockSpec::WithNoLock;
            } else if self.consume_word("LOCK") {
                lock_mode = RewriteLockSpec::WithKeptLock;
            } else {
                break;
            }
        }
        let handlers = self.parse_invalid_key_or_exception_handlers("END-REWRITE")?;
        let _ignored = self.consume_scope_terminator("END-REWRITE");
        Ok(Stmt::Rewrite {
            record,
            target_mode,
            from,
            lock_mode,
            retry,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `SEARCH [ALL] table [VARYING idx] [AT END ...] WHEN cond ... [END-SEARCH]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SEARCH` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_search_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::SearchStatement,
            "SEARCH",
            start,
        );
        self.advance();
        let mode = if self.consume_word("ALL") {
            SearchMode::BinaryAll
        } else {
            SearchMode::Serial
        };
        let table = self.parse_data_ref()?;
        let varying = if self.consume_word("VARYING") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let at_end = if self.consume_word_pair("AT", "END") || self.consume_word("END") {
            self.parse_stmt_block(&["WHEN", "END-SEARCH"])?
        } else {
            Vec::new()
        };
        let mut when_arms = Vec::new();
        while self.at_word("WHEN") {
            let when_sp = self.current_span();
            self.advance();
            let cond = self.parse_condition()?;
            let body = self.parse_stmt_block(&["WHEN", "END-SEARCH"])?;
            if mode == SearchMode::BinaryAll && !when_arms.is_empty() {
                self.emit_syntax_error(when_sp, "syntax error, unexpected WHEN");
            } else {
                when_arms.push((cond, body));
            }
        }
        let mut end_sp = self.current_span();
        if self.at_word_pair("AT", "END") || self.at_word("END") {
            let at_sp = self.current_span();
            self.emit_syntax_error(at_sp, "syntax error, unexpected AT END");
            if !self.consume_word_pair("AT", "END") {
                let _ignored = self.consume_word("END");
            }
            let _ignored = self.parse_stmt_block(&["WHEN", "END-SEARCH"])?;
            end_sp = self.current_span();
            if self.at_word("END-SEARCH") {
                self.emit_syntax_error(end_sp, "syntax error, unexpected END-SEARCH");
                self.advance();
            }
        } else if self.at_word("END-SEARCH") {
            end_sp = self.current_span();
            self.advance();
        }
        Ok(Stmt::Search {
            mode,
            table,
            varying,
            at_end,
            when_arms,
            span: start.merge(end_sp),
        })
    }

    /// Parses `SET ...` across index, pointer, `88` condition-name, and switch forms.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SET` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_set_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut actions = Vec::new();

        while !self.at_clause_boundary(&[]) {
            if self.consume_word_pair("LAST", "EXCEPTION") {
                let _ignored = self.consume_word("TO");
                let _ignored = self.consume_word("OFF");
                actions.push(SetAction::LastExceptionOff);
                continue;
            }
            if self.consume_word("ENVIRONMENT") {
                let name = self.parse_expr()?;
                let _ignored = self.consume_word("WITH");
                let _ignored = self.consume_word("TO");
                let value = self.parse_expr()?;
                actions.push(SetAction::Environment { name, value });
                continue;
            }
            if self.consume_word("LOCALE") {
                self.reject_in_pre_cobol2002("SET LOCALE", start);
                actions.push(self.parse_set_locale_action()?);
                continue;
            }
            let mut targets = Vec::new();
            while !self.at_end_or_period()
                && !matches!(
                    self.current_word(),
                    Some("TO" | "UP" | "DOWN" | "FROM" | "ATTRIBUTE" | "ATTRIBUTES")
                )
            {
                targets.push(self.parse_data_ref()?);
            }
            if let Some(first) = targets.first().cloned()
                && let Some(act) = self.try_parse_set_screen_attribute(first)
            {
                actions.push(act);
            } else if self.consume_word("FROM") {
                self.reject_in_pre_cobol2002("SET FROM LOCALE", start);
                let _ignored = self.consume_word("LOCALE");
                let category = if self.at_clause_boundary(&[]) {
                    None
                } else {
                    self.eat_word().map(|t| t.0)
                };
                actions.push(SetAction::FromLocale { targets, category });
            } else if self.consume_word("UP") {
                let _ignored = self.consume_word("BY");
                let amount = self.parse_expr()?;
                actions.push(SetAction::StepIndex {
                    targets,
                    direction: StepDirection::Up,
                    amount,
                });
            } else if self.consume_word("DOWN") {
                let _ignored = self.consume_word("BY");
                let amount = self.parse_expr()?;
                actions.push(SetAction::StepIndex {
                    targets,
                    direction: StepDirection::Down,
                    amount,
                });
            } else if self.consume_word("TO") {
                self.parse_set_to_clause(targets, &mut actions)?;
            } else {
                break;
            }
        }

        Ok(Stmt::Set {
            actions,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the right-hand side of `SET <targets> TO ...` and appends the resulting [`SetAction`].
    ///
    /// # Arguments
    ///
    /// * `targets` - Left-hand target data references.
    /// * `actions` - Output [`SetAction`] accumulator.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_set_to_clause(
        &mut self,
        targets: Vec<DataRef>,
        actions: &mut Vec<SetAction>,
    ) -> Result<()> {
        if self.consume_word("TRUE") {
            actions.push(SetAction::ConditionState {
                targets,
                state: TruthValue::True,
            });
        } else if self.consume_word("FALSE") {
            let cur_sp = self.current_span();
            let f_sp = targets.first().map_or(cur_sp, |t| t.span);
            self.reject_in_pre_cobol2002("SET TO FALSE", f_sp);
            actions.push(SetAction::ConditionState {
                targets,
                state: TruthValue::False,
            });
        } else if self.consume_word("ON") {
            if let Some(first) = targets.first() {
                actions.push(SetAction::SwitchState {
                    switch_name: first.name.base,
                    state: TruthValue::True,
                });
            }
        } else if self.consume_word("OFF") {
            if let Some(first) = targets.first() {
                actions.push(SetAction::SwitchState {
                    switch_name: first.name.base,
                    state: TruthValue::False,
                });
            }
        } else if self.consume_word("ENTRY") {
            let entry = self.parse_expr()?;
            actions.push(SetAction::ToEntry { targets, entry });
        } else if self.at_word("FUNCTION")
            && self
                .tokens
                .get(self.pos + 2)
                .is_none_or(|t| t.kind != TokenKind::LParen)
        {
            self.advance();
            let entry = self.parse_expr()?;
            actions.push(SetAction::ToEntry { targets, entry });
        } else if self.peek_address_of_program_or_entry() {
            let _ignored = self.consume_word("ADDRESS");
            let _ignored = self.consume_word("OF");
            self.advance();
            let entry = self.parse_expr()?;
            actions.push(SetAction::ToEntry { targets, entry });
        } else {
            let value = self.parse_expr()?;
            actions.push(SetAction::ToValue { targets, value });
        }
        Ok(())
    }

    /// Parses `[category] TO {DEFAULT | USER-DEFAULT | SYSTEM-DEFAULT | expr}` after `SET LOCALE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_set_locale_action(&mut self) -> Result<SetAction> {
        let category = if self.at_word("TO") || self.at_end_or_period() {
            None
        } else {
            self.eat_word().map(|t| t.0)
        };
        let _ignored = self.consume_word("TO");
        let source = if self.consume_word("DEFAULT") {
            LocaleSourceAst::DefaultSpec(LocaleDefaultKind::Default)
        } else if self.consume_word("USER-DEFAULT") {
            LocaleSourceAst::DefaultSpec(LocaleDefaultKind::UserDefault)
        } else if self.consume_word("SYSTEM-DEFAULT") {
            LocaleSourceAst::DefaultSpec(LocaleDefaultKind::SystemDefault)
        } else {
            LocaleSourceAst::Expr(self.parse_expr()?)
        };
        Ok(SetAction::SetLocale { category, source })
    }

    /// Returns `true` when positioned at `ADDRESS [OF] {PROGRAM | ENTRY}`.
    #[must_use]
    fn peek_address_of_program_or_entry(&self) -> bool {
        if !self.peek_word_at(0, "ADDRESS") {
            return false;
        }
        let next_idx = usize::from(self.peek_word_at(1, "OF"));
        matches!(
            self.peek_word_str_at(1 + next_idx),
            Some("PROGRAM" | "ENTRY" | "FUNCTION")
        )
    }

    /// Parses file `SORT` and ISO 2002+ in-memory table `SORT`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SORT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_sort_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::SortStatement, "SORT", start);
        self.advance();
        let first_ref = self.parse_data_ref()?;
        let keys = self.parse_sort_merge_keys()?;
        let mut duplicates_in_order = TruthValue::False;
        let mut collating_sequence = None;
        let mut using_files = Vec::new();
        let mut input_proc = None;
        let mut giving_files = Vec::new();
        let mut output_proc = None;

        while !self.at_clause_boundary(&[]) {
            let _ignored = self.consume_word("WITH");
            if self.consume_word("DUPLICATES") {
                let _ignored = self.consume_word("IN");
                let _ignored = self.consume_word("ORDER");
                duplicates_in_order = TruthValue::True;
            } else if self.consume_word("COLLATING") || self.at_word("SEQUENCE") {
                let _ignored = self.consume_word("SEQUENCE");
                let _ignored = self.consume_word("IS");
                collating_sequence = self.eat_word().map(|t| t.0);
            } else if self.consume_word("USING") {
                while !self.at_clause_boundary(&["GIVING", "OUTPUT"])
                    && let Some((f, _, _)) = self.eat_word()
                {
                    using_files.push(f);
                }
            } else if self.consume_word("INPUT") {
                let _ignored = self.consume_word("PROCEDURE");
                let _ignored = self.consume_word("IS");
                input_proc = Some(self.parse_proc_range()?);
            } else if self.consume_word("GIVING") {
                while !self.at_clause_boundary(&["OUTPUT"])
                    && let Some((f, _, _)) = self.eat_word()
                {
                    giving_files.push(f);
                }
            } else if self.consume_word("OUTPUT") {
                let _ignored = self.consume_word("PROCEDURE");
                let _ignored = self.consume_word("IS");
                output_proc = Some(self.parse_proc_range()?);
            } else {
                break;
            }
        }

        let is_file_sort = !using_files.is_empty()
            || input_proc.is_some()
            || !giving_files.is_empty()
            || output_proc.is_some();
        if is_file_sort {
            Ok(Stmt::SortFile {
                sd_file: first_ref.name.base,
                keys,
                duplicates_in_order,
                collating_sequence,
                using_files,
                input_proc,
                giving_files,
                output_proc,
                span: start.merge(self.current_span()),
            })
        } else {
            self.reject_in_pre_cobol2002("table SORT", start);
            Ok(Stmt::SortTable {
                table: first_ref,
                keys,
                duplicates_in_order,
                collating_sequence,
                span: start.merge(self.current_span()),
            })
        }
    }

    /// Parses `[ON] {ASCENDING | DESCENDING} [KEY] [IS] key ...` clauses for `SORT`/`MERGE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_sort_merge_keys(&mut self) -> Result<Vec<(KeyOrder, Vec<DataRef>)>> {
        let mut keys = Vec::new();
        loop {
            let _ignored = self.consume_word("ON");
            let order = if self.consume_word("ASCENDING") {
                KeyOrder::Ascending
            } else if self.consume_word("DESCENDING") {
                KeyOrder::Descending
            } else {
                break;
            };
            let _ignored = self.consume_word("KEY");
            let _ignored = self.consume_word("IS");
            let mut key_refs = Vec::new();
            while !self.at_clause_boundary(&[
                "ON",
                "ASCENDING",
                "DESCENDING",
                "WITH",
                "DUPLICATES",
                "COLLATING",
                "SEQUENCE",
                "USING",
                "INPUT",
                "GIVING",
                "OUTPUT",
            ]) {
                key_refs.push(self.parse_data_ref()?);
            }
            keys.push((order, key_refs));
        }
        Ok(keys)
    }

    /// Parses `START file [KEY IS rel_op key] [INVALID KEY ...] [END-START]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `START` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_start_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol74("START statement", start);
        self.advance();
        let file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_START_FILE")?
        };
        let mut position = StartPositionSpec::KeyRelation;
        let mut key_rel = None;
        let mut key_length = None;
        if self.consume_word("FIRST") {
            position = StartPositionSpec::First;
        } else if self.consume_word("LAST") {
            position = StartPositionSpec::Last;
        } else if self.consume_word("KEY") {
            let _ignored = self.consume_word("IS");
            if self.consume_word("FIRST") {
                position = StartPositionSpec::First;
            } else if self.consume_word("LAST") {
                position = StartPositionSpec::Last;
            } else {
                let neg = self.consume_word("NOT");
                let base_op = self
                    .try_eat_rel_op_without_not()
                    .unwrap_or(crate::ast::proc_div::RelOp::Eq);
                let op = if neg {
                    match base_op {
                        crate::ast::proc_div::RelOp::Lt => crate::ast::proc_div::RelOp::Ge,
                        crate::ast::proc_div::RelOp::Gt => crate::ast::proc_div::RelOp::Le,
                        _ => crate::ast::proc_div::RelOp::Ne,
                    }
                } else {
                    base_op
                };
                let k = self.parse_data_ref()?;
                key_rel = Some((op, k));
            }
        }
        let _ignored = self.consume_word("WITH");
        if self.consume_any_word(&["SIZE", "LENGTH"]) {
            let _ignored = self.consume_word("IS");
            key_length = Some(self.parse_expr()?);
        }
        let handlers = self.parse_invalid_key_or_exception_handlers("END-START")?;
        let _ignored = self.consume_scope_terminator("END-START");
        Ok(Stmt::Start {
            file,
            key_rel,
            position,
            key_length,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `STOP {RUN [[WITH] {NORMAL | ERROR} [STATUS] [expr] | RETURNING expr] | literal}`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STOP` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_stop_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        if self.consume_word("ERROR") {
            return self.build_stop_error_stmt(start);
        }
        if self.at_word("THREAD") {
            return Ok(self.parse_stop_thread_stmt(start));
        }
        let kind = if self.consume_word("RUN") {
            let status = if self.consume_any_word(&["RETURNING", "GIVING"]) {
                Some(self.parse_expr()?)
            } else if self.consume_word("WITH")
                || matches!(self.current_word(), Some("ERROR" | "NORMAL"))
            {
                let is_err = self.consume_word("ERROR");
                if !is_err {
                    let _ignored = self.consume_word("NORMAL");
                }
                let _ignored = self.consume_word("STATUS");
                if self.at_clause_boundary(&[]) {
                    let code_sym = self.interner.intern(if is_err { "1" } else { "0" })?;
                    Some(Expr::Literal {
                        atom: crate::ast::data_div::ValueAtom::Integer(code_sym),
                        span: start,
                    })
                } else {
                    Some(self.parse_expr()?)
                }
            } else if !self.at_clause_boundary(&[]) {
                if let Some(sec_sym) = self.section_header_sym() {
                    let sec_sp = self.current_span();
                    let sec_orig = self
                        .interner
                        .resolve_original(sec_sym)
                        .unwrap_or("?")
                        .to_owned();
                    let kw_sp = self.peek_non_sep_at(1).map_or(sec_sp, |t| t.span);
                    self.sink.emit(coblang_diag::Diagnostic::error(
                        coblang_diag::DiagnosticCode::E0004UndefinedSymbol,
                        Some(sec_sp),
                        format!("'{sec_orig}' is not defined"),
                    ));
                    self.emit_syntax_error(kw_sp, "syntax error, unexpected SECTION");
                    None
                } else {
                    Some(self.parse_expr()?)
                }
            } else {
                None
            };
            if status.is_some() {
                self.reject_in_pre_cobol2002("STOP RUN RETURNING / WITH STATUS", start);
            }
            StopKind::Run(status)
        } else {
            let expr = self.parse_expr()?;
            let next_tok_span = self.current_span();
            StopKind::Literal {
                expr,
                next_tok_span,
            }
        };
        Ok(Stmt::Stop {
            kind,
            span: start.merge(self.current_span()),
        })
    }

    /// Desugars `STOP ERROR` into `DISPLAY "libcob: " FUNCTION TRIM(FUNCTION MODULE-SOURCE) ":<line>: error: STOP ERROR" UPON SYSERR` + `STOP RUN 1`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STOP` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn build_stop_error_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        let span = start.merge(self.current_span());
        let line_no = self.line_no_for_span(start);
        let mod_src_sym = self.interner.intern("MODULE-SOURCE")?;
        let trim_sym = self.interner.intern("TRIM")?;
        let syserr_sym = self.interner.intern("SYSERR")?;
        let one_sym = self.interner.intern("1")?;
        let mod_src_call = Expr::FunctionCall {
            name: mod_src_sym,
            syntax: crate::ast::proc_div::FunctionCallSyntax::ExplicitKeyword,
            args: Vec::new(),
            refmod: None,
            span,
        };
        let trimmed_src = Expr::FunctionCall {
            name: trim_sym,
            syntax: crate::ast::proc_div::FunctionCallSyntax::ExplicitKeyword,
            args: vec![crate::ast::proc_div::SubscriptItem::Expr(mod_src_call)],
            refmod: None,
            span,
        };
        let prefix_lit = Expr::Literal {
            atom: crate::ast::data_div::ValueAtom::String {
                bytes: Vec::from(b"libcob: ".as_slice()),
                prefix: crate::token::StringPrefix::Plain,
            },
            span,
        };
        let suffix_lit = Expr::Literal {
            atom: crate::ast::data_div::ValueAtom::String {
                bytes: format!(":{line_no}: error: STOP ERROR").into_bytes(),
                prefix: crate::token::StringPrefix::Plain,
            },
            span,
        };
        let disp = Stmt::Display {
            operands: vec![prefix_lit, trimmed_src, suffix_lit],
            upon: Some(syserr_sym),
            advancing: crate::ast::proc_div::DisplayAdvancing::AdvanceLine,
            screen_ext: None,
            handlers: EventHandlers::default(),
            span,
        };
        let stop = Stmt::Stop {
            kind: StopKind::Run(Some(Expr::Literal {
                atom: crate::ast::data_div::ValueAtom::Integer(one_sym),
                span,
            })),
            span,
        };
        Ok(Stmt::If {
            condition: crate::ast::proc_div::Condition::BooleanConst {
                value: TruthValue::True,
                span,
            },
            then_body: vec![disp, stop],
            else_body: Vec::new(),
            span,
        })
    }

    /// Parses `STRING src ... DELIMITED BY {SIZE|pat} ... INTO dst [WITH POINTER ptr] [ON OVERFLOW ...] [END-STRING]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STRING` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_string_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::StringStatement,
            "STRING",
            start,
        );
        self.advance();
        let errs_before = self.sink.error_count();
        let mut groups = Vec::new();
        while !self.at_end_or_period() && !self.at_word("INTO") && !self.at_word("END-STRING") {
            let mut sources = Vec::new();
            while !self.at_end_or_period()
                && !matches!(
                    self.current_word(),
                    Some("DELIMITED" | "INTO" | "END-STRING")
                )
            {
                sources.push(self.parse_expr()?);
            }
            let delim_sp = self.current_span();
            let had_delimited = self.consume_word("DELIMITED");
            let delimiter = if had_delimited {
                let _ignored = self.consume_word("BY");
                if self.consume_word("SIZE") {
                    None
                } else {
                    Some(self.parse_expr()?)
                }
            } else {
                None
            };
            if sources.is_empty() {
                let msg = if groups.is_empty() {
                    "syntax error, unexpected DELIMITED"
                } else {
                    "syntax error, unexpected DELIMITED, expecting INTO"
                };
                self.emit_syntax_error(delim_sp, msg);
                continue;
            }
            groups.push(StringSourceGroup { sources, delimiter });
        }
        let prior_err = if self.sink.error_count() > errs_before {
            crate::parser::stmt_diag::PriorErrorState::AlreadyErrored
        } else {
            crate::parser::stmt_diag::PriorErrorState::Clean
        };
        let into = self.parse_string_into_clause(start, prior_err)?;
        let _ignored = self.consume_word("WITH");
        let pointer = if self.consume_word("POINTER") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let handlers = self.parse_event_handlers("OVERFLOW", "END-STRING")?;
        let _ignored = self.consume_scope_terminator("END-STRING");
        for grp in &groups {
            if let Some((h_sym, h_sp)) = self.first_handle_in_exprs(&grp.sources) {
                self.emit_handle_not_allowed(h_sym, h_sp);
                return Ok(Stmt::Continue {
                    after_seconds: None,
                    span: start.merge(self.current_span()),
                });
            }
        }
        if let Some(h_sym) = self.handle_sym_in_dref(&into) {
            self.emit_handle_not_allowed(h_sym, into.span);
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        Ok(Stmt::StringVerb {
            groups,
            into,
            pointer,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the mandatory `INTO target` clause of `STRING` with recovery diagnostics.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STRING` verb.
    /// * `prior_err` - Whether an earlier `DELIMITED` group already emitted a diagnostic.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_string_into_clause(
        &mut self,
        start: SourceSpan,
        prior_err: crate::parser::stmt_diag::PriorErrorState,
    ) -> Result<DataRef> {
        if self.consume_word("INTO") {
            if !self.at_clause_boundary(&["WITH", "POINTER", "ON", "OVERFLOW", "NOT", "END-STRING"])
            {
                return self.parse_data_ref();
            }
            self.emit_syntax_error(
                self.current_span(),
                "syntax error, unexpected END-STRING, expecting class-name or SELF or SUPER or Identifier",
            );
        } else if prior_err == crate::parser::stmt_diag::PriorErrorState::Clean {
            self.emit_syntax_error(
                self.current_span(),
                "syntax error, unexpected END-STRING, expecting INTO",
            );
        }
        let miss = self.interner.intern("__MISSING_STRING_INTO")?;
        Ok(DataRef {
            modifier: DataRefModifier::Plain,
            name: QualifiedName {
                base: miss,
                qualifiers: Vec::new(),
                span: start,
            },
            subscripts: Vec::new(),
            refmod: None,
            span: start,
        })
    }

    /// Parses `SUBTRACT [CORR] a ... FROM b ... [GIVING dst ...] [ON SIZE ERROR ...] [END-SUBTRACT]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SUBTRACT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_subtract_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mode = if self.consume_any_word(&["CORRESPONDING", "CORR"]) {
            CorrespondingMode::Corresponding
        } else if self.consume_word("TABLE") {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(start),
                String::from("SUBTRACT TABLE is not implemented"),
            ));
            CorrespondingMode::Table
        } else {
            CorrespondingMode::Standard
        };
        let mut subtrahends = Vec::new();
        while !self.at_end_or_period() && !self.at_word("FROM") {
            subtrahends.push(self.parse_expr()?);
        }
        let _ignored = self.consume_word("FROM");
        let mut from_giving_minuend = None;
        let mut from_targets = Vec::new();
        if self.lookahead_has_giving_before_end() {
            from_giving_minuend = Some(self.parse_expr()?);
        } else {
            from_targets = self.parse_rounded_targets(&["GIVING", "SIZE", "END-SUBTRACT"])?;
        }
        let giving_targets = if self.consume_word("GIVING") {
            self.parse_rounded_targets(&["SIZE", "END-SUBTRACT"])?
        } else {
            Vec::new()
        };
        let size_error = self.parse_size_error_handlers("END-SUBTRACT")?;
        let _ignored = self.consume_scope_terminator("END-SUBTRACT");
        Ok(Stmt::Subtract {
            mode,
            subtrahends,
            from_giving_minuend,
            from_targets,
            giving_targets,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `TERMINATE report ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `TERMINATE` verb.
    fn parse_terminate_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReportWriter,
            "TERMINATE",
            start,
        );
        self.advance();
        let mut reports = Vec::new();
        while !self.at_clause_boundary(&[])
            && let Some((r, _, _)) = self.eat_word()
        {
            reports.push(r);
        }
        Stmt::Terminate {
            reports,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `TRANSFORM target [CHARACTERS] FROM from-alpha TO to-alpha`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `TRANSFORM` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_transform_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let bad_target = if self.at_word("FUNCTION")
            || matches!(
                self.peek().kind,
                TokenKind::Word { sym, .. }
                    if self.is_active_bare_function(sym)
                        && !self.peek_word_at(1, "IN")
                        && !self.peek_word_at(1, "OF")
            ) {
            let err_sp = self.current_span();
            let _ignored = self.parse_expr()?;
            Some((
                err_sp,
                "syntax error, unexpected intrinsic function name, expecting class-name or SELF or SUPER or Identifier",
            ))
        } else if matches!(
            self.peek().kind,
            TokenKind::StringLit { .. }
                | TokenKind::IntegerLit(_)
                | TokenKind::DecimalLit { .. }
                | TokenKind::FloatLit(_)
        ) {
            let err_sp = self.current_span();
            self.advance();
            Some((
                err_sp,
                "syntax error, unexpected Literal, expecting class-name or SELF or SUPER or Identifier",
            ))
        } else {
            None
        };
        if let Some((err_sp, msg)) = bad_target {
            self.emit_syntax_error(err_sp, msg);
            let _ignored = self.consume_word("CHARACTERS");
            let _ignored = self.consume_word("FROM");
            let _ignored = self.parse_expr()?;
            let _ignored = self.consume_word("TO");
            let _ignored = self.parse_expr()?;
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        let target = self.parse_data_ref()?;
        let _ignored = self.consume_word("CHARACTERS");
        let _ignored = self.consume_word("FROM");
        let from = self.parse_expr()?;
        let _ignored = self.consume_word("TO");
        let to = self.parse_expr()?;
        Ok(Stmt::Transform {
            target,
            from,
            to,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `UNLOCK file [RECORD | RECORDS]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `UNLOCK` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_unlock_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol2002("UNLOCK statement", start);
        self.advance();
        let file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_UNLOCK")?
        };
        let _ignored = self.consume_any_word(&["RECORD", "RECORDS"]);
        Ok(Stmt::Unlock {
            file,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `UNSTRING src [DELIMITED BY ...] INTO ... [WITH POINTER p] [TALLYING IN t] [ON OVERFLOW ...] [END-UNSTRING]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `UNSTRING` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_unstring_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::UnstringStatement,
            "UNSTRING",
            start,
        );
        self.advance();
        if self.at_word("DELIMITED") || self.at_word("INTO") {
            return self.recover_missing_unstring_source(start);
        }
        let src_expr = self.parse_expr()?;
        let (source, pre_move_expr) = self.materialize_unstring_source(src_expr)?;
        let mut delimiters = Vec::new();
        if self.consume_word("DELIMITED") {
            let _ignored = self.consume_word("BY");
            loop {
                let all_occurrences = if self.consume_word("ALL") {
                    DuplicateMatchMode::AllRepeated
                } else {
                    DuplicateMatchMode::Single
                };
                let pattern = self.parse_expr()?;
                delimiters.push(UnstringDelimiter {
                    all_occurrences,
                    pattern,
                });
                if !self.consume_word("OR") {
                    break;
                }
            }
        }
        let targets = self.parse_unstring_into_targets()?;
        let mut pointer = None;
        let mut tallying = None;
        loop {
            let _ignored = self.consume_word("WITH");
            if self.consume_word("POINTER") {
                pointer = Some(self.parse_data_ref()?);
            } else if self.consume_word("TALLYING") {
                let _ignored = self.consume_word("IN");
                tallying = Some(self.parse_data_ref()?);
            } else {
                break;
            }
        }
        let handlers = self.parse_event_handlers("OVERFLOW", "END-UNSTRING")?;
        let _ignored = self.consume_scope_terminator("END-UNSTRING");
        let end_span = start.merge(self.current_span());
        let unstr = Stmt::Unstring {
            source: source.clone(),
            delimiters,
            targets,
            pointer,
            tallying,
            handlers,
            span: end_span,
        };
        if let Some(expr) = pre_move_expr {
            let mv = Stmt::Move {
                mode: CorrespondingMode::Standard,
                source: expr,
                targets: vec![source],
                span: end_span,
            };
            Ok(Stmt::If {
                condition: crate::ast::proc_div::Condition::BooleanConst {
                    value: TruthValue::True,
                    span: end_span,
                },
                then_body: vec![mv, unstr],
                else_body: Vec::new(),
                span: end_span,
            })
        } else {
            Ok(unstr)
        }
    }

    /// Emits an error and returns a placeholder `Stmt::Unstring` when the source operand is omitted.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `UNSTRING` verb.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning errors.
    fn recover_missing_unstring_source(&mut self, start: SourceSpan) -> Result<Stmt> {
        let kw = self.current_word().unwrap_or("DELIMITED");
        let kw_owned = String::from(kw);
        self.emit_syntax_error(
            self.current_span(),
            &format!("syntax error, unexpected {kw_owned}"),
        );
        self.skip_malformed_unstring_tail();
        let _ignored = self.consume_scope_terminator("END-UNSTRING");
        let miss = self.interner.intern("__MISSING_UNSTRING_SRC")?;
        Ok(Stmt::Unstring {
            source: DataRef {
                modifier: DataRefModifier::Plain,
                name: QualifiedName {
                    base: miss,
                    qualifiers: Vec::new(),
                    span: start,
                },
                subscripts: Vec::new(),
                refmod: None,
                span: start,
            },
            delimiters: Vec::new(),
            targets: Vec::new(),
            pointer: None,
            tallying: None,
            handlers: EventHandlers::default(),
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the mandatory `INTO target [DELIMITER IN d] [COUNT IN c] ...` list of `UNSTRING`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_unstring_into_targets(&mut self) -> Result<Vec<UnstringTarget>> {
        let mut targets = Vec::new();
        if self.consume_word("INTO") {
            let stop = [
                "WITH",
                "POINTER",
                "TALLYING",
                "ON",
                "OVERFLOW",
                "NOT",
                "END-UNSTRING",
            ];
            if self.at_clause_boundary(&stop) {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected END-UNSTRING, expecting class-name or SELF or SUPER or Identifier",
                );
            }
            while !self.at_clause_boundary(&stop) {
                let into = self.parse_data_ref()?;
                let delimiter_in = if self.consume_word("DELIMITER") {
                    let _ignored = self.consume_word("IN");
                    Some(self.parse_data_ref()?)
                } else {
                    None
                };
                let count_in = if self.consume_word("COUNT") {
                    let _ignored = self.consume_word("IN");
                    Some(self.parse_data_ref()?)
                } else {
                    None
                };
                targets.push(UnstringTarget {
                    into,
                    delimiter_in,
                    count_in,
                });
            }
        } else {
            let bad_msg = if self.at_word("DELIMITED") {
                "syntax error, unexpected DELIMITED, expecting INTO"
            } else {
                "syntax error, unexpected Identifier, expecting INTO"
            };
            self.emit_syntax_error(self.current_span(), bad_msg);
            self.skip_malformed_unstring_tail();
        }
        Ok(targets)
    }

    /// Returns `(source_ref, optional_pre_move_expr)` for an `UNSTRING` source expression.
    ///
    /// # Arguments
    ///
    /// * `src_expr` - Parsed `UNSTRING` source expression.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn materialize_unstring_source(&mut self, src_expr: Expr) -> Result<(DataRef, Option<Expr>)> {
        if let Expr::Data(d) = src_expr {
            return Ok((d, None));
        }
        let span = src_expr.span();
        let idx = self.synth_ws_entries.len();
        let tmp_sym = self.interner.intern(&format!("__UNSTRING_SRC_{idx}"))?;
        let byte_len = self.estimate_expr_char_len(&src_expr).max(1);
        let pic_sym = self.interner.intern(&format!("X({byte_len})"))?;
        let (value_clause, pre_move) = if let Expr::Literal { atom, .. } = &src_expr {
            (
                Some(crate::ast::data_div::ValueClause {
                    values: vec![crate::ast::data_div::ValueRange {
                        low: atom.clone(),
                        high: None,
                        span,
                    }],
                    false_value: None,
                    span,
                }),
                None,
            )
        } else {
            (None, Some(src_expr))
        };
        self.synth_ws_entries.push(crate::ast::data_div::DataEntry {
            level: coblang_common::LevelNumber::Independent77,
            name: crate::ast::data_div::DataEntryName::Named(tmp_sym),
            redefines: None,
            renames: None,
            picture: Some((pic_sym, span)),
            usage: None,
            sign: None,
            occurs: None,
            sync: crate::ast::data_div::SyncAlignment::Unsynchronized,
            justified: crate::ast::data_div::JustificationMode::StandardLeft,
            blank_when_zero: crate::ast::data_div::BlankWhenZeroMode::Normal,
            value: value_clause,
            flags: crate::ast::data_div::StorageLinkageFlags::default(),
            clause_counts: crate::ast::data_div::DataClauseCounts::default(),
            span,
        });
        let tmp_ref = DataRef {
            modifier: DataRefModifier::Plain,
            name: QualifiedName {
                base: tmp_sym,
                qualifiers: Vec::new(),
                span,
            },
            subscripts: Vec::new(),
            refmod: None,
            span,
        };
        Ok((tmp_ref, pre_move))
    }

    /// Estimates the byte length of a string literal or string-returning intrinsic expression.
    ///
    /// # Arguments
    ///
    /// * `expr` - Source expression to measure.
    #[must_use]
    fn estimate_expr_char_len(&self, expr: &Expr) -> u32 {
        match expr {
            Expr::Literal {
                atom: crate::ast::data_div::ValueAtom::String { bytes, .. },
                ..
            } => u32::try_from(bytes.len()).unwrap_or(1),
            Expr::Data(d) => {
                if let Some(rm) = &d.refmod
                    && let Some(Expr::Literal {
                        atom: crate::ast::data_div::ValueAtom::Integer(s),
                        ..
                    }) = rm.length.as_deref()
                    && let Ok(n) = self.sym_str(*s).parse::<u32>()
                {
                    return n;
                }
                self.data_item_sizes
                    .get(&d.name.base)
                    .copied()
                    .unwrap_or(256)
            }
            Expr::FunctionCall { args, .. } => args
                .first()
                .and_then(|a| {
                    if let crate::ast::proc_div::SubscriptItem::Expr(inner) = a {
                        Some(self.estimate_expr_char_len(inner))
                    } else {
                        None
                    }
                })
                .unwrap_or(256),
            Expr::Binary {
                op: crate::ast::proc_div::BinaryOp::Concat,
                lhs,
                rhs,
                ..
            } => self
                .estimate_expr_char_len(lhs)
                .saturating_add(self.estimate_expr_char_len(rhs)),
            _ => 256,
        }
    }

    /// Parses `VALIDATE target ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `VALIDATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_validate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ValidateStatement,
            "VALIDATE",
            start,
        );
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            targets.push(self.parse_data_ref()?);
        }
        Ok(Stmt::Validate {
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `WRITE record [FROM src] [{BEFORE|AFTER} ADVANCING ...] [AT EOP / INVALID KEY ...] [END-WRITE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `WRITE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_write_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let target_mode = if self.consume_word("FILE") {
            self.reject_in_pre_cobol2002("WRITE FILE", start);
            WriteTargetMode::FileName
        } else {
            WriteTargetMode::RecordName
        };
        let record = self.parse_data_ref()?;
        let from = if self.consume_word("FROM") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let mut advancing = None;
        while !self.at_clause_boundary(&["AT", "END-OF-PAGE", "EOP", "INVALID", "NOT", "END-WRITE"])
        {
            if matches!(self.current_word(), Some("BEFORE" | "AFTER")) {
                let side = if self.consume_word("BEFORE") {
                    BoundSide::Before
                } else {
                    let _ignored = self.consume_word("AFTER");
                    BoundSide::After
                };
                let _ignored = self.consume_word("ADVANCING");
                let amt = self.parse_expr()?;
                let _ignored = self.consume_any_word(&["LINE", "LINES"]);
                advancing = Some((side, amt));
            } else if self.consume_word("RETRY") {
                let _ignored = self.parse_retry_phrase(&[
                    "BEFORE",
                    "AFTER",
                    "WITH",
                    "NO",
                    "LOCK",
                    "AT",
                    "END-OF-PAGE",
                    "EOP",
                    "INVALID",
                    "NOT",
                    "END-WRITE",
                ])?;
            } else if self.consume_any_word(&["WITH", "NO", "LOCK"]) {
                // Consume WRITE locking options.
            } else {
                break;
            }
        }
        let (handler_kind, handlers) = self.parse_write_handlers()?;
        let _ignored = self.consume_scope_terminator("END-WRITE");
        Ok(Stmt::Write {
            record,
            target_mode,
            from,
            advancing,
            handler_kind,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `XML GENERATE ...` or `XML PARSE ... [END-XML]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `XML` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_xml_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol2002("XML statement", start);
        self.advance();
        if self.consume_word("GENERATE") {
            self.parse_xml_generate_stmt(start)
        } else {
            self.parse_xml_parse_stmt(start)
        }
    }

    /// Parses `XML GENERATE` clauses following the `GENERATE` keyword.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `XML` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_xml_generate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        let destination = self.parse_data_ref()?;
        let _ignored = self.consume_word("FROM");
        let source = self.parse_markup_source_ref()?;
        let mut count_in = None;
        let mut encoding = None;
        let mut xml_declaration = XmlDeclPresence::Omit;
        let mut attributes = XmlAttrPresence::ElementsOnly;
        let mut namespace = None;
        let mut namespace_prefix = None;
        let mut name_mappings = Vec::new();
        let mut type_mappings = Vec::new();
        let mut suppress_clauses = Vec::new();
        let stop = &[
            "COUNT",
            "WITH",
            "ENCODING",
            "XML-DECLARATION",
            "ATTRIBUTES",
            "NAMESPACE",
            "NAMESPACE-PREFIX",
            "NAME",
            "TYPE",
            "SUPPRESS",
            "ON",
            "EXCEPTION",
            "NOT",
            "END-XML",
        ];
        while !self.at_markup_boundary(&["ON", "EXCEPTION", "NOT", "END-XML"]) {
            if self.consume_word("WITH") {
                // Optional noise word preceding ENCODING / XML-DECLARATION / ATTRIBUTES.
            } else if self.consume_word("COUNT") {
                let _ignored = self.consume_word("IN");
                count_in = Some(self.parse_data_ref()?);
            } else if self.consume_word("ENCODING") {
                let _ignored = self.consume_word("IS");
                encoding = Some(Box::new(self.parse_expr()?));
            } else if self.consume_word("XML-DECLARATION") {
                xml_declaration = XmlDeclPresence::Include;
            } else if self.consume_word("ATTRIBUTES") {
                attributes = XmlAttrPresence::WithAttributes;
            } else if self.consume_word("NAMESPACE") {
                let _ignored = self.consume_word("IS");
                namespace = Some(Box::new(self.parse_expr()?));
            } else if self.consume_word("NAMESPACE-PREFIX") {
                let _ignored = self.consume_word("IS");
                namespace_prefix = Some(Box::new(self.parse_expr()?));
            } else if self.consume_word("NAME") {
                let _ignored = self.consume_word("OF");
                self.parse_markup_name_clauses(stop, &mut name_mappings)?;
            } else if self.consume_word("TYPE") {
                let _ignored = self.consume_word("OF");
                self.parse_xml_type_clauses(stop, &mut type_mappings)?;
            } else if self.consume_word("SUPPRESS") {
                self.parse_markup_suppress_clauses(stop, &mut suppress_clauses)?;
            } else {
                self.advance();
            }
        }
        let handlers = self.parse_event_handlers("EXCEPTION", "END-XML")?;
        let _ignored = self.consume_word("END-XML");
        let end_span = self.current_span();
        Ok(Stmt::XmlGenerate {
            destination,
            source,
            count_in,
            encoding,
            xml_declaration,
            attributes,
            namespace,
            namespace_prefix,
            name_mappings,
            type_mappings,
            suppress_clauses,
            handlers,
            end_span,
            span: start.merge(end_span),
        })
    }

    /// Parses `XML PARSE` clauses following the `XML` keyword.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `XML` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_xml_parse_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        let _ignored = self.consume_word("PARSE");
        let source = self.parse_expr()?;
        let mut encoding = None;
        let mut returning_national = XmlNationalReturn::Alphanumeric;
        let mut validating = None;
        let mut validating_kind = XmlValidatingTargetKind::BufferOrMnemonic;
        while !self.at_clause_boundary(&["ON", "EXCEPTION", "NOT", "END-XML"]) {
            if self.consume_word("PROCESSING") {
                let _ignored = self.consume_word("PROCEDURE");
                break;
            } else if self.consume_word("PROCEDURE") {
                break;
            } else if self.consume_word("WITH") {
                // Optional noise word preceding ENCODING / VALIDATING.
            } else if self.consume_word("ENCODING") {
                let _ignored = self.consume_word("IS");
                encoding = Some(self.parse_expr()?);
            } else if self.consume_word("RETURNING") {
                if self.consume_word("NATIONAL") {
                    returning_national = XmlNationalReturn::National;
                }
            } else if self.consume_word("VALIDATING") {
                let _ignored = self.consume_word("WITH");
                validating_kind = if self.consume_word("FILE") {
                    XmlValidatingTargetKind::ExplicitFile
                } else {
                    XmlValidatingTargetKind::BufferOrMnemonic
                };
                validating = Some(self.parse_expr()?);
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_word("IS");
        let processing_proc = self.parse_proc_range()?;
        let handlers = self.parse_event_handlers("EXCEPTION", "END-XML")?;
        let _ignored = self.consume_word("END-XML");
        Ok(Stmt::XmlParse {
            source,
            encoding,
            returning_national,
            validating,
            validating_kind,
            processing_proc,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the `FROM` record data reference of `XML GENERATE` / `JSON GENERATE`, rejecting `FUNCTION`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_markup_source_ref(&mut self) -> Result<DataRef> {
        if self.at_word("FUNCTION") {
            let err_sp = self.current_span();
            self.emit_syntax_error(err_sp, "unexpected intrinsic function name");
            let _ignored = self.parse_expr()?;
            let sym = self.interner.intern("__INVALID_MARKUP_SRC")?;
            return Ok(DataRef {
                modifier: DataRefModifier::Plain,
                name: QualifiedName {
                    base: sym,
                    qualifiers: Vec::new(),
                    span: err_sp,
                },
                subscripts: Vec::new(),
                refmod: None,
                span: err_sp,
            });
        }
        self.parse_data_ref()
    }

    /// Returns `true` when at sentence end, `stop_words`, or a statement/block boundary other than `SUPPRESS`/`WHEN`/`TYPE`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause-stopping keywords recognized at the current markup nesting level.
    fn at_markup_boundary(&mut self, stop_words: &[&str]) -> bool {
        self.skip_separators();
        if self.at_end_or_period() {
            return true;
        }
        if let Some(w) = self.current_word() {
            if stop_words.contains(&w) {
                return true;
            }
            if matches!(w, "SUPPRESS" | "WHEN" | "TYPE") {
                return false;
            }
            return is_verb_starter(Some(w))
                || is_block_terminator_word(w)
                || self.at_paragraph_header()
                || self.at_section_header();
        }
        false
    }

    /// Parses one or more `item [IS] {literal | OMITTED}` entries inside `NAME [OF]`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`MarkupNameClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_markup_name_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<MarkupNameClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let target = self.parse_data_ref()?;
            let _ignored = self.consume_word("IS");
            let (override_name, end_sp) = if self.consume_word("OMITTED") {
                (MarkupNameTarget::Omitted, self.current_span())
            } else if let Some((sym, sp)) = self.eat_any_word_or_string_sym() {
                (MarkupNameTarget::Literal(sym), sp)
            } else {
                break;
            };
            let span = target.span.merge(end_sp);
            out.push(MarkupNameClause {
                target,
                override_name,
                span,
            });
        }
        Ok(())
    }

    /// Parses one or more `item [IS] {ATTRIBUTE | ELEMENT | CONTENT}` entries inside `TYPE [OF]`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`XmlTypeClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_xml_type_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<XmlTypeClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let target = self.parse_data_ref()?;
            let _ignored = self.consume_word("IS");
            let end_sp = self.current_span();
            let node_type = if self.consume_word("ATTRIBUTE") {
                XmlNodeTypeClause::Attribute
            } else if self.consume_word("CONTENT") {
                XmlNodeTypeClause::Content
            } else {
                let _ignored = self.consume_word("ELEMENT");
                XmlNodeTypeClause::Element
            };
            let span = target.span.merge(end_sp);
            out.push(XmlTypeClause {
                target,
                node_type,
                span,
            });
        }
        Ok(())
    }

    /// Parses one or more `SUPPRESS` subclauses (`EVERY ...`, `WHEN ...`, or `item [WHEN ...]`).
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`MarkupSuppressClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_markup_suppress_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<MarkupSuppressClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let sub_start = self.current_span();
            if self.consume_word("WHEN") {
                let conditions = self.parse_markup_suppress_conds();
                out.push(MarkupSuppressClause {
                    subject: MarkupSuppressSubject::Generic {
                        category: MarkupSuppressGenericKind::Any,
                        node_kind: MarkupSuppressNodeKind::Any,
                    },
                    conditions,
                    span: sub_start.merge(self.current_span()),
                });
            } else if self.consume_word("EVERY") {
                let category = if self.consume_word("NUMERIC") {
                    MarkupSuppressGenericKind::Numeric
                } else if self.consume_word("NONNUMERIC") {
                    MarkupSuppressGenericKind::Nonnumeric
                } else {
                    MarkupSuppressGenericKind::Any
                };
                let node_kind = if self.consume_word("ELEMENT") {
                    MarkupSuppressNodeKind::Element
                } else if self.consume_word("ATTRIBUTE") {
                    MarkupSuppressNodeKind::Attribute
                } else if self.consume_word("CONTENT") {
                    MarkupSuppressNodeKind::Content
                } else {
                    MarkupSuppressNodeKind::Any
                };
                let conditions = if self.consume_word("WHEN") {
                    self.parse_markup_suppress_conds()
                } else {
                    Vec::new()
                };
                out.push(MarkupSuppressClause {
                    subject: MarkupSuppressSubject::Generic {
                        category,
                        node_kind,
                    },
                    conditions,
                    span: sub_start.merge(self.current_span()),
                });
            } else {
                let target = self.parse_markup_source_ref()?;
                let conditions = if self.consume_word("WHEN") {
                    self.parse_markup_suppress_conds()
                } else {
                    Vec::new()
                };
                let span = target.span.merge(self.current_span());
                out.push(MarkupSuppressClause {
                    subject: MarkupSuppressSubject::Field(target),
                    conditions,
                    span,
                });
            }
        }
        Ok(())
    }

    /// Parses `[OR]`-separated figurative predicates after `SUPPRESS ... WHEN`.
    fn parse_markup_suppress_conds(&mut self) -> Vec<MarkupSuppressCond> {
        let mut conds = Vec::new();
        loop {
            let cond = match self.current_word() {
                Some("ZERO" | "ZEROS" | "ZEROES") => Some(MarkupSuppressCond::Zero),
                Some("SPACE" | "SPACES") => Some(MarkupSuppressCond::Space),
                Some("LOW-VALUE" | "LOW-VALUES") => Some(MarkupSuppressCond::LowValue),
                Some("HIGH-VALUE" | "HIGH-VALUES") => Some(MarkupSuppressCond::HighValue),
                _ => None,
            };
            if let Some(c) = cond {
                self.advance();
                conds.push(c);
                if !self.consume_word("OR") {
                    break;
                }
            } else {
                break;
            }
        }
        conds
    }

    /// Parses `CONVERTING item TO/FROM [JSON] BOOLEAN [USING cond]` entries on `JSON`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`JsonBoolClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_json_converting_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<JsonBoolClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let target = self.parse_data_ref()?;
            let _ignored = self.consume_any_word(&["TO", "FROM"]);
            let _ignored = self.consume_word("JSON");
            let _ignored = self.consume_word("BOOLEAN");
            let (cond_sym, false_sym) = if self.consume_any_word(&["USING", "WHEN"]) {
                let c = self.eat_any_word_or_string_sym().map(|p| p.0);
                let f = if self.consume_word("AND") {
                    self.eat_any_word_or_string_sym().map(|p| p.0)
                } else {
                    None
                };
                (c, f)
            } else {
                (None, None)
            };
            let span = target.span.merge(self.current_span());
            out.push(JsonBoolClause {
                target,
                cond_sym,
                false_sym,
                span,
            });
            let _ignored = self.consume_word("ALSO");
        }
        Ok(())
    }

    /// Parses one or more `target [ROUNDED [MODE IS m]]` destinations until `stop_words` or next verb.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_rounded_targets(&mut self, stop_words: &[&str]) -> Result<Vec<RoundedTarget>> {
        let mut out = Vec::new();
        while !self.at_clause_boundary(stop_words)
            && !matches!(self.current_word(), Some("ON" | "NOT"))
        {
            out.push(self.parse_single_rounded_target()?);
        }
        Ok(out)
    }

    /// Parses a single `target [ROUNDED [MODE IS mode-sym]]`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_single_rounded_target(&mut self) -> Result<RoundedTarget> {
        self.skip_separators();
        let target = if matches!(self.peek().kind, TokenKind::StringLit { .. }) {
            let sp = self.current_span();
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0008TypeMismatch,
                Some(sp),
                String::from("literal is not a numeric or numeric-edited name"),
            ));
            self.advance();
            let dummy = self.interner.intern("__INVALID_RESERVED_TARGET")?;
            DataRef {
                modifier: DataRefModifier::Plain,
                name: QualifiedName {
                    base: dummy,
                    qualifiers: Vec::new(),
                    span: sp,
                },
                subscripts: Vec::new(),
                refmod: None,
                span: sp,
            }
        } else {
            self.parse_data_ref()?
        };
        let rounding = if self.consume_word("ROUNDED") {
            let mode = if self.consume_word("MODE") {
                self.reject_in_pre_cobol2002("ROUNDED MODE", target.span);
                let _ignored = self.consume_word("IS");
                self.eat_word().map(|t| t.0)
            } else {
                None
            };
            RoundingSpec::Rounded(mode)
        } else {
            RoundingSpec::Unrounded
        };
        Ok(RoundedTarget { target, rounding })
    }

    /// Parses `[ON] SIZE ERROR ... [NOT [ON] SIZE ERROR ...]` handlers.
    ///
    /// # Arguments
    ///
    /// * `end_kw` - Explicit scope terminator (`"END-ADD"`, `"END-COMPUTE"`, etc.).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_size_error_handlers(&mut self, end_kw: &str) -> Result<SizeErrorHandlers> {
        let ev = self.parse_generic_event_handlers(&["SIZE"], end_kw)?;
        Ok(SizeErrorHandlers {
            on_size_error: ev.on_event,
            not_on_size_error: ev.not_on_event,
        })
    }

    /// Parses `[ON] <event_kw> ... [NOT [ON] <event_kw> ...]` (`EXCEPTION` or `OVERFLOW`).
    ///
    /// # Arguments
    ///
    /// * `event_kw` - `"EXCEPTION"` or `"OVERFLOW"`.
    /// * `end_kw` - Scope terminator keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_event_handlers(&mut self, event_kw: &str, end_kw: &str) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&[event_kw], end_kw)
    }

    /// Parses `CALL` `ON EXCEPTION` / `ON OVERFLOW` / `NOT ON EXCEPTION` handlers.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_call_handlers(&mut self) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&["EXCEPTION", "OVERFLOW"], "END-CALL")
    }

    /// Parses `READ` / `RETURN` `[AT] END` and `INVALID KEY` handlers.
    ///
    /// # Arguments
    ///
    /// * `end_kw` - `"END-READ"` or `"END-RETURN"`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_read_or_return_handlers(&mut self, end_kw: &str) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&["END", "INVALID"], end_kw)
    }

    /// Parses `INVALID KEY` / `NOT INVALID KEY` handlers.
    ///
    /// # Arguments
    ///
    /// * `end_kw` - Scope terminator keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_invalid_key_or_exception_handlers(&mut self, end_kw: &str) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&["INVALID", "EXCEPTION"], end_kw)
    }

    /// Parses `WRITE` `[AT] END-OF-PAGE` / `EOP` / `INVALID KEY` handlers alongside their kind.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_write_handlers(&mut self) -> Result<(WriteHandlerKind, EventHandlers)> {
        let kind = if self.at_event_offset(0, &["END-OF-PAGE", "EOP"])
            || (self.at_word("NOT") && self.at_event_offset(1, &["END-OF-PAGE", "EOP"]))
        {
            WriteHandlerKind::EndOfPage
        } else if self.at_event_offset(0, &["INVALID"])
            || (self.at_word("NOT") && self.at_event_offset(1, &["INVALID"]))
        {
            WriteHandlerKind::InvalidKey
        } else {
            WriteHandlerKind::None
        };
        let handlers =
            self.parse_generic_event_handlers(&["END-OF-PAGE", "EOP", "INVALID"], "END-WRITE")?;
        Ok((kind, handlers))
    }

    /// Parses `[ON|AT] <event_kws> [ERROR|KEY] ...` and `NOT [ON|AT] <event_kws> [ERROR|KEY] ...`.
    ///
    /// # Arguments
    ///
    /// * `event_kws` - Event trigger keywords (e.g. `&["SIZE"]`, `&["END", "INVALID"]`).
    /// * `end_kw` - Enclosing verb scope terminator.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_generic_event_handlers(
        &mut self,
        event_kws: &[&str],
        end_kw: &str,
    ) -> Result<EventHandlers> {
        let mut h = EventHandlers::default();
        let mut stop_for_not: Vec<&str> = event_kws.to_vec();
        stop_for_not.extend_from_slice(&["AT", "ON", end_kw]);
        let mut order = NotHandlerOrder::NoneYet;
        loop {
            if self.at_word("NOT") && self.at_event_offset(1, event_kws) {
                let not_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("NOT conditional exception handler", not_sp);
                let _ignored = self.consume_any_word(&["ON", "AT"]);
                let _ignored = self.consume_any_word(event_kws);
                let _ignored = self.consume_any_word(&["ERROR", "KEY"]);
                if order == NotHandlerOrder::NoneYet {
                    order = NotHandlerOrder::NotSeenFirst;
                }
                h.not_on_event = self.parse_stmt_block(&stop_for_not)?;
            } else if self.at_event_offset(0, event_kws) {
                let _ignored = self.consume_any_word(&["ON", "AT"]);
                let _ignored = self.consume_any_word(event_kws);
                let _ignored = self.consume_any_word(&["ERROR", "KEY"]);
                h.on_event = self.parse_stmt_block(&[end_kw, "NOT"])?;
                if order == NotHandlerOrder::NotSeenFirst
                    && self.dialect.base_dialect == coblang_common::Dialect::Cobol85
                    && !self.is_explicitly_relaxed()
                {
                    let msg = if event_kws.contains(&"END-OF-PAGE") {
                        "NOT AT END-OF-PAGE before AT END-OF-PAGE does not conform to COBOL 85"
                    } else {
                        "NOT EXCEPTION before EXCEPTION does not conform to COBOL 85"
                    };
                    self.sink.emit(coblang_diag::Diagnostic::error(
                        coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                        Some(self.current_span()),
                        String::from(msg),
                    ));
                }
                order = NotHandlerOrder::OnSeen;
            } else {
                break;
            }
        }
        Ok(h)
    }

    /// Checks whether token `offset` starts `[ON|AT] <event_kws>`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Token lookahead offset (`0` for positive, `1` after `NOT`).
    /// * `event_kws` - Permitted event keywords.
    #[must_use]
    pub(crate) fn at_event_offset(&self, offset: usize, event_kws: &[&str]) -> bool {
        let Some(first) = self.peek_word_str_at(offset) else {
            return false;
        };
        event_kws.contains(&first)
            || (matches!(first, "ON" | "AT")
                && self
                    .peek_word_str_at(offset + 1)
                    .is_some_and(|second| event_kws.contains(&second)))
    }

    /// Returns `true` when positioned at `READY TRACE` or `RESET TRACE`.
    #[must_use]
    pub(crate) fn at_trace_stmt_start(&self) -> bool {
        matches!(self.current_word(), Some("READY" | "RESET")) && self.peek_word_at(1, "TRACE")
    }

    /// Returns the canonical uppercase keyword string and [`coblang_common::SymbolId`] of the next non-separator `Word` token.
    #[must_use]
    fn current_word_and_sym(&self) -> Option<(&str, coblang_common::SymbolId)> {
        let tok = self.peek_non_sep_at(0).unwrap_or(&super::SENTINEL_EOF);
        match tok.kind {
            TokenKind::Word { sym, .. } => Some((self.kw_str(sym), sym)),
            _ => None,
        }
    }

    /// Returns `true` when `(w, sym)` starts a statement verb in the active dialect (excluding `SEND` when declared as data or in COBOL 2014+).
    ///
    /// # Arguments
    ///
    /// * `w` - Candidate uppercase word.
    /// * `sym` - Underlying [`coblang_common::SymbolId`] of the candidate token.
    #[must_use]
    fn is_active_verb_starter(&self, w: &str, sym: coblang_common::SymbolId) -> bool {
        if self.defined_macro_verbs.contains_key(&sym) {
            return true;
        }
        if self.word_directives.unreserved_syms.contains(&sym) {
            return false;
        }
        if self.declared_data_names.contains(&sym) && !self.dialect.is_reserved_word(w) {
            return false;
        }
        if matches!(w, "DEFINE" | "ENTER" | "SEEK") && self.dialect.is_reserved_word(w) {
            return true;
        }
        if self.dialect.is_strict_standard_cobol() && !self.dialect.is_reserved_word(w) {
            return false;
        }
        if w == "SEND" {
            if self.dialect.base_dialect == coblang_common::Dialect::Cobol2014 {
                return false;
            }
            if self.declared_data_names.contains(&sym) {
                return false;
            }
        }
        if w == "WAIT" && self.declared_data_names.contains(&sym) {
            return false;
        }
        is_verb_starter(Some(w))
    }

    /// Returns `true` when `w` is a block/branch terminator in the active dialect (`ELSE`, `WHEN`, `END-*`, or pre-COBOL-85 `OTHERWISE`).
    ///
    /// # Arguments
    ///
    /// * `w` - Uppercase keyword string.
    /// * `sym` - Underlying [`coblang_common::SymbolId`] of the candidate token.
    #[must_use]
    fn is_active_block_terminator(&self, w: &str, sym: coblang_common::SymbolId) -> bool {
        if self.word_directives.unreserved_syms.contains(&sym) {
            return false;
        }
        if self.declared_data_names.contains(&sym) && !self.dialect.is_reserved_word(w) {
            return false;
        }
        is_block_terminator_word(w)
            || (self.dialect.base_dialect.is_pre_cobol85() && w == "OTHERWISE")
    }

    /// Returns `true` when at `.`, EOF, a contextual `stop_words` entry, a verb starter, or `END-*`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Contextual stop keywords.
    #[must_use]
    pub(crate) fn at_clause_boundary(&self, stop_words: &[&str]) -> bool {
        self.at_end_or_period()
            || ((self.dialect.format_variant
                == coblang_diag::dialect_conf::SourceFormatVariant::Cobol85
                || self.dialect.base_dialect.is_cobol85_or_earlier()
                || self.is_explicitly_relaxed())
                && self.at_sentence_boundary())
            || self.starts_compound_handler()
            || self.at_trace_stmt_start()
            || self.current_word_and_sym().is_some_and(|(w, sym)| {
                stop_words.contains(&w)
                    || self.is_active_verb_starter(w, sym)
                    || self.is_active_block_terminator(w, sym)
            })
    }

    /// Returns `true` when at `.`, EOF, `stop_words`, a non-call-arg verb starter, or `END-*`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Contextual stop keywords.
    #[must_use]
    fn at_call_arg_boundary(&self, stop_words: &[&str]) -> bool {
        self.at_end_or_period()
            || self.starts_compound_handler()
            || self.at_trace_stmt_start()
            || self.current_word_and_sym().is_some_and(|(w, sym)| {
                stop_words.contains(&w)
                    || (is_verb_starter_excluding_call_arg(Some(w))
                        && self.is_active_verb_starter(w, sym))
                    || self.is_active_block_terminator(w, sym)
            })
    }

    /// Returns `true` when at EOF, `END DECLARATIVES`, a section header, or post-`PROCEDURE` boundary.
    #[must_use]
    fn at_section_or_decl_end(&self) -> bool {
        self.at_eof()
            || self.starts_after_proc_division()
            || self.at_end_declaratives()
            || self.at_section_header()
    }

    /// Returns `true` when at EOF, `END DECLARATIVES`, a section, paragraph, or post-`PROCEDURE` boundary.
    #[must_use]
    fn at_sentence_boundary(&self) -> bool {
        self.at_section_or_decl_end() || self.at_paragraph_header()
    }

    /// Scans ahead within the current arithmetic statement to check if `GIVING` precedes the next verb/period.
    #[must_use]
    fn lookahead_has_giving_before_end(&self) -> bool {
        let mut idx = self.pos;
        let mut depth = 0_u32;
        while let Some(tok) = self.tokens.get(idx) {
            match tok.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Period => return false,
                TokenKind::Word { sym, .. } if depth == 0 => {
                    let w = self.sym_str(sym);
                    if w == "GIVING" {
                        return true;
                    }
                    if is_verb_starter(Some(w))
                        || is_block_terminator_word(w)
                        || matches!(w, "SIZE" | "REMAINDER")
                    {
                        return false;
                    }
                }
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Returns the leading section-name [`coblang_common::SymbolId`] when positioned at `<sec-name> SECTION [seg].`.
    #[must_use]
    pub(crate) fn section_header_sym(&self) -> Option<coblang_common::SymbolId> {
        let first = self.peek_non_sep_at(0).unwrap_or(&super::SENTINEL_EOF);
        let sym = match first.kind {
            TokenKind::Word { sym, .. } => {
                if self.sym_str(sym) == "EXIT" {
                    return None;
                }
                sym
            }
            TokenKind::IntegerLit(sym) => sym,
            _ => return None,
        };
        if !self.peek_word_at(1, "SECTION") {
            return None;
        }
        let third = self.peek_non_sep_at(2).unwrap_or(&super::SENTINEL_EOF);
        let has_dot = third.kind == TokenKind::Period
            || (matches!(third.kind, TokenKind::IntegerLit(_))
                && self
                    .peek_non_sep_at(3)
                    .is_some_and(|t| t.kind == TokenKind::Period))
            || (matches!(third.kind, TokenKind::Plus | TokenKind::Minus)
                && self
                    .peek_non_sep_at(3)
                    .is_some_and(|t| matches!(t.kind, TokenKind::IntegerLit(_)))
                && self
                    .peek_non_sep_at(4)
                    .is_some_and(|t| t.kind == TokenKind::Period));
        has_dot.then_some(sym)
    }

    /// Returns `true` when positioned at `<sec-name> SECTION [seg].`.
    #[must_use]
    pub(crate) fn at_section_header(&self) -> bool {
        self.section_header_sym().is_some()
    }

    /// Returns `true` when positioned at `<para-name>.` (Area A in fixed format, non-verb in free format).
    #[must_use]
    pub(crate) fn at_paragraph_header(&self) -> bool {
        let first = self.peek_non_sep_at(0).unwrap_or(&super::SENTINEL_EOF);
        let second = self.peek_non_sep_at(1).unwrap_or(&super::SENTINEL_EOF);
        if second.kind != TokenKind::Period {
            return false;
        }
        match first.kind {
            TokenKind::IntegerLit(_) => {
                let mut back = self.pos;
                while let Some(prev_idx) = back.checked_sub(1)
                    && self
                        .tokens
                        .get(prev_idx)
                        .is_some_and(|t| matches!(t.kind, TokenKind::Comma | TokenKind::Semicolon))
                {
                    back = prev_idx;
                }
                let Some(prev) = back.checked_sub(1).and_then(|i| self.tokens.get(i)) else {
                    return true;
                };
                if prev.kind == TokenKind::Period {
                    return true;
                }
                let first_line = self.line_no_for_span(first.span);
                let prev_line = self.line_no_for_span(prev.span);
                if first_line <= prev_line {
                    return false;
                }
                if first.span.expansion_id != coblang_common::ExpansionId::ROOT {
                    return false;
                }
                let idx = self
                    .root_line_map
                    .partition_point(|&(off, _)| off <= first.span.start.as_u32());
                let line_start = idx
                    .checked_sub(1)
                    .and_then(|i| self.root_line_map.get(i))
                    .map_or(0, |&(off, _)| off);
                first.span.start.as_u32().saturating_sub(line_start) < 11
            }
            TokenKind::Word { sym, area, .. } => {
                let w = self.sym_str(sym);
                if self.is_active_verb_starter(w, sym)
                    || self.is_active_block_terminator(w, sym)
                    || matches!(w, "END" | "SECTION")
                {
                    return false;
                }
                match area {
                    MarginZone::AreaA => true,
                    MarginZone::FreeFlow => self
                        .pos
                        .checked_sub(1)
                        .and_then(|i| self.tokens.get(i))
                        .is_none_or(|prev| {
                            prev.kind == TokenKind::Period
                                || self.line_no_for_span(first.span)
                                    > self.line_no_for_span(prev.span)
                        }),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Returns `true` when positioned at `END PROGRAM/FUNCTION/CLASS/INTERFACE/METHOD` or a nested program.
    #[must_use]
    pub(crate) fn starts_after_proc_division(&self) -> bool {
        self.starts_nested_program() || self.at_end_unit_header()
    }

    /// Skips tokens inside a malformed `UNSTRING` statement until `END-UNSTRING`, `.`, or the next verb.
    fn skip_malformed_unstring_tail(&mut self) {
        while !self.at_end_or_period()
            && !self.at_word("END-UNSTRING")
            && !is_verb_starter(self.current_word())
        {
            self.advance();
        }
    }
}

/// Checks if `w` is a COBOL statement verb starter.
///
/// # Arguments
///
/// * `w` - Optional uppercase word.
#[must_use]
pub(crate) fn is_verb_starter(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "ACCEPT"
                | "ADD"
                | "ALLOCATE"
                | "ALTER"
                | "CALL"
                | "CANCEL"
                | "CLOSE"
                | "COMMIT"
                | "COMPUTE"
                | "CONTINUE"
                | "DELETE"
                | "DESTROY"
                | "DISABLE"
                | "DISPLAY"
                | "DIVIDE"
                | "ENABLE"
                | "ENTRY"
                | "EVALUATE"
                | "EXAMINE"
                | "EXHIBIT"
                | "EXIT"
                | "FREE"
                | "GENERATE"
                | "GO"
                | "GOBACK"
                | "IF"
                | "INITIALIZE"
                | "INITIATE"
                | "INQUIRE"
                | "INSPECT"
                | "INVOKE"
                | "JSON"
                | "MERGE"
                | "MODIFY"
                | "MOVE"
                | "MULTIPLY"
                | "NEXT"
                | "OPEN"
                | "PERFORM"
                | "PURGE"
                | "RAISE"
                | "READ"
                | "RECEIVE"
                | "RELEASE"
                | "RESUME"
                | "RETURN"
                | "REWRITE"
                | "ROLLBACK"
                | "SEARCH"
                | "SEND"
                | "SET"
                | "SORT"
                | "START"
                | "STOP"
                | "STRING"
                | "SUBTRACT"
                | "SUPPRESS"
                | "TERMINATE"
                | "TRANSFORM"
                | "UNLOCK"
                | "UNSTRING"
                | "VALIDATE"
                | "WAIT"
                | "WRITE"
                | "XML"
        )
    )
}

/// Checks if `w` is a verb starter excluding `OMITTED` / `FUNCTION` inside `CALL ... USING`.
///
/// # Arguments
///
/// * `w` - Optional uppercase word.
#[must_use]
fn is_verb_starter_excluding_call_arg(w: Option<&str>) -> bool {
    is_verb_starter(w)
}

/// Checks if `w` is an explicit `END-*` scope terminator or mid-construct branch delimiter (`ELSE`, `WHEN`).
///
/// # Arguments
///
/// * `w` - Uppercase word.
#[must_use]
pub(crate) fn is_block_terminator_word(w: &str) -> bool {
    matches!(
        w,
        "ELSE"
            | "WHEN"
            | "END-ACCEPT"
            | "END-ADD"
            | "END-CALL"
            | "END-COMPUTE"
            | "END-DELETE"
            | "END-DISPLAY"
            | "END-DIVIDE"
            | "END-EVALUATE"
            | "END-IF"
            | "END-INQUIRE"
            | "END-INVOKE"
            | "END-JSON"
            | "END-MODIFY"
            | "END-MULTIPLY"
            | "END-PERFORM"
            | "END-READ"
            | "END-RECEIVE"
            | "END-RETURN"
            | "END-REWRITE"
            | "END-SEARCH"
            | "END-SEND"
            | "END-START"
            | "END-WAIT"
            | "END-STRING"
            | "END-SUBTRACT"
            | "END-UNSTRING"
            | "END-WRITE"
            | "END-XML"
    )
}

/// Scope of a `SECTION` header when checking segmentation priorities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionScope {
    /// Inside `DECLARATIVES. ... END DECLARATIVES.`.
    Declaratives,
    /// Main `PROCEDURE DIVISION` section body.
    MainBody,
}

/// Whether a section segment priority token carried an explicit `+` / `-` sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentSignPresence {
    /// Unsigned integer literal (`00`..`99`).
    Unsigned,
    /// Leading `+` or `-` sign present.
    Signed,
}

/// Relative arrival order of `NOT [ON|AT] ...` vs `[ON|AT] ...` handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotHandlerOrder {
    /// Neither handler seen yet.
    NoneYet,
    /// `NOT` handler arrived before positive handler.
    NotSeenFirst,
    /// Positive handler has been seen.
    OnSeen,
}

/// Flips `LEADING` <-> `TRAILING` when an `INSPECT` statement specifies `BACKWARD`.
///
/// # Arguments
///
/// * `qual` - Parsed [`InspectQualifier`].
/// * `scan_dir` - Scan direction (`Forward` vs `Backward`).
#[must_use]
const fn orient_inspect_qualifier(
    qual: InspectQualifier,
    scan_dir: crate::parser::stmt_diag::InspectScanDir,
) -> InspectQualifier {
    match scan_dir {
        crate::parser::stmt_diag::InspectScanDir::Forward => qual,
        crate::parser::stmt_diag::InspectScanDir::Backward => match qual {
            InspectQualifier::Leading => InspectQualifier::Trailing,
            InspectQualifier::Trailing => InspectQualifier::Leading,
            other => other,
        },
    }
}

impl Parser<'_> {
    /// Returns `true` when ACUCOBOL `THREAD` statement syntax is active in the current dialect.
    #[must_use]
    pub(crate) fn is_acu_thread_enabled(&self) -> bool {
        if self.dialect.explicit_not_reserved_words.contains("THREAD") {
            return false;
        }
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Acu
                | coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
        ) || self.dialect.reserved_words.contains("THREAD")
            || self.dialect.explicit_reserved_words.contains("THREAD")
    }

    /// Validates a `HANDLE [IN] <ident>` target on `PERFORM THREAD` or `CALL IN THREAD`.
    ///
    /// # Arguments
    ///
    /// * `h_sym` - Interned handle variable symbol.
    /// * `h_sp` - Source span of the handle variable token.
    fn check_thread_handle_target(&mut self, h_sym: coblang_common::SymbolId, h_sp: SourceSpan) {
        if let Some(subkind) = self.handle_items.get(&h_sym)
            && !matches!(
                subkind,
                crate::parser::HandleSubkind::Generic | crate::parser::HandleSubkind::Thread
            )
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0003Syntax,
                Some(h_sp),
                String::from("HANDLE must be either a generic or a THREAD HANDLE"),
            ));
        }
    }

    /// Parses ACUCOBOL `PERFORM THREAD ... [HANDLE [IN] h] body END-PERFORM` or diagnoses strict unreserved `THREAD`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `PERFORM`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_perform_thread_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        if !self.is_acu_thread_enabled() {
            let (proc_start, thru) = self.parse_proc_range()?;
            if matches!(
                self.current_word(),
                Some("WITH" | "TEST" | "UNTIL" | "VARYING")
            ) {
                while !self.at_end_or_period()
                    && !self.at_word("HANDLE")
                    && !self.current_word_and_sym().is_some_and(|(w, sym)| {
                        self.is_active_verb_starter(w, sym) || is_block_terminator_word(w)
                    })
                {
                    self.advance();
                }
                if self.at_word("HANDLE") {
                    let h_sp = self.current_span();
                    self.advance();
                    let _ignored = self.consume_any_word(&["IN", "OF"]);
                    let _ignored = self.eat_word();
                    self.emit_syntax_error(h_sp, "'handle' is not defined");
                    self.emit_syntax_error(start, "invalid expression: unfinished expression");
                    return Ok(Stmt::Continue {
                        after_seconds: None,
                        span: start.merge(self.current_span()),
                    });
                }
            }
            let control = self.parse_perform_control()?;
            return Ok(Stmt::PerformOutofLine {
                start: proc_start,
                thru,
                control,
                span: start.merge(self.current_span()),
            });
        }

        self.advance();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("THREAD is not implemented"),
        ));
        if self.consume_word("HANDLE") {
            let _ignored = self.consume_any_word(&["IN", "OF"]);
            if let Some((h_sym, h_sp, _)) = self.eat_word() {
                self.check_thread_handle_target(h_sym, h_sp);
            }
        }
        let control = self.parse_perform_control()?;
        if self.consume_word("HANDLE") {
            let _ignored = self.consume_any_word(&["IN", "OF"]);
            if let Some((h_sym, h_sp, _)) = self.eat_word() {
                self.check_thread_handle_target(h_sym, h_sp);
            }
        }
        let body_sp = self.current_span();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(body_sp),
            String::from("THREAD is not implemented"),
        ));
        self.inline_perform_depth = self.inline_perform_depth.saturating_add(1);
        let body_res = self.parse_stmt_block(&["END-PERFORM"]);
        self.inline_perform_depth = self.inline_perform_depth.saturating_sub(1);
        let body = body_res?;
        let _ignored = self.consume_scope_terminator("END-PERFORM");
        Ok(Stmt::PerformInline {
            control,
            body,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses ACUCOBOL `STOP THREAD <handle>` or diagnoses strict unreserved `THREAD`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `STOP`.
    fn parse_stop_thread_stmt(&mut self, start: SourceSpan) -> Stmt {
        if !self.is_acu_thread_enabled() {
            let th_sp = self.current_span();
            self.advance();
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0004UndefinedSymbol,
                Some(th_sp),
                String::from("'thread' is not defined, but is a reserved word in another dialect"),
            ));
            if !self.at_clause_boundary(&[]) {
                let next_sp = self.current_span();
                self.emit_syntax_error(next_sp, "syntax error, unexpected Identifier");
                self.advance();
            }
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        }
        self.advance();
        if let Some((h_sym, h_sp, _)) = self.eat_word() {
            self.check_thread_handle_target(h_sym, h_sp);
        }
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("STOP THREAD is replaced by STOP RUN"),
        ));
        Stmt::Stop {
            kind: StopKind::Run(None),
            span: start.merge(self.current_span()),
        }
    }

    /// Parses ACUCOBOL `CALL [IN] THREAD callee [HANDLE [IN] h] [USING ...] ... [END-CALL]` or diagnoses strict unreserved `THREAD`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `CALL`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_call_thread_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        if !self.is_acu_thread_enabled() {
            let _ignored = self.consume_word("IN");
            let th_sp = self.current_span();
            self.emit_syntax_error(
                th_sp,
                "syntax error, unexpected Identifier, expecting THREAD",
            );
            while !self.at_end_or_period() && !self.at_word("END-CALL") {
                self.advance();
            }
            if self.at_word("END-CALL") {
                self.emit_syntax_error(self.current_span(), "syntax error, unexpected END-CALL");
                self.advance();
            }
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        let _ignored = self.consume_word("IN");
        let _ignored = self.consume_word("THREAD");
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("THREAD is not implemented"),
        ));
        let callee = self.parse_expr()?;
        if self.consume_word("HANDLE") {
            let _ignored = self.consume_any_word(&["IN", "OF"]);
            if let Some((h_sym, h_sp, _)) = self.eat_word() {
                self.check_thread_handle_target(h_sym, h_sp);
            }
        }
        let post_sp = self.current_span();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(post_sp),
            String::from("THREAD is not implemented"),
        ));
        let mut args = Vec::new();
        if self.consume_word("USING") {
            let mut sticky_mode = PassingMode::ByReference;
            while !self.at_call_arg_boundary(&[
                "RETURNING",
                "GIVING",
                "ON",
                "EXCEPTION",
                "OVERFLOW",
                "NOT",
                "END-CALL",
            ]) {
                let arg = self.parse_single_call_arg(sticky_mode)?;
                if let crate::ast::proc_div::CallArg::Value { mode, .. } = &arg {
                    sticky_mode = *mode;
                }
                args.push(arg);
            }
        }
        let returning = if self.consume_any_word(&["RETURNING", "GIVING"]) {
            if self.consume_any_word(&["OMITTED", "NOTHING"]) {
                crate::ast::proc_div::CallReturning::Omitted
            } else {
                crate::ast::proc_div::CallReturning::Target(self.parse_data_ref()?)
            }
        } else {
            crate::ast::proc_div::CallReturning::Implicit
        };
        let handlers = self.parse_call_handlers()?;
        let _ignored = self.consume_scope_terminator("END-CALL");
        Ok(Stmt::Call {
            callee,
            args,
            returning,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Emits `HANDLE item not allowed here: '<name>'` for a misused ACUCOBOL handle variable.
    ///
    /// # Arguments
    ///
    /// * `h_sym` - Interned handle item symbol.
    /// * `span` - Error span.
    fn emit_handle_not_allowed(&mut self, h_sym: coblang_common::SymbolId, span: SourceSpan) {
        let orig = self
            .interner
            .resolve_original(h_sym)
            .unwrap_or("handle")
            .to_owned();
        self.sink.emit(coblang_diag::Diagnostic::error(
            coblang_diag::DiagnosticCode::E0003Syntax,
            Some(span),
            format!("HANDLE item not allowed here: '{orig}'"),
        ));
    }

    /// Returns `Some(sym)` if `dref` directly references a declared ACUCOBOL `USAGE HANDLE` variable.
    ///
    /// # Arguments
    ///
    /// * `dref` - Inspected [`DataRef`].
    #[must_use]
    fn handle_sym_in_dref(&self, dref: &DataRef) -> Option<coblang_common::SymbolId> {
        (dref.modifier == DataRefModifier::Plain && self.handle_items.contains_key(&dref.name.base))
            .then_some(dref.name.base)
    }

    /// Finds the first ACUCOBOL `USAGE HANDLE` reference inside `expr`, returning `(sym, span)`.
    ///
    /// # Arguments
    ///
    /// * `expr` - Inspected [`Expr`].
    #[must_use]
    fn first_handle_in_expr(&self, expr: &Expr) -> Option<(coblang_common::SymbolId, SourceSpan)> {
        match expr {
            Expr::Data(dref) => self.handle_sym_in_dref(dref).map(|s| (s, dref.span)),
            Expr::Unary { operand, .. } => self.first_handle_in_expr(operand),
            Expr::Binary { lhs, rhs, .. } => self
                .first_handle_in_expr(lhs)
                .or_else(|| self.first_handle_in_expr(rhs)),
            _ => None,
        }
    }

    /// Finds the first ACUCOBOL `USAGE HANDLE` reference across `exprs`.
    ///
    /// # Arguments
    ///
    /// * `exprs` - Slice of [`Expr`]s.
    #[must_use]
    fn first_handle_in_exprs(
        &self,
        exprs: &[Expr],
    ) -> Option<(coblang_common::SymbolId, SourceSpan)> {
        exprs.iter().find_map(|e| self.first_handle_in_expr(e))
    }

    /// Finds the first ACUCOBOL `USAGE HANDLE` reference across `targets`.
    ///
    /// # Arguments
    ///
    /// * `targets` - Slice of [`RoundedTarget`]s.
    #[must_use]
    fn first_handle_in_rounded_targets(
        &self,
        targets: &[RoundedTarget],
    ) -> Option<(coblang_common::SymbolId, SourceSpan)> {
        targets.iter().find_map(|rt| {
            self.handle_sym_in_dref(&rt.target)
                .map(|s| (s, rt.target.span))
        })
    }

    /// Returns `true` when positioned at CODASYL `EQUALS` or `FROM` assignment operators inside `COMPUTE`.
    #[must_use]
    fn at_compute_codasyl_assign_op(&self) -> bool {
        self.at_word("FROM")
            || (self.at_word("EQUALS")
                && self
                    .current_word_and_sym()
                    .is_some_and(|(_, sym)| !self.declared_data_names.contains(&sym)))
    }

    /// Returns `true` when the CODASYL `COBOL-60` `DEFINE` macro-verb keyword is active at statement start.
    #[must_use]
    fn is_define_verb_enabled(&self) -> bool {
        self.dialect.base_dialect == coblang_common::Dialect::Cobol60
            || (self.dialect.is_strict_standard_cobol() && !self.at_declared_data_word())
    }

    /// Returns `true` when the CODASYL `ENTER language-name [routine-name]` verb is active.
    #[must_use]
    fn is_enter_verb_enabled(&self) -> bool {
        self.dialect.is_reserved_word("ENTER")
            || (self.dialect.is_strict_standard_cobol() && !self.at_declared_data_word())
    }

    /// Returns `true` when the CODASYL `SEEK file-name [RECORD]` mass-storage verb is active (`COBOL-60`..=`COBOL-68`).
    #[must_use]
    fn is_seek_verb_enabled(&self) -> bool {
        self.dialect.is_reserved_word("SEEK")
    }

    /// Returns `true` when the current token is a word matching a declared Data Division symbol.
    #[must_use]
    fn at_declared_data_word(&self) -> bool {
        self.current_word_and_sym()
            .is_some_and(|(_, sym)| self.declared_data_names.contains(&sym))
    }

    /// Parses `ENTER language-name [routine-name]` (`COBOL-60`..=`COBOL-74`; obsolete in `COBOL-85`, deleted in `COBOL-2002+`).
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `ENTER`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors.
    fn parse_enter_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        if self.dialect.is_strict_standard_cobol()
            && !self.dialect.base_dialect.is_cobol85_or_earlier()
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(start),
                format!(
                    "ENTER statement does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        } else if self.dialect.base_dialect == coblang_common::Dialect::Cobol85 {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0002Obsolete,
                coblang_diag::WarningGroup::Obsolete,
                Some(start),
                String::from("ENTER statement is obsolete in COBOL-85"),
            ));
        }
        let language = if let Some((lang_sym, _)) = self.eat_any_word_or_string_sym() {
            lang_sym
        } else {
            self.emit_syntax_error(self.current_span(), "expected language-name after `ENTER`");
            self.interner.intern("__MISSING_LANG")?
        };
        let routine = if self.at_clause_boundary(&[]) {
            None
        } else {
            self.eat_any_word_or_string_sym().map(|(s, _)| s)
        };
        Ok(Stmt::Enter {
            language,
            routine,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `SEEK file-name [RECORD]` (`COBOL-61`..=`COBOL-68`).
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `SEEK`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors.
    fn parse_seek_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let file = if let Some((f_sym, _, _)) = self.eat_word() {
            f_sym
        } else {
            self.emit_syntax_error(self.current_span(), "expected file-name after `SEEK`");
            self.interner.intern("__MISSING_SEEK")?
        };
        let _ignored = self.consume_word("RECORD");
        Ok(Stmt::Seek {
            file,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses a CODASYL `COBOL-60` `DEFINE verb-name ...` macro-verb declaration and registers it in `self.defined_macro_verbs`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `DEFINE`.
    fn parse_define_macro_verb_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        if self.dialect.base_dialect != coblang_common::Dialect::Cobol60 {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(start),
                format!(
                    "DEFINE statement does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
            while !self.at_end_or_period() {
                self.advance();
            }
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        }
        let Some((verb_sym, _, _)) = self.eat_word() else {
            self.emit_syntax_error(
                self.current_span(),
                "expected macro verb name after `DEFINE`",
            );
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        };
        let _ignored = self.consume_word("WITH");
        let is_format_form = self.consume_word("FORMAT");
        if is_format_form {
            let _ignored = self.consume_word("IS");
        }
        let mut format = Vec::new();
        let had_lparen = !is_format_form && self.peek().kind == TokenKind::LParen;
        if had_lparen {
            self.enter_paren();
        }
        while !self.at_end_or_period()
            && self.peek().kind != TokenKind::Eq
            && !matches!(self.current_word(), Some("AS" | "IS" | "PROCEDURE"))
        {
            if had_lparen && self.peek().kind == TokenKind::RParen {
                break;
            }
            if matches!(
                self.peek().kind,
                TokenKind::Comma | TokenKind::Semicolon | TokenKind::Star
            ) {
                self.advance();
                continue;
            }
            if let Some((item_sym, _, _)) = self.eat_word() {
                let canon = self.kw_str(item_sym);
                if is_format_form
                    && matches!(
                        canon,
                        "TO" | "FROM" | "BY" | "INTO" | "GIVING" | "WITH" | "ON"
                    )
                {
                    format.push(crate::parser::MacroFormatItem::NoiseWord(item_sym));
                } else {
                    format.push(crate::parser::MacroFormatItem::Param(item_sym));
                }
            } else {
                break;
            }
        }
        if had_lparen {
            let _ignored = self.exit_paren();
        }
        let body = if self.consume_word("PROCEDURE") {
            let _ignored = self.consume_word("IS");
            let proc_sym = self.eat_word().map_or(verb_sym, |(s, _, _)| s);
            crate::parser::MacroVerbBody::ProcedureTarget(proc_sym)
        } else {
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            } else {
                let _ignored = self.consume_any_word(&["AS", "IS"]);
            }
            let mut body_tokens = Vec::new();
            while !self.at_end_or_period() {
                body_tokens.push(self.peek().clone());
                self.advance();
            }
            body_tokens.push(crate::token::Token::new(
                TokenKind::Eof,
                self.current_span(),
            ));
            crate::parser::MacroVerbBody::InlineTokens(body_tokens)
        };
        self.defined_macro_verbs
            .insert(verb_sym, crate::parser::DefinedMacroVerb { format, body });
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Expands an invocation of a `COBOL-60` `DEFINE` macro-verb into standard [`Stmt`] AST nodes.
    ///
    /// # Arguments
    ///
    /// * `def` - Registered [`crate::parser::DefinedMacroVerb`] specification.
    /// * `start` - Invocation start span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn expand_defined_macro_verb_stmt(
        &mut self,
        def: &crate::parser::DefinedMacroVerb,
        start: SourceSpan,
    ) -> Result<Stmt> {
        self.enter_depth()?;
        let res = self.expand_defined_macro_verb_inner(def, start);
        self.exit_depth();
        res
    }

    /// Inner implementation of [`Self::expand_defined_macro_verb_stmt`] executed inside a depth guard.
    ///
    /// # Arguments
    ///
    /// * `def` - Registered [`crate::parser::DefinedMacroVerb`] specification.
    /// * `start` - Invocation start span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn expand_defined_macro_verb_inner(
        &mut self,
        def: &crate::parser::DefinedMacroVerb,
        start: SourceSpan,
    ) -> Result<Stmt> {
        self.advance();
        let call_parens = self.peek().kind == TokenKind::LParen;
        if call_parens {
            self.enter_paren();
        }
        let mut bindings: std::collections::BTreeMap<
            coblang_common::SymbolId,
            Vec<crate::token::Token>,
        > = std::collections::BTreeMap::new();
        for item in &def.format {
            match *item {
                crate::parser::MacroFormatItem::NoiseWord(nw) => {
                    if let TokenKind::Word { sym, .. } = self.peek().kind
                        && sym == nw
                    {
                        self.advance();
                    }
                }
                crate::parser::MacroFormatItem::Param(psym) => {
                    self.skip_separators();
                    let arg_toks = self.capture_macro_actual_arg_tokens();
                    bindings.insert(psym, arg_toks);
                    self.skip_separators();
                }
            }
        }
        if call_parens {
            let _ignored = self.exit_paren();
        }
        let full_span = start.merge(self.current_span());
        match &def.body {
            crate::parser::MacroVerbBody::ProcedureTarget(proc_sym) => Ok(Stmt::PerformOutofLine {
                start: QualifiedName {
                    base: *proc_sym,
                    qualifiers: Vec::new(),
                    span: full_span,
                },
                thru: None,
                control: PerformControl::Once,
                span: full_span,
            }),
            crate::parser::MacroVerbBody::InlineTokens(tpl_tokens) => {
                self.parse_substituted_macro_tokens(tpl_tokens, &bindings, full_span)
            }
        }
    }

    /// Substitutes bound actual argument tokens into `tpl_tokens` and parses the resulting statements.
    ///
    /// # Arguments
    ///
    /// * `tpl_tokens` - Macro body token template ending in `TokenKind::Eof`.
    /// * `bindings` - Formal parameter [`coblang_common::SymbolId`] -> actual argument tokens map.
    /// * `full_span` - Enclosing macro invocation span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_substituted_macro_tokens(
        &mut self,
        tpl_tokens: &[crate::token::Token],
        bindings: &std::collections::BTreeMap<coblang_common::SymbolId, Vec<crate::token::Token>>,
        full_span: SourceSpan,
    ) -> Result<Stmt> {
        let mut expanded = Vec::with_capacity(tpl_tokens.len() + 4);
        for tok in tpl_tokens {
            if let TokenKind::Word { sym, .. } = tok.kind
                && let Some(rep) = bindings.get(&sym)
            {
                for mut rtok in rep.iter().cloned() {
                    rtok.span = full_span;
                    expanded.push(rtok);
                }
            } else {
                let mut ctok = tok.clone();
                ctok.span = full_span;
                expanded.push(ctok);
            }
        }
        let mut sub = Parser {
            tokens: &expanded,
            pos: 0,
            eof_span: full_span,
            dialect: self.dialect,
            interner: self.interner,
            sink: self.sink,
            steps: self.steps,
            max_steps: self.max_steps,
            depth: self.depth,
            max_depth: self.max_depth,
            paren_depth: 0,
            in_fn_arg_list: 0,
            in_subscript_parens: 0,
            inline_perform_depth: self.inline_perform_depth,
            declared_typedef_names: self.declared_typedef_names.clone(),
            declared_classes: self.declared_classes.clone(),
            bare_functions: self.bare_functions.clone(),
            repo_user_functions: self.repo_user_functions.clone(),
            open_program_names: self.open_program_names.clone(),
            bare_all_intrinsics: self.bare_all_intrinsics,
            declared_data_names: self.declared_data_names.clone(),
            condition_names: self.condition_names.clone(),
            non_cond_data_names: self.non_cond_data_names.clone(),
            call_conventions: self.call_conventions.clone(),
            options_entry_conv: self.options_entry_conv,
            level_78_ints: self.level_78_ints.clone(),
            data_item_sizes: self.data_item_sizes.clone(),
            synth_ws_entries: Vec::new(),
            root_line_map: self.root_line_map,
            handle_items: self.handle_items.clone(),
            defined_macro_verbs: self.defined_macro_verbs.clone(),
            word_directives: self.word_directives.clone(),
        };
        let mut stmts = Vec::new();
        while !sub.at_eof() {
            if sub.consume_period() {
                continue;
            }
            let before = sub.pos;
            if let Some(s) = sub.parse_one_stmt()? {
                stmts.push(s);
            }
            if sub.pos == before {
                sub.advance();
            }
        }
        self.steps = sub.steps;
        self.synth_ws_entries.extend(sub.synth_ws_entries);
        if stmts.len() > 1 {
            Ok(Stmt::PerformInline {
                control: PerformControl::Once,
                body: stmts,
                span: full_span,
            })
        } else if let Some(only) = stmts.pop() {
            Ok(only)
        } else {
            Ok(Stmt::Continue {
                after_seconds: None,
                span: full_span,
            })
        }
    }

    /// Captures the token slice forming one actual argument (`literal` or `ident [(sub...)] [{OF|IN} qual...]`) in a macro-verb call.
    fn capture_macro_actual_arg_tokens(&mut self) -> Vec<crate::token::Token> {
        let mut out = Vec::new();
        if self.at_end_or_period() || self.peek().kind == TokenKind::RParen {
            return out;
        }
        if matches!(self.peek().kind, TokenKind::Plus | TokenKind::Minus) {
            out.push(self.peek().clone());
            self.advance();
        }
        out.push(self.peek().clone());
        self.advance();
        while matches!(self.current_word(), Some("IN" | "OF")) {
            out.push(self.peek().clone());
            self.advance();
            if !self.at_end_or_period() {
                out.push(self.peek().clone());
                self.advance();
            }
        }
        if self.peek().kind == TokenKind::LParen {
            let mut depth = 0_u32;
            while !self.at_eof() {
                let k = self.peek().kind.clone();
                out.push(self.peek().clone());
                self.advance();
                if k == TokenKind::LParen {
                    depth = depth.saturating_add(1);
                } else if k == TokenKind::RParen {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
            }
        }
        out
    }
}
