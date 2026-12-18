//! Auxiliary `PROCEDURE DIVISION` statement diagnostics (`EXAMINE`, conventions, `NEXT SENTENCE`, and control-flow checks).

#![deny(clippy::indexing_slicing)]

use std::collections::BTreeMap;

use coblang_common::{Dialect, Result, SourceSpan, SymbolId};
use coblang_diag::{
    BoundCheckToggle, Diagnostic, DiagnosticCode, FeatureDisposition, WarningGroup,
};

use crate::ast::data_div::ValueAtom;
use crate::ast::proc_div::{
    DataRef, DataRefModifier, EvaluateWhenBranch, Expr, InspectOperation, InspectQualifier,
    Paragraph, ProcedureSection, QualifiedName, Sentence, Stmt,
};
use crate::parser::{OptionsEntryConvState, Parser};
use crate::token::{StringPrefix, TokenKind};

/// Identifies the syntactic construct carrying a `CALL-CONVENTION` or `WITH ... LINKAGE` phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConvSite {
    /// `PROCEDURE DIVISION` header.
    ProcedureDiv,
    /// `ENTRY` statement.
    EntryStmt,
    /// `CALL` statement.
    CallStmt,
}

/// Records whether a leading `CALL-CONVENTION` token preceded the target/using list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeadingConvPresence {
    /// No leading convention keyword was present.
    Absent,
    /// Leading `STATIC` modifier on `CALL`.
    Static,
    /// Leading non-static convention keyword (`DYNAMIC`, `EXTERN`, `STDCALL`, or mnemonic).
    Present,
}

/// Tracks whether an earlier clause of the active statement already emitted a syntax error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorErrorState {
    /// No error emitted yet in this statement.
    Clean,
    /// An error was already emitted in this statement.
    AlreadyErrored,
}

/// Scan direction of an `INSPECT` (`FORWARD` vs `BACKWARD`) statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InspectScanDir {
    /// Standard left-to-right scan.
    Forward,
    /// Right-to-left `BACKWARD` scan.
    Backward,
}

/// Tracks which `BEFORE` / `AFTER` bounds have already appeared on an `INSPECT` phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum InspectBoundsSeen {
    /// Neither `BEFORE` nor `AFTER` seen yet.
    #[default]
    Neither,
    /// `BEFORE` already seen.
    BeforeOnly,
    /// `AFTER` already seen.
    AfterOnly,
    /// Both `BEFORE` and `AFTER` already seen.
    Both,
}

impl InspectBoundsSeen {
    /// Records `BEFORE` and returns `true` if a `BEFORE` phrase was already seen.
    pub(crate) const fn mark_before(&mut self) -> bool {
        match *self {
            Self::Neither => {
                *self = Self::BeforeOnly;
                false
            }
            Self::AfterOnly => {
                *self = Self::Both;
                false
            }
            Self::BeforeOnly | Self::Both => true,
        }
    }

    /// Records `AFTER` and returns `true` if an `AFTER` phrase was already seen.
    pub(crate) const fn mark_after(&mut self) -> bool {
        match *self {
            Self::Neither => {
                *self = Self::AfterOnly;
                false
            }
            Self::BeforeOnly => {
                *self = Self::Both;
                false
            }
            Self::AfterOnly | Self::Both => true,
        }
    }
}

impl Parser<'_> {
    /// Consumes an optional leading call-convention word (`EXTERN`, `STDCALL`, `STATIC`, or `SPECIAL-NAMES` mnemonic).
    ///
    /// # Arguments
    ///
    /// * `site` - Construct hosting the convention.
    pub(crate) fn try_eat_leading_call_convention(
        &mut self,
        site: ConvSite,
    ) -> LeadingConvPresence {
        self.skip_separators();
        let TokenKind::Word { sym, .. } = self.peek().kind else {
            return LeadingConvPresence::Absent;
        };
        let kw = self.kw_str(sym);
        let is_static_kw = kw == "STATIC" && !self.declared_data_names.contains(&sym);
        let is_conv = (matches!(kw, "EXTERN" | "STDCALL" | "STATIC" | "DYNAMIC")
            && !self.declared_data_names.contains(&sym))
            || self.call_conventions.contains(&sym);
        if !is_conv {
            return LeadingConvPresence::Absent;
        }
        if matches!(site, ConvSite::CallStmt | ConvSite::EntryStmt)
            && self
                .peek_non_sep_at(1)
                .is_none_or(|next_tok| matches!(next_tok.kind, TokenKind::Period | TokenKind::Eof))
        {
            return LeadingConvPresence::Absent;
        }
        let conv_span = self.current_span();
        self.advance();
        if self.dialect.base_dialect == Dialect::Cobol85 {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(conv_span),
                String::from("CALL-/ENTRY-CONVENTION does not conform to COBOL 85"),
            ));
        }
        if site == ConvSite::ProcedureDiv
            && self.options_entry_conv == OptionsEntryConvState::Specified
        {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(conv_span),
                String::from("overriding convention specified in ENTRY-CONVENTION"),
            ));
        }
        if is_static_kw {
            LeadingConvPresence::Static
        } else {
            LeadingConvPresence::Present
        }
    }

    /// Consumes an optional `[WITH] <convention> LINKAGE` clause and enforces dialect/exclusivity rules.
    ///
    /// # Arguments
    ///
    /// * `site` - Construct hosting the linkage clause.
    /// * `leading` - Whether a leading `CALL-CONVENTION` was already specified on `site`.
    pub(crate) fn try_eat_with_linkage_clause(
        &mut self,
        site: ConvSite,
        leading: LeadingConvPresence,
    ) -> bool {
        let has_with_linkage = self.at_word("WITH") && self.peek_word_at(2, "LINKAGE");
        let has_bare_linkage = !has_with_linkage
            && matches!(
                self.current_word(),
                Some("C" | "COBOL" | "STDCALL" | "SYSTEM" | "EXTERN")
            )
            && self.peek_word_at(1, "LINKAGE");
        if !has_with_linkage && !has_bare_linkage {
            return false;
        }
        let with_span = self.current_span();
        if has_with_linkage {
            self.advance();
        }
        self.advance();
        let _ignored = self.consume_word("LINKAGE");

        if self.dialect.base_dialect == Dialect::Cobol85 {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(with_span),
                String::from("WITH ... LINKAGE does not conform to COBOL 85"),
            ));
        }
        if site == ConvSite::ProcedureDiv
            && leading == LeadingConvPresence::Absent
            && self.options_entry_conv == OptionsEntryConvState::Specified
        {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(with_span),
                String::from("overriding convention specified in ENTRY-CONVENTION"),
            ));
        }
        if leading != LeadingConvPresence::Absent {
            self.emit_syntax_error(
                with_span,
                "CALL-CONVENTION and WITH LINKAGE are mutually exclusive",
            );
        }
        true
    }

    /// Emits archaic/obsolete/unconformable diagnostics for `NEXT SENTENCE`.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of `NEXT SENTENCE`.
    pub(crate) fn diagnose_next_sentence(&mut self, span: SourceSpan) {
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::NextSentencePhrase)
            .copied()
            .unwrap_or(FeatureDisposition::Archaic);
        match disp {
            FeatureDisposition::Archaic => {
                if self
                    .sink
                    .warning_policy()
                    .classify(WarningGroup::Archaic)
                    .is_some()
                {
                    self.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0001Archaic,
                        WarningGroup::Archaic,
                        Some(span),
                        String::from("NEXT SENTENCE is archaic in GnuCOBOL"),
                    ));
                } else if self.dialect.base_dialect == Dialect::Gnu
                    && self.dialect.bounds_checks.subscript == BoundCheckToggle::EnabledFatal
                {
                    self.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0001Archaic,
                        WarningGroup::Others,
                        Some(span),
                        String::from("NEXT SENTENCE is archaic in GnuCOBOL"),
                    ));
                }
            }
            FeatureDisposition::Obsolete => {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0002Obsolete,
                    WarningGroup::Obsolete,
                    Some(span),
                    String::from("NEXT SENTENCE is obsolete in GnuCOBOL"),
                ));
            }
            FeatureDisposition::Error | FeatureDisposition::Unconformable => {
                self.emit_syntax_error(span, "NEXT SENTENCE does not conform to active dialect");
            }
            FeatureDisposition::Ok | FeatureDisposition::Warning | FeatureDisposition::Ignore => {}
        }
    }

    /// Emits `WHEN without imperative statement` according to `missing-statement` dialect rules.
    ///
    /// # Arguments
    ///
    /// * `span` - Diagnostic span (`END-EVALUATE` or next `WHEN`).
    pub(crate) fn emit_missing_when_statement(&mut self, span: SourceSpan) {
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::MissingStatement)
            .copied();
        let is_warn = match disp {
            Some(
                FeatureDisposition::Warning
                | FeatureDisposition::Archaic
                | FeatureDisposition::Obsolete,
            ) => true,
            Some(FeatureDisposition::Ok | FeatureDisposition::Ignore) => return,
            Some(FeatureDisposition::Error | FeatureDisposition::Unconformable) | None => false,
        };
        if is_warn {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::MissingStatement,
                Some(span),
                String::from("WHEN without imperative statement used"),
            ));
        } else {
            self.emit_syntax_error(span, "WHEN without imperative statement");
        }
    }

    /// Emits `<construct> without imperative statement used` when `missing-statement` is explicitly enabled.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span (`IF`, `WHEN`, or `END-PERFORM` keyword).
    /// * `construct` - Construct prefix (`"IF"`, `"WHEN OTHER"`, or `"inline PERFORM"`).
    pub(crate) fn emit_configured_missing_statement(
        &mut self,
        span: SourceSpan,
        construct: &'static str,
    ) {
        let Some(disp) = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::MissingStatement)
            .copied()
        else {
            return;
        };
        let msg = format!("{construct} without imperative statement used");
        match disp {
            FeatureDisposition::Warning
            | FeatureDisposition::Archaic
            | FeatureDisposition::Obsolete => {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::MissingStatement,
                    Some(span),
                    msg,
                ));
            }
            FeatureDisposition::Error | FeatureDisposition::Unconformable => {
                self.emit_syntax_error(span, &msg);
            }
            FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
        }
    }

    /// Emits a dialect obsolescence warning or non-conformance error when `rule_key` is restricted in `self.dialect`.
    ///
    /// # Arguments
    ///
    /// * `rule_key` - Configuration feature key (e.g. `"sort-statement"`, `"examine-statement"`).
    /// * `label` - Human-readable construct label.
    /// * `span` - Source span of the construct.
    pub(crate) fn check_era_feature(
        &mut self,
        rule_key: coblang_diag::FeatureRuleKey,
        label: &str,
        span: SourceSpan,
    ) {
        let Some(disp) = self.dialect.feature_rules.get(&rule_key).copied() else {
            return;
        };
        let std_lbl = self.dialect.base_dialect.display_label();
        match disp {
            FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
            FeatureDisposition::Warning
            | FeatureDisposition::Archaic
            | FeatureDisposition::Obsolete => {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0002Obsolete,
                    WarningGroup::Obsolete,
                    Some(span),
                    format!("{label} is obsolete in {std_lbl}"),
                ));
            }
            FeatureDisposition::Error | FeatureDisposition::Unconformable => {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(span),
                    format!("{label} does not conform to {std_lbl}"),
                ));
            }
        }
    }

    /// Consumes an explicit `END-*` scope terminator `kw` and enforces `"scope-terminators"` era conformance (`COBOL-85+`).
    ///
    /// # Arguments
    ///
    /// * `kw` - Uppercase scope-terminator keyword (e.g. `"END-IF"`, `"END-PERFORM"`).
    pub(crate) fn consume_scope_terminator(&mut self, kw: &str) -> bool {
        let sp = self.current_span();
        if self.consume_word(kw) {
            self.check_era_feature(coblang_diag::FeatureRuleKey::ScopeTerminators, kw, sp);
            true
        } else {
            false
        }
    }

    /// Returns `true` when the CODASYL `NOTE` comment verb is active in `self.dialect`.
    #[must_use]
    pub(crate) fn is_note_verb_enabled(&self) -> bool {
        self.dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::NoteStatement)
            .copied()
            .is_some_and(|d| d != FeatureDisposition::Ignore)
    }

    /// Parses OS/VS `EXAMINE target {TALLYING ... | REPLACING ...}` and lowers it to `Inspect` (with `TALLY` reset).
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `EXAMINE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_examine_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ExamineStatement,
            "EXAMINE",
            start,
        );
        self.advance();
        let target = self.parse_data_ref()?;
        let mut operations = Vec::new();
        let mut reset_tally: Option<DataRef> = None;

        if self.consume_word("TALLYING") {
            let (qual, until_first) = self.parse_examine_mode();
            let pat = self.parse_examine_single_char_operand()?;
            let (pat_opt, bounds) = if until_first {
                (
                    None,
                    vec![crate::ast::proc_div::InspectBound {
                        side: crate::ast::proc_div::BoundSide::Before,
                        pattern: pat,
                    }],
                )
            } else {
                (Some(pat), Vec::new())
            };
            let tally_sym = self.interner.intern("TALLY")?;
            let tally_ref = DataRef {
                modifier: DataRefModifier::Plain,
                name: QualifiedName {
                    base: tally_sym,
                    qualifiers: Vec::new(),
                    span: start,
                },
                subscripts: Vec::new(),
                refmod: None,
                span: start,
            };
            reset_tally = Some(tally_ref.clone());
            operations.push(InspectOperation::Tallying {
                counter: tally_ref,
                qualifier: qual,
                pattern: pat_opt.clone(),
                bounds: bounds.clone(),
            });
            if self.consume_word("REPLACING") {
                let _ignored = self.consume_word("BY");
                let by = self.parse_examine_single_char_operand()?;
                operations.push(InspectOperation::Replacing {
                    qualifier: qual,
                    pattern: pat_opt,
                    by,
                    bounds,
                });
            }
        } else if self.consume_word("REPLACING") {
            let (qual, until_first) = self.parse_examine_mode();
            let pat = self.parse_examine_single_char_operand()?;
            let _ignored = self.consume_word("BY");
            let by = self.parse_examine_single_char_operand()?;
            let (pat_opt, bounds) = if until_first {
                (
                    None,
                    vec![crate::ast::proc_div::InspectBound {
                        side: crate::ast::proc_div::BoundSide::Before,
                        pattern: pat,
                    }],
                )
            } else {
                (Some(pat), Vec::new())
            };
            operations.push(InspectOperation::Replacing {
                qualifier: qual,
                pattern: pat_opt,
                by,
                bounds,
            });
        }

        let span = start.merge(self.current_span());
        let inspect_stmt = Stmt::Inspect {
            target: Expr::Data(target),
            operations,
            span,
        };
        if let Some(tally_ref) = reset_tally {
            let move_zero = Stmt::Move {
                mode: crate::ast::proc_div::CorrespondingMode::Standard,
                source: Expr::Literal {
                    atom: ValueAtom::Figurative(crate::ast::data_div::FigurativeValue::Zero),
                    span: start,
                },
                targets: vec![tally_ref],
                span: start,
            };
            Ok(Stmt::PerformInline {
                control: crate::ast::proc_div::PerformControl::Once,
                body: vec![move_zero, inspect_stmt],
                span,
            })
        } else {
            Ok(inspect_stmt)
        }
    }

    /// Consumes `ALL`, `LEADING`, `FIRST`, or `UNTIL FIRST` in `EXAMINE`, returning `(qualifier, is_until_first)`.
    fn parse_examine_mode(&mut self) -> (InspectQualifier, bool) {
        if self.consume_word("UNTIL") {
            let _ignored = self.consume_word("FIRST");
            (InspectQualifier::Characters, true)
        } else if self.consume_word("LEADING") {
            (InspectQualifier::Leading, false)
        } else if self.consume_word("FIRST") {
            (InspectQualifier::First, false)
        } else {
            let _ignored = self.consume_word("ALL");
            (InspectQualifier::All, false)
        }
    }

    /// Parses and validates a 1-character literal, figurative constant, or unsubscripted 1-byte item in `EXAMINE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_examine_single_char_operand(&mut self) -> Result<Expr> {
        self.skip_separators();
        let sp = self.current_span();
        if let Some(kw) = self.current_word()
            && matches!(
                kw,
                "ALL" | "LEADING" | "FIRST" | "UNTIL" | "BY" | "REPLACING" | "TALLYING"
            )
        {
            let kw_owned = String::from(kw);
            self.emit_syntax_error(sp, &format!("syntax error, unexpected {kw_owned}"));
            self.advance();
            return Ok(Expr::Literal {
                atom: ValueAtom::String {
                    bytes: vec![b' '],
                    prefix: StringPrefix::Plain,
                },
                span: sp,
            });
        }
        if let TokenKind::StringLit { ref bytes, prefix } = self.peek().kind {
            let char_len = match prefix {
                StringPrefix::NationalN | StringPrefix::NationalHexNX => bytes.len() / 2,
                StringPrefix::NullTermZ => bytes.len().saturating_sub(1),
                _ => bytes.len(),
            };
            if char_len != 1 {
                self.emit_syntax_error(sp, "single-character literal or data item expected");
            }
            return self.parse_expr();
        }
        if let TokenKind::IntegerLit(int_sym) = self.peek().kind {
            let raw = self.sym_str(int_sym).as_bytes().to_vec();
            if raw.len() != 1 {
                self.emit_syntax_error(sp, "single-character literal or data item expected");
            }
            self.advance();
            let ch = raw.first().copied().unwrap_or(b'0');
            return Ok(Expr::Literal {
                atom: ValueAtom::String {
                    bytes: vec![ch],
                    prefix: StringPrefix::Plain,
                },
                span: sp,
            });
        }
        if let Some(cw) = self.current_word()
            && crate::parser::data::match_figurative_word(cw).is_some()
        {
            return self.parse_expr();
        }
        let qname = self.parse_qualified_name()?;
        if let Some(&sz) = self.data_item_sizes.get(&qname.base)
            && sz != 1
        {
            self.emit_syntax_error(sp, "single-character literal or data item expected");
        }
        if self.peek().kind == TokenKind::LParen {
            let lp_sp = self.current_span();
            self.emit_syntax_error(lp_sp, "syntax error, unexpected (");
            self.enter_paren();
            while !self.at_eof() && self.peek().kind != TokenKind::RParen {
                self.advance();
            }
            let _ignored = self.exit_paren();
        }
        Ok(Expr::Data(DataRef {
            modifier: DataRefModifier::Plain,
            name: qname,
            subscripts: Vec::new(),
            refmod: None,
            span: sp,
        }))
    }

    /// Emits `PERFORM ... THRU` ordering / `-fsection-exit-check` and `GO TO SECTION` diagnostics.
    ///
    /// # Arguments
    ///
    /// * `initial_sentences` - Top-level sentences before any paragraph/section.
    /// * `paragraphs` - Top-level paragraphs before any section.
    /// * `sections` - Declared `PROCEDURE DIVISION` sections.
    pub(crate) fn check_procedure_control_flow(
        &mut self,
        initial_sentences: &[Sentence],
        paragraphs: &[Paragraph],
        sections: &[ProcedureSection],
    ) {
        let mut proc_order: BTreeMap<SymbolId, usize> = BTreeMap::new();
        let mut section_set: BTreeMap<SymbolId, usize> = BTreeMap::new();
        let mut next_idx = 0_usize;

        for para in paragraphs {
            proc_order.entry(para.name).or_insert(next_idx);
            next_idx += 1;
        }
        for sec in sections {
            section_set.entry(sec.name).or_insert(next_idx);
            proc_order.entry(sec.name).or_insert(next_idx);
            next_idx += 1;
            for para in &sec.paragraphs {
                proc_order.entry(para.name).or_insert(next_idx);
                next_idx += 1;
            }
        }

        for sent in initial_sentences {
            self.check_stmts_control_flow(&sent.statements, None, &proc_order, &section_set);
        }
        for para in paragraphs {
            for sent in &para.sentences {
                self.check_stmts_control_flow(&sent.statements, None, &proc_order, &section_set);
            }
        }
        for sec in sections {
            for sent in &sec.initial_sentences {
                self.check_stmts_control_flow(
                    &sent.statements,
                    Some(sec.name),
                    &proc_order,
                    &section_set,
                );
            }
            for para in &sec.paragraphs {
                for sent in &para.sentences {
                    self.check_stmts_control_flow(
                        &sent.statements,
                        Some(sec.name),
                        &proc_order,
                        &section_set,
                    );
                }
            }
        }
    }

    /// Recursively inspects `stmts` for `PERFORM ... THRU` and `GO TO SECTION` diagnostics.
    ///
    /// # Arguments
    ///
    /// * `stmts` - Statement slice to inspect.
    /// * `cur_sec` - Enclosing section symbol, if inside a named `SECTION`.
    /// * `proc_order` - Monotonic definition order map of sections and paragraphs.
    /// * `section_set` - Declared `SECTION` symbol map.
    fn check_stmts_control_flow(
        &mut self,
        stmts: &[Stmt],
        cur_sec: Option<SymbolId>,
        proc_order: &BTreeMap<SymbolId, usize>,
        section_set: &BTreeMap<SymbolId, usize>,
    ) {
        let exit_check = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SectionExitCheck)
            == Some(&FeatureDisposition::Ok);
        for st in stmts {
            match st {
                Stmt::PerformOutofLine {
                    start,
                    thru: Some(end_proc),
                    span,
                    ..
                } if start.qualifiers.is_empty() && end_proc.qualifiers.is_empty() => {
                    let s_sym = start.base;
                    let e_sym = end_proc.base;
                    if exit_check && s_sym != e_sym && section_set.contains_key(&e_sym) {
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::Others,
                            Some(*span),
                            String::from(
                                "PERFORM ... THROUGH SECTION and -fsection-exit-check are mutually exclusive",
                            ),
                        ));
                    }
                    if let (Some(&s_ord), Some(&e_ord)) =
                        (proc_order.get(&s_sym), proc_order.get(&e_sym))
                        && e_ord < s_ord
                    {
                        let e_str = self.interner.resolve_original(e_sym).unwrap_or("?");
                        let s_str = self.interner.resolve_original(s_sym).unwrap_or("?");
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::SuspiciousPerformThru,
                            Some(*span),
                            format!("{e_str} is defined before {s_str}"),
                        ));
                    }
                }
                Stmt::GoTo {
                    targets,
                    depending_on: None,
                    span,
                } => {
                    if let [target] = targets.as_slice()
                        && target.qualifiers.is_empty()
                        && section_set.contains_key(&target.base)
                        && cur_sec != Some(target.base)
                    {
                        let sec_str = self.interner.resolve_original(target.base).unwrap_or("?");
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::GotoSection,
                            Some(*span),
                            format!("GO TO SECTION '{sec_str}'"),
                        ));
                    }
                }
                Stmt::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    self.check_stmts_control_flow(then_body, cur_sec, proc_order, section_set);
                    self.check_stmts_control_flow(else_body, cur_sec, proc_order, section_set);
                }
                Stmt::Evaluate {
                    branches,
                    when_other,
                    ..
                } => {
                    for EvaluateWhenBranch { body, .. } in branches {
                        self.check_stmts_control_flow(body, cur_sec, proc_order, section_set);
                    }
                    self.check_stmts_control_flow(when_other, cur_sec, proc_order, section_set);
                }
                Stmt::PerformInline { body, .. } => {
                    self.check_stmts_control_flow(body, cur_sec, proc_order, section_set);
                }
                Stmt::Search {
                    at_end, when_arms, ..
                } => {
                    self.check_stmts_control_flow(at_end, cur_sec, proc_order, section_set);
                    for (_, b) in when_arms {
                        self.check_stmts_control_flow(b, cur_sec, proc_order, section_set);
                    }
                }
                _ => {}
            }
        }
    }
}
