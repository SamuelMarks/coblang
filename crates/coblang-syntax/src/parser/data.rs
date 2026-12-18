//! `DATA DIVISION` section, `FD`/`SD`/`RD`, `SCREEN`, and arbitrary-order `01`..`88` entry parser.

use coblang_common::{LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};

use crate::ast::{
    BlankWhenZeroMode, Cobol60ClassKind, Cobol60EditKind, Cobol60ElementarySpec,
    Cobol60PointClause, Cobol60PointDirection, Cobol60PointUnit, Cobol60SignPresence,
    Cobol60SizeClause, Cobol60SizeUnit, DataClauseCounts, DataDivision, DataEntry, DataEntryName,
    ExternalLinkage, FdOrSd, FdSdEntry, FdSyntaxMeta, FigurativeValue, GlobalVisibility,
    JustificationMode, KeyOrder, LengthVariability, LinageSpec, OccursClause, OccursKeySpec,
    OccursSyntaxMeta, OccursUpperBound, RdEntry, RecordSizeClause, RenamesRange, ResidencyKind,
    ScreenEntry, SignClause, SignPlacement, SignSeparation, StorageLinkageFlags, SyncAlignment,
    TypeRole, UsageKind, ValueAtom, ValueClause, ValueKeywordForm, ValueRange,
};
use crate::parser::Parser;
use crate::token::TokenKind;

impl Parser<'_> {
    /// Parses optional `DATA DIVISION.` across all six COBOL data sections.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_optional_data_division(&mut self) -> Result<DataDivision> {
        let start = self.current_span();
        if self.at_word_pair("DATA", "DIVISION") {
            self.advance();
            self.advance();
            self.consume_header_period();
        } else if self.starts_data_division_body_without_header() {
            self.emit_missing_header(start, "DATA DIVISION");
        } else {
            return Ok(DataDivision::default());
        }

        let mut data = DataDivision {
            span: Some(start),
            ..DataDivision::default()
        };

        while !self.at_eof()
            && !self.starts_after_data_division()
            && !crate::parser::stmt::is_verb_starter(self.current_word())
        {
            if self.consume_word_pair("FILE", "SECTION") {
                if self.consume_data_section_period() {
                    self.parse_file_section(&mut data.file_section)?;
                }
            } else if self.consume_word_pair("WORKING-STORAGE", "SECTION") {
                if self.consume_data_section_period() {
                    self.parse_storage_entries(&mut data.working_storage)?;
                }
            } else if self.at_word_pair("CONSTANT", "SECTION") {
                self.parse_constant_section(&mut data.working_storage)?;
            } else if self.at_word_pair("LOCAL-STORAGE", "SECTION") {
                let sec_sp = self.current_span();
                self.advance();
                self.advance();
                if self.dialect.is_strict_standard_cobol()
                    && self.dialect.base_dialect.is_cobol85_or_earlier()
                {
                    self.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0009DialectUnconformable,
                        Some(sec_sp),
                        format!(
                            "LOCAL-STORAGE SECTION does not conform to {}",
                            self.dialect.base_dialect.display_label()
                        ),
                    ));
                }
                if self.consume_data_section_period() {
                    self.parse_storage_entries(&mut data.local_storage)?;
                }
            } else if self.consume_word_pair("LINKAGE", "SECTION") {
                if self.consume_data_section_period() {
                    self.parse_storage_entries(&mut data.linkage)?;
                }
            } else if self.at_word_pair("REPORT", "SECTION") {
                let sec_sp = self.current_span();
                self.advance();
                self.advance();
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::ReportWriter,
                    "REPORT SECTION",
                    sec_sp,
                );
                if self.consume_data_section_period() {
                    self.parse_report_section(&mut data.report_section)?;
                }
            } else if self.consume_word_pair("SCREEN", "SECTION") {
                if self.consume_data_section_period() {
                    self.parse_screen_section(&mut data.screen_section)?;
                }
            } else if self.at_word_pair("COMMUNICATION", "SECTION") {
                let sec_sp = self.current_span();
                self.advance();
                self.advance();
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::CommunicationSection,
                    "COMMUNICATION SECTION",
                    sec_sp,
                );
                if self.consume_data_section_period() {
                    self.parse_communication_section(&mut data.communication_section)?;
                }
            } else if matches!(self.current_word(), Some("FD" | "SD")) {
                self.emit_missing_header(self.current_span(), "FILE SECTION");
                self.parse_file_section(&mut data.file_section)?;
            } else if self.peek_level_number().is_some() {
                self.emit_missing_header(self.current_span(), "WORKING-STORAGE SECTION");
                self.parse_storage_entries(&mut data.working_storage)?;
            } else if self.at_section_header() {
                self.emit_syntax_error(self.current_span(), "syntax error, unexpected Identifier");
                break;
            } else if matches!(self.peek().kind, TokenKind::Lt | TokenKind::Eq) {
                break;
            } else {
                self.emit_syntax_error(self.current_span(), "unexpected token in DATA DIVISION");
                self.consume_to_period();
            }
        }

        data.span = Some(start.merge(self.current_span()));
        Ok(data)
    }

    /// Parses `CONSTANT SECTION.` entries and marks each entry with [`ResidencyKind::ConstantSection`].
    ///
    /// # Arguments
    ///
    /// * `out` - Output storage entry vector.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_constant_section(&mut self, out: &mut Vec<DataEntry>) -> Result<()> {
        let sec_sp = self.current_span();
        self.advance();
        self.advance();
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ConstantSection,
            "CONSTANT SECTION",
            sec_sp,
        );
        if self.consume_data_section_period() {
            let start_len = out.len();
            self.parse_storage_entries(out)?;
            for entry in out.get_mut(start_len..).unwrap_or(&mut []) {
                if entry.flags.residency == ResidencyKind::AutomaticOrStatic {
                    entry.flags.residency = ResidencyKind::ConstantSection;
                }
            }
        }
        Ok(())
    }

    /// Returns `true` when positioned at a `DATA DIVISION` section, `FD`/`SD`, or level-number without `DATA DIVISION.`.
    #[must_use]
    pub(super) fn starts_data_division_body_without_header(&self) -> bool {
        (matches!(
            self.current_word(),
            Some(
                "FILE"
                    | "WORKING-STORAGE"
                    | "CONSTANT"
                    | "LOCAL-STORAGE"
                    | "LINKAGE"
                    | "REPORT"
                    | "SCREEN"
                    | "COMMUNICATION"
            )
        ) && self.peek_word_at(1, "SECTION"))
            || matches!(self.current_word(), Some("FD" | "SD"))
            || self.peek_level_number().is_some()
    }

    /// Consumes `.` after a `DATA DIVISION` section header, handling `cobol85` optional periods vs strict errors.
    fn consume_data_section_period(&mut self) -> bool {
        if self.consume_period() {
            return true;
        }
        if self.dialect.format_variant != coblang_diag::dialect_conf::SourceFormatVariant::Cobol85
            && !self.is_explicitly_relaxed()
            && matches!(self.peek().kind, TokenKind::IntegerLit(_))
        {
            self.emit_syntax_error(self.current_span(), "syntax error, unexpected Literal");
            while !self.at_end_or_period() && !self.starts_after_data_division() {
                self.advance();
            }
            let _ignored = self.consume_period();
            return false;
        }
        self.emit_optional_period_warning(self.current_span());
        true
    }

    /// Parses `FD` and `SD` entries inside `FILE SECTION.`.
    ///
    /// # Arguments
    ///
    /// * `out` - Output `FD`/`SD` vector.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_file_section(&mut self, out: &mut Vec<FdSdEntry>) -> Result<()> {
        while !self.at_eof()
            && !self.starts_after_data_division()
            && !self.starts_other_data_section()
            && !crate::parser::stmt::is_verb_starter(self.current_word())
        {
            let kind = if self.consume_word("FD") {
                FdOrSd::Fd
            } else if self.consume_word("SD") {
                FdOrSd::Sd
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "expected `FD` or `SD` in FILE SECTION",
                );
                self.consume_to_period();
                continue;
            };
            out.push(self.parse_single_fd_sd_entry(kind)?);
        }
        Ok(())
    }

    /// Parses a single `FD` or `SD` entry and its subordinate record hierarchy.
    ///
    /// # Arguments
    ///
    /// * `kind` - Whether the entry header opened with `FD` or `SD`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_single_fd_sd_entry(&mut self, kind: FdOrSd) -> Result<FdSdEntry> {
        let start = self.current_span();
        let file_name = if let Some(cur_w) = self.current_word()
            && (is_fd_clause_keyword(Some(cur_w))
                || matches!(cur_w, "INPUT" | "OUTPUT" | "I-O" | "EXTEND"))
        {
            self.emit_syntax_error(
                self.current_span(),
                &format!("syntax error, unexpected {cur_w}, expecting Identifier"),
            );
            self.advance();
            self.interner.intern("__MISSING_FD")?
        } else if let Some((sym, _, _)) = self.eat_word() {
            sym
        } else {
            self.emit_syntax_error(start, "expected file-name after `FD`/`SD`");
            self.interner.intern("__MISSING_FD")?
        };

        let mut acc = FdEntryClauseAccum::new();
        while !self.at_end_or_period() && !self.starts_after_data_division() {
            self.step_fd_sd_clause(&mut acc);
        }
        if !self.consume_period() && self.at_eof() && !acc.emitted_eof_err {
            self.emit_syntax_error(self.current_span(), "expected `.` at end of `FD` entry");
        }
        let after_fd_span = self.current_span();
        let mut records = Vec::new();
        self.parse_storage_entries(&mut records)?;
        Ok(FdSdEntry {
            kind,
            file_name,
            external: acc.external,
            global: acc.global,
            record_size: acc.record_size,
            linage: acc.linage,
            reports: acc.reports,
            report_spans: acc.report_spans,
            label_records_span: acc.label_records_span,
            data_records_span: acc.data_records_span,
            record_clause_span: acc.record_clause_span,
            after_fd_span,
            code_set: acc.code_set,
            syntax_meta: acc.syntax_meta,
            records,
            span: start,
        })
    }

    /// Parses a single `FD`/`SD` header sub-clause into `acc`.
    ///
    /// # Arguments
    ///
    /// * `acc` - Mutable [`FdEntryClauseAccum`] receiving parsed `FD`/`SD` clauses.
    fn step_fd_sd_clause(&mut self, acc: &mut FdEntryClauseAccum) {
        let _ignored = self.consume_word("IS");
        let cl_sp = self.current_span();
        if self.consume_word("EXTERNAL") {
            self.reject_in_pre_cobol85("EXTERNAL clause", cl_sp);
            let alias = if self.consume_word("AS") {
                self.eat_any_word_or_string_sym().map(|p| p.0)
            } else {
                None
            };
            acc.external = ExternalLinkage::External(alias);
        } else if self.consume_word("GLOBAL") {
            self.reject_in_pre_cobol85("GLOBAL clause", cl_sp);
            acc.global = GlobalVisibility::Global;
        } else if self.consume_word("LABEL") {
            acc.label_records_span = Some(cl_sp);
            let _ignored = self.consume_any_word(&["RECORD", "RECORDS"]);
            let _ignored = self.consume_any_word(&["IS", "ARE"]);
            while !self.at_end_or_period() && !is_fd_clause_keyword(self.current_word()) {
                self.advance();
            }
        } else if self.consume_word("VALUE") {
            self.parse_fd_value_of_clause(cl_sp, &mut acc.syntax_meta);
        } else if self.consume_word("DATA") {
            acc.data_records_span = Some(cl_sp);
            let _ignored = self.consume_any_word(&["RECORD", "RECORDS"]);
            let _ignored = self.consume_any_word(&["IS", "ARE"]);
            while !self.at_end_or_period() && !is_fd_clause_keyword(self.current_word()) {
                self.advance();
            }
        } else if self.consume_word("BLOCK") {
            let _ignored = self.consume_word("CONTAINS");
            while !self.at_end_or_period() && !is_fd_clause_keyword(self.current_word()) {
                self.advance();
            }
        } else if self.consume_word("RECORDING") {
            let _ignored = self.consume_word("MODE");
            let _ignored = self.consume_word("IS");
            if let Some((rm_sym, _, _)) = self.eat_word() {
                acc.syntax_meta.recording_mode = Some((rm_sym, cl_sp));
            }
        } else if self.consume_word("RECORD") {
            if self.consume_word("DELIMITER") {
                let _ignored = self.consume_word("IS");
                let _ignored = self.eat_word();
            } else {
                if acc.record_size.is_some() {
                    if self.is_explicitly_relaxed() {
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            coblang_diag::WarningGroup::Others,
                            Some(cl_sp),
                            String::from("duplicate RECORD clause"),
                        ));
                    } else {
                        self.emit_syntax_error(cl_sp, "duplicate RECORD clause");
                    }
                }
                acc.record_clause_span = Some(cl_sp);
                acc.record_size =
                    Some(self.parse_record_size_clause_with_meta(&mut acc.syntax_meta, cl_sp));
            }
        } else if self.consume_word("LINAGE") {
            acc.linage = Some(self.parse_linage_clause());
        } else if self.consume_any_word(&["REPORT", "REPORTS"]) {
            self.parse_fd_report_list(
                &mut acc.reports,
                &mut acc.report_spans,
                &mut acc.emitted_eof_err,
            );
        } else if self.consume_word("CODE-SET") {
            acc.syntax_meta.code_set_span = Some(cl_sp);
            let _ignored = self.consume_word("IS");
            acc.code_set = self.eat_word().map(|t| t.0);
            if self.consume_word("FOR") {
                while !self.at_end_or_period() && !is_fd_clause_keyword(self.current_word()) {
                    let item_sp = self.current_span();
                    let path = self.parse_simple_qualified_syms();
                    if path.is_empty() {
                        break;
                    }
                    acc.syntax_meta.code_set_for_items.push((path, item_sp));
                }
            }
        } else {
            self.advance();
        }
    }

    /// Parses `VALUE OF <label-name> [IS] <literal-or-data-name> ...` on an `FD`/`SD` entry.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Span of the `VALUE` keyword.
    /// * `syntax_meta` - Mutable [`FdSyntaxMeta`] receiving `(target_sym, span)` pairs.
    fn parse_fd_value_of_clause(&mut self, cl_sp: SourceSpan, syntax_meta: &mut FdSyntaxMeta) {
        let _ignored = self.consume_word("OF");
        while !self.at_end_or_period() && !is_fd_clause_keyword(self.current_word()) {
            let Some((_, _, _)) = self.eat_word() else {
                break;
            };
            let _ignored = self.consume_word("IS");
            if matches!(self.peek().kind, TokenKind::StringLit { .. }) {
                self.advance();
                syntax_meta.value_of_clauses.push((None, cl_sp));
            } else if let Some((val_sym, _, _)) = self.eat_word() {
                let is_fig = match_figurative_word(self.sym_str(val_sym)).is_some();
                syntax_meta
                    .value_of_clauses
                    .push(((!is_fig).then_some(val_sym), cl_sp));
            } else {
                syntax_meta.value_of_clauses.push((None, cl_sp));
                break;
            }
        }
    }

    /// Parses `REPORT IS / REPORTS ARE r1 r2 ...` on an `FD` entry.
    ///
    /// # Arguments
    ///
    /// * `reports` - Output list of referenced report symbols.
    /// * `report_spans` - Output list of `(report_sym, span)` pairs.
    /// * `emitted_eof_err` - Flag set when a missing report-name error already reported EOF.
    fn parse_fd_report_list(
        &mut self,
        reports: &mut Vec<SymbolId>,
        report_spans: &mut Vec<(SymbolId, SourceSpan)>,
        emitted_eof_err: &mut bool,
    ) {
        let _ignored = self.consume_word("IS");
        let _ignored = self.consume_word("ARE");
        let mut saw_rep = false;
        while let Some((r, r_span, _)) = self.eat_word() {
            saw_rep = true;
            reports.push(r);
            report_spans.push((r, r_span));
            if is_fd_clause_keyword(self.current_word()) || self.at_period() {
                break;
            }
        }
        if !saw_rep {
            self.emit_syntax_error(self.current_span(), "expected report-name after `REPORT`");
            *emitted_eof_err = self.at_eof();
        }
    }

    /// Parses `RECORD CONTAINS ...` or `RECORD IS VARYING ...` on an `FD`/`SD`, populating `syntax_meta`.
    ///
    /// # Arguments
    ///
    /// * `syntax_meta` - Mutable [`FdSyntaxMeta`] receiving `DEPENDING ON` spans.
    /// * `_clause_span` - Opening `RECORD` token span.
    fn parse_record_size_clause_with_meta(
        &mut self,
        syntax_meta: &mut FdSyntaxMeta,
        _clause_span: SourceSpan,
    ) -> RecordSizeClause {
        let _ignored = self.consume_word("IS");
        if self.consume_word("VARYING") {
            let _ignored = self.consume_word("IN");
            let _ignored = self.consume_word("SIZE");
            let mut min_bytes = None;
            let mut max_bytes = None;
            let mut depending_on = None;
            if self.consume_word("FROM") {
                min_bytes = self.eat_u32_lit();
            } else if let Some(n) = self.eat_u32_lit() {
                min_bytes = Some(n);
            }
            if self.consume_word("TO") {
                max_bytes = self.eat_u32_lit();
            }
            let _ignored = self.consume_word("CHARACTERS");
            let _ignored = self.consume_word("BYTES");
            if self.consume_word("DEPENDING") {
                let _ignored = self.consume_word("ON");
                syntax_meta.depending_on_span = Some(self.current_span());
                depending_on = Some(self.parse_simple_qualified_syms());
            }
            RecordSizeClause::Varying {
                min_bytes,
                max_bytes,
                depending_on,
            }
        } else {
            let _ignored = self.consume_word("CONTAINS");
            let min_bytes = self.eat_u32_lit().unwrap_or(0);
            let max_bytes = if self.consume_word("TO") {
                self.eat_u32_lit()
            } else {
                None
            };
            let _ignored = self.consume_word("CHARACTERS");
            let _ignored = self.consume_word("BYTES");
            if self.consume_word("DEPENDING") {
                let _ignored = self.consume_word("ON");
                let dep_sp = self.current_span();
                syntax_meta.depending_on_span = Some(dep_sp);
                syntax_meta.contains_depending_span = Some(dep_sp);
                let dep = self.parse_simple_qualified_syms();
                RecordSizeClause::Varying {
                    min_bytes: Some(min_bytes),
                    max_bytes,
                    depending_on: Some(dep),
                }
            } else {
                RecordSizeClause::Contains {
                    min_bytes,
                    max_bytes,
                }
            }
        }
    }

    /// Parses `LINAGE IS n LINES [WITH FOOTING AT f] [LINES AT TOP t] [LINES AT BOTTOM b]`.
    fn parse_linage_clause(&mut self) -> LinageSpec {
        let span = self.current_span();
        let _ignored = self.consume_word("IS");
        let body_lines = self.parse_int_or_path();
        let _ignored = self.consume_word("LINES");
        let mut footing_at = None;
        let mut lines_at_top = None;
        let mut lines_at_bottom = None;
        while !self.at_end_or_period() && !is_fd_clause_keyword(self.current_word()) {
            let _ignored = self.consume_word("WITH");
            if self.consume_word("FOOTING") {
                let _ignored = self.consume_word("AT");
                footing_at = Some(self.parse_int_or_path());
            } else if self.consume_any_word(&["LINES", "AT"]) {
                let _ignored = self.consume_word("AT");
                if self.consume_word("TOP") {
                    lines_at_top = Some(self.parse_int_or_path());
                } else if self.consume_word("BOTTOM") {
                    lines_at_bottom = Some(self.parse_int_or_path());
                }
            } else {
                break;
            }
        }
        LinageSpec {
            body_lines,
            footing_at,
            lines_at_top,
            lines_at_bottom,
            span,
        }
    }

    /// Parses either a single `IntegerLit` symbol or a qualified identifier path.
    fn parse_int_or_path(&mut self) -> Vec<SymbolId> {
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            self.advance();
            vec![sym]
        } else {
            self.parse_simple_qualified_syms()
        }
    }

    /// Parses `01`..`88` [`DataEntry`] items until the next section, `FD`/`SD`, or division.
    ///
    /// # Arguments
    ///
    /// * `out` - Output [`DataEntry`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_storage_entries(&mut self, out: &mut Vec<DataEntry>) -> Result<()> {
        while !self.at_eof()
            && !self.starts_after_data_division()
            && !self.starts_other_data_section()
            && !matches!(self.current_word(), Some("FD" | "SD" | "RD"))
            && !crate::parser::stmt::is_verb_starter(self.current_word())
        {
            if self.at_section_header() || matches!(self.peek().kind, TokenKind::Lt | TokenKind::Eq)
            {
                break;
            }
            let Some((level, start_span)) = self.eat_level_number() else {
                self.emit_syntax_error(
                    self.current_span(),
                    "expected level-number (`01`..`49`, `66`, `77`, `78`, `88`) in DATA DIVISION",
                );
                self.consume_to_period();
                continue;
            };
            let entry = self.parse_single_data_entry(level, start_span)?;
            out.push(entry);
        }
        Ok(())
    }

    /// Diagnoses a `DataEntry` name that collides with an active reserved word, returning `true` when rejected.
    ///
    /// # Arguments
    ///
    /// * `sym` - Interned data item name symbol.
    /// * `span` - Source span of the identifier token.
    fn check_reserved_data_entry_name(&mut self, sym: SymbolId, span: SourceSpan) -> bool {
        if self.repo_user_functions.contains(&sym) {
            self.emit_syntax_error(span, "syntax error, unexpected user function name");
            return true;
        }
        let up = self.sym_str(sym).to_ascii_uppercase();
        if self.dialect.base_dialect == coblang_common::Dialect::Acu
            && !self.word_directives.unreserved_syms.contains(&sym)
            && matches!(up.as_str(), "ENCRYPTION" | "ALLOWING")
        {
            self.emit_syntax_error(span, &format!("syntax error, unexpected {up}"));
            return true;
        }
        if self.is_explicitly_relaxed() || self.word_directives.unreserved_syms.contains(&sym) {
            return false;
        }
        if self
            .word_directives
            .unsupported_reserved_syms
            .contains(&sym)
            || (up == "FILE" && self.dialect.reserved_words.contains("FILE"))
        {
            let orig = self.interner.resolve_original(sym).unwrap_or("word");
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(span),
                format!("'{orig}' is a reserved word, but isn't supported"),
            ));
            true
        } else if self.dialect.explicit_reserved_words.contains(&up)
            || (self.dialect.is_strict_standard_cobol() && self.dialect.is_reserved_word(&up))
        {
            self.emit_syntax_error(span, &format!("syntax error, unexpected {up}"));
            true
        } else {
            false
        }
    }

    /// Parses a single `DataEntry` whose level number `level` has just been consumed.
    ///
    /// # Arguments
    ///
    /// * `level` - Validated [`LevelNumber`].
    /// * `start_span` - Span of the level number token.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_single_data_entry(
        &mut self,
        level: LevelNumber,
        start_span: SourceSpan,
    ) -> Result<DataEntry> {
        let name = self.parse_data_entry_header_name(level);

        let mut entry = DataEntry {
            level,
            name,
            redefines: None,
            renames: None,
            picture: None,
            usage: None,
            sign: None,
            occurs: None,
            sync: SyncAlignment::Unsynchronized,
            justified: JustificationMode::StandardLeft,
            blank_when_zero: BlankWhenZeroMode::Normal,
            value: None,
            flags: if level == LevelNumber::Constant78 {
                StorageLinkageFlags {
                    residency: ResidencyKind::CompileTimeConstant,
                    ..StorageLinkageFlags::default()
                }
            } else {
                StorageLinkageFlags::default()
            },
            clause_counts: DataClauseCounts::default(),
            span: start_span,
        };
        if level == LevelNumber::Constant78 {
            if self.dialect.base_dialect == coblang_common::Dialect::Ibm
                && !self.is_explicitly_relaxed()
            {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(start_span),
                    String::from("78 VALUE does not conform to IBM COBOL"),
                ));
            } else {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::Constant78,
                    "78 VALUE",
                    start_span,
                );
            }
        }

        let mut ext_form = ExternalFormPresence::Absent;
        let mut prev_line = self.line_no_for_span(start_span);
        while !self.at_end_or_period() && !self.starts_after_data_division() {
            self.tick()?;
            if self.try_skip_listing_directive() {
                continue;
            }
            if (self.dialect.format_variant
                == coblang_diag::dialect_conf::SourceFormatVariant::Cobol85
                || self.dialect.base_dialect.is_cobol85_or_earlier())
                && self.line_no_for_span(self.current_span()) > prev_line
                && (self.peek_level_number().is_some() || self.starts_other_data_section())
            {
                break;
            }
            prev_line = self.line_no_for_span(self.current_span());
            self.parse_data_entry_clause(&mut entry, &mut ext_form)?;
        }

        let end_span = self.current_span();
        if !self.consume_period() {
            if self.dialect.format_variant
                == coblang_diag::dialect_conf::SourceFormatVariant::Cobol85
                || self.dialect.base_dialect.is_cobol85_or_earlier()
                || self.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Relaxed
            {
                self.emit_optional_period_warning(end_span);
            } else {
                self.emit_syntax_error(end_span, "expected `.` at end of data description entry");
            }
        }
        if ext_form == ExternalFormPresence::Present
            && entry.picture.is_none()
            && !matches!(self.peek_level_number(), Some(2..=49))
        {
            entry.picture = Some((self.interner.intern("X")?, start_span));
        }
        entry.span = start_span.merge(end_span);
        self.register_parsed_data_entry_metadata(&entry);
        Ok(entry)
    }

    /// Parses the leading data-name or implicit/explicit `FILLER` immediately following `level`.
    ///
    /// # Arguments
    ///
    /// * `level` - Validated [`LevelNumber`] of the entry.
    fn parse_data_entry_header_name(&mut self, level: LevelNumber) -> DataEntryName {
        let is_unnamed_88_val = level == LevelNumber::Condition88
            && matches!(self.current_word(), Some("VALID" | "INVALID"))
            && matches!(
                self.peek_word_str_at(1),
                Some("VALUE" | "VALUES" | "IS" | "ARE")
            );
        let cur_unreserved = match self.peek().kind {
            TokenKind::Word { sym, .. } => {
                self.word_directives.unreserved_syms.contains(&sym)
                    || (self.dialect.is_strict_standard_cobol()
                        && !self.dialect.is_reserved_word(self.sym_str(sym))
                        && !self.dialect.is_context_sensitive_word(self.sym_str(sym))
                        && !self
                            .peek_non_sep_at(1)
                            .is_some_and(|t| t.kind == TokenKind::Period))
            }
            _ => false,
        };
        let is_c60_starter = self.is_cobol60_elementary_clauses_enabled()
            && (matches!(
                self.current_word(),
                Some("SIZE" | "POINT" | "SIGNED" | "DOLLAR")
            ) || self.at_word_pair("ZERO", "SUPPRESS")
                || self.at_word_pair("CHECK", "PROTECT")
                || self.at_word_pair("FLOAT", "DOLLAR"));
        if (!cur_unreserved && self.consume_word("FILLER")) || is_unnamed_88_val {
            DataEntryName::Filler
        } else if !self.at_period()
            && !is_c60_starter
            && (cur_unreserved || !is_data_clause_starter(self.current_word()))
        {
            let name_sp = self.current_span();
            if let Some((sym, _, _)) = self.eat_word() {
                if !self.check_reserved_data_entry_name(sym, name_sp) {
                    let _ignored = self.declared_data_names.insert(sym);
                }
                DataEntryName::Named(sym)
            } else {
                DataEntryName::Filler
            }
        } else {
            DataEntryName::Filler
        }
    }

    /// Records constant values, elementary byte sizes, and condition-name sets for `entry`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Completed [`DataEntry`] AST node.
    fn register_parsed_data_entry_metadata(&mut self, entry: &DataEntry) {
        let DataEntryName::Named(sym) = entry.name else {
            return;
        };
        if entry.level == LevelNumber::Condition88 {
            self.condition_names.insert(sym);
        } else if entry.usage != Some(UsageKind::Bit)
            && !entry
                .picture
                .is_some_and(|(ps, _)| is_boolean_bit_pic(self.sym_str(ps)))
        {
            self.non_cond_data_names.insert(sym);
        }
        if (entry.level == LevelNumber::Constant78
            || entry.flags.residency == ResidencyKind::CompileTimeConstant)
            && let Some(vc) = &entry.value
            && let Some(v) = self
                .eval_const_int_slice(&vc.values, entry.level == LevelNumber::Constant78)
                .and_then(|n| u32::try_from(n).ok())
        {
            self.level_78_ints.insert(sym, v);
        } else if let Some(sz) = self.estimate_elementary_byte_size(entry) {
            self.data_item_sizes.insert(sym, sz);
        }
    }

    /// Parses one clause inside a `DataEntry` body.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    /// * `ext_form` - Mutable [`ExternalFormPresence`] state for CGI `EXTERNAL-FORM` items.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_data_entry_clause(
        &mut self,
        entry: &mut DataEntry,
        ext_form: &mut ExternalFormPresence,
    ) -> Result<()> {
        let _ignored = self.consume_word("IS");
        if self.at_word("ARE") && (self.peek_word_at(1, "VALID") || self.peek_word_at(1, "INVALID"))
        {
            self.advance();
        }
        if self.at_end_or_period() || self.starts_after_data_division() {
            return Ok(());
        }
        if self.consume_word("REDEFINES") {
            let prior_clauses = entry
                .clause_counts
                .pic_count
                .saturating_add(entry.clause_counts.usage_count)
                .saturating_add(entry.clause_counts.occurs_count)
                .saturating_add(entry.clause_counts.value_count);
            if prior_clauses > 0 {
                entry.clause_counts.redefines_not_first = true;
            }
            entry.clause_counts.redefines_count =
                entry.clause_counts.redefines_count.saturating_add(1);
            entry.redefines = self.eat_word().map(|t| t.0);
        } else if self.at_word("RENAMES") {
            let r_kw_span = self.current_span();
            self.advance();
            self.check_era_feature(
                coblang_diag::FeatureRuleKey::RenamesClause,
                "RENAMES clause",
                r_kw_span,
            );
            let r_span = self.current_span();
            let from = self.parse_simple_qualified_syms();
            let thru = if self.consume_any_word(&["THRU", "THROUGH"]) {
                Some(self.parse_simple_qualified_syms())
            } else {
                None
            };
            entry.renames = Some(RenamesRange {
                from,
                thru,
                span: r_span,
            });
        } else if matches!(self.current_word(), Some("PIC" | "PICTURE")) {
            self.parse_data_picture_clause(entry);
        } else if self.is_cobol60_elementary_clauses_enabled()
            && self.try_parse_cobol60_elementary_clause(entry)
        {
        } else if self.consume_word("USAGE") {
            let _ignored = self.consume_word("IS");
            if let Some(u) = self.try_parse_usage_or_typedef(entry)? {
                entry.clause_counts.usage_count = entry.clause_counts.usage_count.saturating_add(1);
                entry.usage = Some(u);
            }
        } else if is_bare_usage_keyword(self.current_word())
            || (self.is_acu_handle_word_enabled() && self.at_word("HANDLE"))
            || (self.dialect.base_dialect == coblang_common::Dialect::Acu
                && matches!(self.current_word(), Some("FLOAT" | "DOUBLE")))
        {
            entry.clause_counts.usage_count = entry.clause_counts.usage_count.saturating_add(1);
            entry.usage = self.parse_usage_kind_for_entry_with_mods(
                entry.name,
                &mut entry.flags.obj_ref_modifiers,
                &mut entry.flags.fn_ptr_prototype,
            );
        } else if self.consume_word("SIGN") {
            let _ignored = self.consume_word("IS");
            entry.sign = Some(self.parse_sign_clause());
        } else if matches!(self.current_word(), Some("LEADING" | "TRAILING")) {
            entry.sign = Some(self.parse_sign_clause());
        } else if self.at_word("OCCURS") {
            let occ_kw_span = self.current_span();
            self.advance();
            entry.clause_counts.occurs_count = entry.clause_counts.occurs_count.saturating_add(1);
            entry.occurs = Some(self.parse_occurs_clause_with_span(occ_kw_span));
        } else if self.consume_any_word(&["SYNCHRONIZED", "SYNC"]) {
            entry.sync = if self.consume_word("LEFT") {
                SyncAlignment::SyncLeft
            } else if self.consume_word("RIGHT") {
                SyncAlignment::SyncRight
            } else {
                SyncAlignment::SyncDefault
            };
        } else if self.consume_any_word(&["JUSTIFIED", "JUST"]) {
            let _ignored = self.consume_word("RIGHT");
            entry.justified = JustificationMode::JustifiedRight;
        } else if self.at_word("BLANK") {
            let bz_sp = self.current_span();
            self.advance();
            let _ignored = self.consume_word("WHEN");
            let _ignored = self.consume_word("ZERO");
            let _ignored = self.consume_word("ZEROS");
            let _ignored = self.consume_word("ZEROES");
            entry.blank_when_zero = BlankWhenZeroMode::BlankWhenZero;
            entry.clause_counts.blank_zero_span = Some(bz_sp);
        } else if matches!(self.current_word(), Some("VALUE" | "VALUES")) {
            self.parse_data_value_entry_clause(entry)?;
        } else {
            self.parse_data_storage_flag_clause(entry, ext_form)?;
        }
        Ok(())
    }

    /// Parses a `VALUE [IS]` or `VALUES [ARE]` clause inside a [`DataEntry`], validating singular/plural agreement.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_data_value_entry_clause(&mut self, entry: &mut DataEntry) -> Result<()> {
        let kw_span = self.current_span();
        let is_plural = self.consume_word("VALUES");
        if !is_plural {
            let _ignored = self.consume_word("VALUE");
        }
        entry.clause_counts.value_count = entry.clause_counts.value_count.saturating_add(1);
        let mut form = if is_plural {
            ValueKeywordForm::PluralValues
        } else {
            ValueKeywordForm::SingularValue
        };
        if !is_plural && self.at_word("ARE") {
            let bad_sp = self.current_span();
            self.advance();
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(bad_sp),
                String::from("syntax error, unexpected `ARE` after `VALUE`"),
            ));
        } else if is_plural && self.at_word("IS") {
            let bad_sp = self.current_span();
            self.advance();
            form = ValueKeywordForm::SingularValue;
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(bad_sp),
                String::from("syntax error, unexpected `IS` after `VALUES`"),
            ));
        }
        entry.clause_counts.value_form = form;
        let is_const = entry.level == LevelNumber::Constant78
            || entry.flags.residency == ResidencyKind::CompileTimeConstant;
        if is_const {
            entry.value = Some(self.parse_const_expr_value_clause(kw_span)?);
        } else {
            entry.value = Some(self.parse_value_clause_with_mode(kw_span, false)?);
        }
        Ok(())
    }

    /// Returns `true` when `CONSTANT` is recognized as a `01 ... CONSTANT` data clause keyword in the active dialect.
    #[must_use]
    fn is_01_constant_keyword_enabled(&self) -> bool {
        if self
            .dialect
            .explicit_not_reserved_words
            .contains("CONSTANT")
        {
            return false;
        }
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
                | coblang_common::Dialect::Cobol2002
                | coblang_common::Dialect::Cobol2014
                | coblang_common::Dialect::Cobol2023
        ) || self.is_explicitly_relaxed()
            || self.dialect.reserved_words.contains("CONSTANT")
            || self.dialect.explicit_reserved_words.contains("CONSTANT")
    }

    /// Parses the body of a `01 ... CONSTANT [IS] [GLOBAL] [AS expr | FROM name]` clause after `CONSTANT`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    /// * `const_sp` - Source span of the `CONSTANT` keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_01_constant_flag_clause(
        &mut self,
        entry: &mut DataEntry,
        const_sp: SourceSpan,
    ) -> Result<()> {
        entry.flags.residency = ResidencyKind::CompileTimeConstant;
        let mf_unconformable = self.dialect.base_dialect == coblang_common::Dialect::MicroFocus
            && !self.is_explicitly_relaxed()
            && self
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::Constant01)
                != Some(&coblang_diag::FeatureDisposition::Ok);
        if mf_unconformable {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(const_sp),
                String::from("01 CONSTANT does not conform to Micro Focus COBOL"),
            ));
            let mut open_parens = 0_i32;
            let mut bad_ident_sp = None;
            while !self.at_end_or_period() && !self.starts_after_data_division() {
                match self.peek().kind {
                    TokenKind::LParen => open_parens += 1,
                    TokenKind::RParen => open_parens = (open_parens - 1).max(0),
                    TokenKind::Word { sym, .. }
                        if !matches!(
                            self.kw_str(sym),
                            "IS" | "GLOBAL" | "AS" | "FROM" | "LENGTH" | "BYTE-LENGTH" | "OF"
                        ) && !self.level_78_ints.contains_key(&sym)
                            && bad_ident_sp.is_none() =>
                    {
                        bad_ident_sp = Some(self.current_span());
                    }
                    _ => {}
                }
                self.advance();
            }
            if let Some(id_sp) = bad_ident_sp {
                self.emit_syntax_error(id_sp, "syntax error, unexpected Identifier");
                if open_parens > 0 {
                    while !self.at_eof() && !self.starts_after_data_division() {
                        self.advance();
                    }
                }
            }
            entry.flags.residency = ResidencyKind::AutomaticOrStatic;
            entry.picture = Some((self.interner.intern("9")?, const_sp));
            return Ok(());
        }
        let _ignored = self.consume_word("IS");
        if self.at_word("GLOBAL") {
            let g_sp = self.current_span();
            self.advance();
            self.reject_in_pre_cobol85("GLOBAL clause", g_sp);
            entry.flags.global = GlobalVisibility::Global;
        }
        let has_from = self.consume_word("FROM");
        let has_as = !has_from && self.consume_word("AS");
        if (has_from
            || has_as
            || matches!(
                self.dialect.base_dialect,
                coblang_common::Dialect::Gnu
                    | coblang_common::Dialect::Default
                    | coblang_common::Dialect::MicroFocus
                    | coblang_common::Dialect::Cobol2023
            ))
            && !self.at_end_or_period()
        {
            let sp = self.current_span();
            if has_from && let Some((from_sym, from_sp, _)) = self.eat_word() {
                let from_kw = self.interner.lookup("FROM").unwrap_or(SymbolId::new(0));
                entry.value = Some(ValueClause {
                    values: vec![
                        ValueRange {
                            low: ValueAtom::Identifier(from_kw),
                            high: None,
                            span: const_sp,
                        },
                        ValueRange {
                            low: ValueAtom::Identifier(from_sym),
                            high: None,
                            span: from_sp,
                        },
                    ],
                    false_value: None,
                    span: sp,
                });
            } else {
                entry.value = Some(self.parse_const_expr_value_clause(sp)?);
            }
        }
        Ok(())
    }

    /// Parses storage residency/visibility/typedef clauses (`CONSTANT`, `EXTERNAL`, `GLOBAL`, `BASED`, `ANY/DYNAMIC LENGTH`, `TYPEDEF`, `TYPE`, `SAME AS`).
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    /// * `ext_form` - Mutable [`ExternalFormPresence`] state for CGI `EXTERNAL-FORM` items.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_data_storage_flag_clause(
        &mut self,
        entry: &mut DataEntry,
        ext_form: &mut ExternalFormPresence,
    ) -> Result<()> {
        if self.is_01_constant_keyword_enabled() && self.at_word("CONSTANT") {
            let const_sp = self.current_span();
            self.advance();
            self.parse_01_constant_flag_clause(entry, const_sp)?;
        } else if self.consume_cgi_or_alignment_clause(ext_form) {
        } else if self.at_word("EXTERNAL") {
            let ext_sp = self.current_span();
            self.advance();
            self.reject_in_pre_cobol85("EXTERNAL clause", ext_sp);
            let alias = if self.consume_word("AS") {
                self.eat_any_word_or_string_sym().map(|p| p.0)
            } else {
                None
            };
            entry.flags.external = ExternalLinkage::External(alias);
        } else if self.at_word("GLOBAL") {
            let glb_sp = self.current_span();
            self.advance();
            self.reject_in_pre_cobol85("GLOBAL clause", glb_sp);
            entry.flags.global = GlobalVisibility::Global;
        } else if self.consume_word("BASED") {
            entry.flags.residency = ResidencyKind::Based;
        } else if !self
            .dialect
            .explicit_not_reserved_words
            .contains("VOLATILE")
            && self.consume_word("VOLATILE")
        {
            // ISO 2023 / IBM `VOLATILE` data description clause.
        } else if self.consume_word_pair("ANY", "LENGTH") {
            entry.flags.length_mode = LengthVariability::AnyLength;
        } else if self.consume_word_pair("ANY", "NUMERIC") {
            entry.flags.length_mode = LengthVariability::AnyNumeric;
        } else if self.consume_word("DYNAMIC") {
            let _ignored = self.consume_word("LENGTH");
            entry.flags.length_mode = LengthVariability::DynamicLength;
        } else if self.try_parse_utf8_depending_or_property_clause(entry)?
            || self.try_parse_typedef_or_like_clause(entry)
        {
        } else if let Some(sn_role) = self.try_parse_special_names_data_role() {
            entry.flags.special_names_role = Some(sn_role);
        } else if self.try_parse_data_validation_clause(entry)? {
        } else if !self.is_explicitly_relaxed()
            && matches!(self.current_word(), Some("CONSTANT" | "HANDLE"))
        {
            let bad_sp = self.current_span();
            self.emit_syntax_error(bad_sp, "syntax error, unexpected Identifier");
            while !self.at_end_or_period() && !self.starts_after_data_division() {
                self.advance();
            }
            if entry.picture.is_none() && entry.usage.is_none() {
                entry.picture = Some((self.interner.intern("9")?, bad_sp));
            }
        } else {
            if entry.picture.is_none()
                && entry.usage.is_none()
                && entry.value.is_none()
                && entry.occurs.is_none()
                && entry.redefines.is_none()
                && entry.flags.cobol60.is_none()
                && let TokenKind::IntegerLit(sym) = self.peek().kind
                && self
                    .sym_str(sym)
                    .parse::<u8>()
                    .is_ok_and(|lv| (2..=49).contains(&lv))
            {
                entry.name = DataEntryName::Filler;
            }
            self.emit_syntax_error(
                self.current_span(),
                "unrecognized clause in data description entry",
            );
            self.advance();
        }
        Ok(())
    }

    /// Parses `BYTE-LENGTH [IS] n`, `DEPENDING [ON] name`, or `PROPERTY [WITH NO GET|SET]` data clauses.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn try_parse_utf8_depending_or_property_clause(
        &mut self,
        entry: &mut DataEntry,
    ) -> Result<bool> {
        if self.at_word("BYTE-LENGTH") && !self.peek_word_at(1, "OF") {
            let bl_sp = self.current_span();
            self.advance();
            self.check_cobol2023_feature("BYTE-LENGTH data clause", bl_sp);
            let _ignored = self.consume_word("IS");
            if let Some(atom) = self.parse_value_atom()?
                && let Some(n) = self
                    .eval_const_int_atom(&atom)
                    .and_then(|v| u32::try_from(v).ok())
            {
                entry.flags.utf8_byte_length = Some((n.max(1), bl_sp));
            }
            let _ignored = self.consume_any_word(&["BYTE", "BYTES"]);
            return Ok(true);
        }
        if self.at_word("DEPENDING") {
            let dep_sp = self.current_span();
            self.advance();
            let _ignored = self.consume_word("ON");
            let path = self.parse_simple_qualified_syms();
            entry.flags.pic_depending_on = Some((path, dep_sp));
            return Ok(true);
        }
        if self.consume_word("PROPERTY") {
            let mut access = crate::ast::data_div::DataPropertyAccess::GetAndSet;
            if self.consume_word("WITH") && self.consume_word("NO") {
                if self.consume_word("GET") {
                    access = crate::ast::data_div::DataPropertyAccess::SetOnly;
                } else if self.consume_word("SET") {
                    access = crate::ast::data_div::DataPropertyAccess::GetOnly;
                }
            }
            entry.flags.property = Some(access);
            return Ok(true);
        }
        Ok(false)
    }

    /// Parses `TYPEDEF`, `TYPE [TO]`, `SAME AS`, `LIKE`, or bare `<typedef>` usage clauses.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    fn try_parse_typedef_or_like_clause(&mut self, entry: &mut DataEntry) -> bool {
        if self.consume_word("TYPEDEF") {
            let _ignored = self.consume_word("IS");
            let strength = if self.consume_word("STRONG") {
                crate::ast::data_div::TypedefStrength::Strong
            } else {
                crate::ast::data_div::TypedefStrength::Weak
            };
            if let DataEntryName::Named(nm) = entry.name {
                let _ignored = self.declared_typedef_names.insert(nm);
            }
            entry.flags.type_role = match entry.flags.type_role {
                TypeRole::TypeInstance { type_sym, syntax } => TypeRole::Typedef {
                    base: Some((type_sym, syntax)),
                    strength,
                },
                _ => TypeRole::Typedef {
                    base: None,
                    strength,
                },
            };
            true
        } else if self.consume_word("TYPE") {
            let _ignored = self.consume_word("TO");
            if let Some((ty_sym, _, _)) = self.eat_word() {
                Self::record_typedef_ref_on_entry(
                    entry,
                    ty_sym,
                    crate::ast::data_div::TypeInstanceSyntax::TypeKeyword,
                );
            }
            true
        } else if self.consume_word_pair("SAME", "AS") {
            entry.flags.type_role = TypeRole::SameAs(self.parse_simple_qualified_syms());
            true
        } else if self.consume_word("LIKE") {
            let path = self.parse_simple_qualified_syms();
            let length_delta = self.parse_optional_like_delta();
            entry.flags.type_role = TypeRole::Like { path, length_delta };
            true
        } else if let TokenKind::Word { sym: ty_sym, .. } = self.peek().kind
            && self.declared_typedef_names.contains(&ty_sym)
        {
            self.advance();
            Self::record_typedef_ref_on_entry(
                entry,
                ty_sym,
                crate::ast::data_div::TypeInstanceSyntax::UsageKeyword,
            );
            true
        } else {
            false
        }
    }

    /// Attaches a referenced `TYPEDEF` symbol onto `entry`, preserving an existing `IS TYPEDEF` marker.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being parsed.
    /// * `ty_sym` - Referenced `TYPEDEF` [`SymbolId`].
    /// * `syntax` - Whether `TYPE [TO]` or `[USAGE]` was written.
    fn record_typedef_ref_on_entry(
        entry: &mut DataEntry,
        ty_sym: SymbolId,
        syntax: crate::ast::data_div::TypeInstanceSyntax,
    ) {
        entry.flags.type_role = match entry.flags.type_role {
            TypeRole::Typedef { strength, .. } => TypeRole::Typedef {
                base: Some((ty_sym, syntax)),
                strength,
            },
            _ => TypeRole::TypeInstance {
                type_sym: ty_sym,
                syntax,
            },
        };
    }

    /// Parses optional `([+|-]n)` length adjustment following `LIKE data-name`.
    fn parse_optional_like_delta(&mut self) -> i32 {
        if self.peek().kind != TokenKind::LParen {
            return 0;
        }
        self.enter_paren();
        let sign = if self.peek().kind == TokenKind::Minus {
            self.advance();
            -1_i32
        } else {
            if self.peek().kind == TokenKind::Plus {
                self.advance();
            }
            1_i32
        };
        let mut delta = 0_i32;
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            if let Ok(parsed) = self.sym_str(sym).parse::<i32>() {
                delta = parsed.saturating_mul(sign);
            }
            self.advance();
        }
        let _ignored = self.exit_paren();
        delta
    }

    /// Returns `true` when ACUCOBOL `USAGE FLOAT` / `USAGE DOUBLE` syntax is enabled in the active dialect.
    #[must_use]
    fn is_acu_float_double_enabled(&self) -> bool {
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Acu
                | coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
                | coblang_common::Dialect::Cobol2023
        ) || self.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Relaxed
            || self.dialect.reserved_words.contains("FLOAT")
            || self.dialect.reserved_words.contains("DOUBLE")
    }

    /// Parses either a standard computational/pointer `USAGE` or a `USAGE <typedef-name>` reference.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving either `Some(UsageKind)` or a `TypeRole` binding.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when synthesizing fallback `PICTURE` strings.
    fn try_parse_usage_or_typedef(&mut self, entry: &mut DataEntry) -> Result<Option<UsageKind>> {
        let is_std_usage = is_bare_usage_keyword(self.current_word())
            || (self.is_acu_float_double_enabled()
                && matches!(self.current_word(), Some("FLOAT" | "DOUBLE")))
            || (self.is_acu_handle_word_enabled() && self.at_word("HANDLE"));
        if is_std_usage {
            let mut obj_mods = crate::ast::data_div::ObjectRefModifiers::default();
            let mut fn_proto = None;
            let u =
                self.parse_usage_kind_for_entry_with_mods(entry.name, &mut obj_mods, &mut fn_proto);
            if matches!(u, Some(UsageKind::ObjectReference(_))) {
                entry.flags.obj_ref_modifiers = obj_mods;
            }
            if u == Some(UsageKind::FunctionPointer) {
                entry.flags.fn_ptr_prototype = fn_proto;
            }
            return Ok(u);
        }
        if !self.is_acu_handle_word_enabled() && self.at_word("HANDLE") {
            let h_sp = self.current_span();
            self.emit_syntax_error(h_sp, "syntax error, unexpected Identifier");
            while !self.at_end_or_period() && !self.starts_after_data_division() {
                self.advance();
            }
            entry.picture = Some((self.interner.intern("9")?, h_sp));
            return Ok(None);
        }
        if let Some((ty_sym, _, _)) = self.eat_word() {
            Self::record_typedef_ref_on_entry(
                entry,
                ty_sym,
                crate::ast::data_div::TypeInstanceSyntax::UsageKeyword,
            );
        }
        Ok(None)
    }

    /// Returns `true` when ACUCOBOL `HANDLE` usage syntax is active in the current dialect.
    #[must_use]
    pub(crate) fn is_acu_handle_word_enabled(&self) -> bool {
        if self.dialect.explicit_not_reserved_words.contains("HANDLE") {
            return false;
        }
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Acu
                | coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
        ) || self.dialect.reserved_words.contains("HANDLE")
    }

    /// Parses a `USAGE` representation for `entry_name`, including ACUCOBOL `HANDLE [OF type]`.
    ///
    /// # Arguments
    ///
    /// * `entry_name` - Declared [`DataEntryName`] of the data item.
    pub(crate) fn parse_usage_kind_for_entry(
        &mut self,
        entry_name: DataEntryName,
    ) -> Option<UsageKind> {
        if self.is_acu_handle_word_enabled() && self.consume_word("HANDLE") {
            let had_of = self.consume_any_word(&["OF", "IN"]);
            let subkind = if !self.at_end_or_period()
                && (had_of || !is_handle_stop_clause_word(self.current_word()))
                && let Some((sub_sym, sub_span, _)) = self.eat_word()
            {
                let sub_upper = self.sym_str(sub_sym).to_owned();
                match sub_upper.as_str() {
                    "THREAD" => crate::parser::HandleSubkind::Thread,
                    "WINDOW" | "SUBWINDOW" | "FONT" | "LAYOUT-MANAGER" => {
                        crate::parser::HandleSubkind::Window
                    }
                    "MENU" => {
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            coblang_diag::WarningGroup::Unfinished,
                            Some(sub_span),
                            String::from("HANDLE OF MENU is not implemented"),
                        ));
                        crate::parser::HandleSubkind::Menu
                    }
                    "LABEL" | "ENTRY-FIELD" | "PUSH-BUTTON" | "CHECK-BOX" | "RADIO-BUTTON"
                    | "COMBO-BOX" | "LIST-BOX" | "SCROLL-BAR" | "FRAME" | "BAR" | "TAB-CONTROL"
                    | "BITMAP" | "TREE-VIEW" | "WEB-BROWSER" | "ACTIVE-X" | "STATUS-BAR"
                    | "GRID" => {
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            coblang_diag::WarningGroup::Unfinished,
                            Some(sub_span),
                            String::from("HANDLE OF control-type is not implemented"),
                        ));
                        crate::parser::HandleSubkind::Control
                    }
                    _ => {
                        self.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0003Syntax,
                            Some(sub_span),
                            format!("unknown HANDLE type: {}", sub_upper.to_ascii_lowercase()),
                        ));
                        crate::parser::HandleSubkind::Generic
                    }
                }
            } else {
                crate::parser::HandleSubkind::Generic
            };
            if let DataEntryName::Named(sym) = entry_name {
                self.handle_items.insert(sym, subkind);
            }
            return Some(UsageKind::BinaryLongUnsigned);
        }
        self.parse_usage_kind()
    }

    /// Parses one of the 28 COBOL [`UsageKind`] storage representations.
    pub(crate) fn parse_usage_kind(&mut self) -> Option<UsageKind> {
        let (sym, sp, _) = self.eat_word()?;
        let kw = self.kw_str(sym).to_owned();
        let u = match kw.as_str() {
            "DISPLAY" => UsageKind::Display,
            "DISPLAY-1" => UsageKind::Display1,
            "NATIONAL" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::NationalUsage,
                    "USAGE NATIONAL",
                    sp,
                );
                UsageKind::National
            }
            "UTF-8" => {
                self.check_era_feature(coblang_diag::FeatureRuleKey::Utf8Usage, "USAGE UTF-8", sp);
                UsageKind::Utf8
            }
            "BINARY" | "COMP" | "COMPUTATIONAL" | "COMP-4" | "COMPUTATIONAL-4" => UsageKind::Binary,
            "COMP-5" | "COMPUTATIONAL-5" => UsageKind::Comp5,
            "PACKED-DECIMAL" | "COMP-3" | "COMPUTATIONAL-3" => {
                let saved = self.pos;
                let _ignored = self.consume_word("WITH");
                if self.consume_word_pair("NO", "SIGN") {
                    UsageKind::Comp6
                } else {
                    self.pos = saved;
                    UsageKind::PackedDecimal
                }
            }
            "COMP-6" | "COMPUTATIONAL-6" => UsageKind::Comp6,
            "COMP-X" | "COMPUTATIONAL-X" => UsageKind::CompX,
            "COMP-N" | "COMPUTATIONAL-N" => UsageKind::CompN,
            "COMP-1" | "COMPUTATIONAL-1" => {
                let is_bin = self
                    .word_directives
                    .comp1_directives
                    .iter()
                    .rev()
                    .find(|(off, _)| *off <= sp.start.as_u32())
                    .map_or_else(
                        || {
                            self.dialect
                                .feature_rules
                                .get(&coblang_diag::FeatureRuleKey::BinaryComp1)
                                == Some(&coblang_diag::FeatureDisposition::Ok)
                        },
                        |(_, b)| *b,
                    );
                if is_bin {
                    UsageKind::BinaryShortSigned
                } else {
                    UsageKind::FloatShort
                }
            }
            "FLOAT-SHORT" | "FLOAT" | "COMP-9" | "COMPUTATIONAL-9" => UsageKind::FloatShort,
            "COMP-2" | "COMPUTATIONAL-2" | "FLOAT-LONG" | "DOUBLE" | "COMP-10"
            | "COMPUTATIONAL-10" => UsageKind::FloatLong,
            "FLOAT-EXTENDED" | "COMP-15" | "COMPUTATIONAL-15" => UsageKind::FloatExtended,
            "FLOAT-DECIMAL-16" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::FloatDecimalUsage,
                    "FLOAT-DECIMAL-16",
                    sp,
                );
                UsageKind::FloatDecimal16
            }
            "FLOAT-DECIMAL-34" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::FloatDecimalUsage,
                    "FLOAT-DECIMAL-34",
                    sp,
                );
                UsageKind::FloatDecimal34
            }
            other => return self.parse_binary_c_or_pointer_usage(other, sp),
        };
        Some(u)
    }

    /// Parses C-sized `BINARY-*` / `SIGNED-*` / `UNSIGNED-*`, `BIT`, `INDEX`, pointer, or `OBJECT REFERENCE` usages.
    ///
    /// # Arguments
    ///
    /// * `kw` - Uppercase usage keyword consumed by [`Self::parse_usage_kind`].
    /// * `sp` - Source span of `kw`.
    fn parse_binary_c_or_pointer_usage(&mut self, kw: &str, sp: SourceSpan) -> Option<UsageKind> {
        let u = match kw {
            "BINARY-CHAR" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryCharUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryCharSigned
                }
            }
            "BINARY-SHORT" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryShortUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryShortSigned
                }
            }
            "BINARY-LONG" | "BINARY-INT" => {
                if self.reject_strict_binary_long(sp) {
                    return None;
                }
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryLongUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryLongSigned
                }
            }
            "SIGNED-CHAR" => UsageKind::BinaryCharSigned,
            "UNSIGNED-CHAR" => UsageKind::BinaryCharUnsigned,
            "SIGNED-SHORT" => UsageKind::BinaryShortSigned,
            "UNSIGNED-SHORT" => UsageKind::BinaryShortUnsigned,
            "SIGNED-INT" => UsageKind::BinaryLongSigned,
            "UNSIGNED-INT" => UsageKind::BinaryLongUnsigned,
            "SIGNED-LONG" => UsageKind::BinaryCLongSigned,
            "UNSIGNED-LONG" => UsageKind::BinaryCLongUnsigned,
            "BINARY-DOUBLE" | "BINARY-LONG-LONG" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryDoubleUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryDoubleSigned
                }
            }
            "BINARY-C-LONG" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryCLongUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryCLongSigned
                }
            }
            "BIT" => UsageKind::Bit,
            "INDEX" => UsageKind::Index,
            other => {
                let mut discarded_obj = crate::ast::data_div::ObjectRefModifiers::default();
                let mut discarded_fp = None;
                return self.parse_pointer_or_object_usage(
                    other,
                    &mut discarded_obj,
                    &mut discarded_fp,
                );
            }
        };
        Some(u)
    }

    /// Parses a standard `USAGE` keyword while capturing `OBJECT REFERENCE` modifiers or `FUNCTION-POINTER` prototypes.
    ///
    /// # Arguments
    ///
    /// * `entry_name` - Owning [`DataEntryName`].
    /// * `obj_mods` - Output [`crate::ast::data_div::ObjectRefModifiers`] receiver.
    /// * `fn_proto` - Output `FUNCTION-POINTER` prototype [`SymbolId`] receiver.
    fn parse_usage_kind_for_entry_with_mods(
        &mut self,
        entry_name: DataEntryName,
        obj_mods: &mut crate::ast::data_div::ObjectRefModifiers,
        fn_proto: &mut Option<SymbolId>,
    ) -> Option<UsageKind> {
        if self.at_word("OBJECT") {
            self.advance();
            return self.parse_pointer_or_object_usage("OBJECT", obj_mods, fn_proto);
        }
        if self.at_word("FUNCTION-POINTER") {
            self.advance();
            return self.parse_pointer_or_object_usage("FUNCTION-POINTER", obj_mods, fn_proto);
        }
        self.parse_usage_kind_for_entry(entry_name)
    }

    /// Parses `POINTER`, `PROGRAM-POINTER`, `PROCEDURE-POINTER`, `FUNCTION-POINTER`, or `OBJECT REFERENCE` usages.
    ///
    /// # Arguments
    ///
    /// * `kw` - Canonical uppercase usage keyword string.
    /// * `obj_mods` - Output [`crate::ast::data_div::ObjectRefModifiers`] when `kw == "OBJECT"`.
    /// * `fn_proto` - Output prototype [`SymbolId`] when `kw == "FUNCTION-POINTER"`.
    fn parse_pointer_or_object_usage(
        &mut self,
        kw: &str,
        obj_mods: &mut crate::ast::data_div::ObjectRefModifiers,
        fn_proto: &mut Option<SymbolId>,
    ) -> Option<UsageKind> {
        let u = match kw {
            "POINTER" => {
                if self.consume_word("TO") {
                    let _ignored = self.eat_word();
                } else if matches!(
                    self.peek().kind,
                    TokenKind::Word { sym, .. } if self.declared_typedef_names.contains(&sym)
                ) {
                    self.advance();
                }
                UsageKind::Pointer
            }
            "PROGRAM-POINTER" | "PROCEDURE-POINTER" => {
                if self.consume_word("TO")
                    || (!self.at_end_or_period() && !is_data_clause_starter(self.current_word()))
                {
                    let _ignored = self.consume_word("PROGRAM");
                    let _ignored = self.eat_word();
                }
                UsageKind::ProgramPointer
            }
            "FUNCTION-POINTER" => {
                let fp_sp = self.current_span();
                if self.dialect.is_strict_standard_cobol()
                    && self
                        .dialect
                        .base_dialect
                        .standard_era()
                        .is_some_and(|e| e < coblang_common::StandardEra::Cobol2014)
                {
                    self.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0009DialectUnconformable,
                        Some(fp_sp),
                        String::from("USAGE FUNCTION-POINTER does not conform to active dialect"),
                    ));
                }
                if self.consume_word("TO")
                    || self.at_word("FUNCTION")
                    || (!self.at_end_or_period() && !is_data_clause_starter(self.current_word()))
                {
                    let _ignored = self.consume_word("FUNCTION");
                    *fn_proto = self.eat_word().map(|t| t.0);
                }
                UsageKind::FunctionPointer
            }
            "ASYNC-HANDLE" => {
                let ah_sp = self.current_span();
                self.check_cobol2023_feature("USAGE ASYNC-HANDLE", ah_sp);
                UsageKind::AsyncHandle
            }
            "OBJECT" => {
                let _ignored = self.consume_word("REFERENCE");
                if self.consume_word("FACTORY") {
                    let _ignored = self.consume_word("OF");
                    obj_mods.compartment =
                        crate::ast::data_div::ObjectRefTargetCompartment::FactoryOf;
                }
                if self.at_word("ONLY") {
                    let only_sp = self.current_span();
                    self.advance();
                    obj_mods.polymorphism = crate::ast::data_div::ObjectRefPolymorphism::ExactOnly;
                    obj_mods.explicit_only_span = Some(only_sp);
                }
                let cls = if self.at_word("ACTIVE-CLASS")
                    || (!self.at_end_or_period() && !is_data_clause_starter(self.current_word()))
                {
                    self.eat_word().map(|t| t.0)
                } else {
                    None
                };
                UsageKind::ObjectReference(cls)
            }
            _ => return None,
        };
        Some(u)
    }

    /// Emits `syntax error, unexpected Identifier` and returns `true` when `BINARY-LONG` is disabled.
    ///
    /// # Arguments
    ///
    /// * `sp` - Source span of the `BINARY-LONG` / `BINARY-INT` token.
    fn reject_strict_binary_long(&mut self, sp: SourceSpan) -> bool {
        let is_allowed_reserved = self.dialect.explicit_reserved_words.contains("BINARY-LONG")
            || self.dialect.reserved_words.contains("BINARY-LONG");
        if self.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::DefaultStandard
            && self.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Strict
            && matches!(
                self.dialect.base_dialect,
                coblang_common::Dialect::Ibm
                    | coblang_common::Dialect::Cobol85
                    | coblang_common::Dialect::Bs2000
            )
            && !is_allowed_reserved
        {
            self.emit_syntax_error(sp, "syntax error, unexpected Identifier");
            true
        } else {
            false
        }
    }

    /// Parses `[SIGN IS] {LEADING | TRAILING} [SEPARATE [CHARACTER]]`.
    fn parse_sign_clause(&mut self) -> SignClause {
        let placement = if self.consume_word("LEADING") {
            SignPlacement::Leading
        } else {
            let _ignored = self.consume_word("TRAILING");
            SignPlacement::Trailing
        };
        let separation = if self.consume_word("SEPARATE") {
            let _ignored = self.consume_word("CHARACTER");
            SignSeparation::SeparateCharacter
        } else {
            SignSeparation::Embedded
        };
        SignClause {
            placement,
            separation,
        }
    }

    /// Parses `OCCURS [min TO] {max | UNBOUNDED} [TIMES] [DEPENDING ON ...] [KEY ...] [INDEXED BY ...]`.
    pub(crate) fn parse_occurs_clause(&mut self) -> OccursClause {
        let span = self.current_span();
        self.parse_occurs_clause_with_mode(span, true)
    }

    /// Parses the base `OCCURS [min TO] max [TIMES] [DEPENDING ON ...]` clause for a `REPORT SECTION`
    /// entry without consuming trailing `STEP` or report `VARYING` extensions.
    pub(crate) fn parse_report_occurs_base(&mut self) -> OccursClause {
        let span = self.current_span();
        self.parse_occurs_clause_with_mode(span, false)
    }

    /// Parses `OCCURS ...` anchored at `span` (the `OCCURS` keyword span).
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of the `OCCURS` keyword.
    fn parse_occurs_clause_with_span(&mut self, span: SourceSpan) -> OccursClause {
        self.parse_occurs_clause_with_mode(span, true)
    }

    /// Parses `OCCURS ...` anchored at `span`, optionally consuming ISO `VARYING` subclauses.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of the `OCCURS` keyword.
    /// * `allow_iso_varying` - `true` in `DATA DIVISION` tables, `false` in `REPORT SECTION` entries.
    fn parse_occurs_clause_with_mode(
        &mut self,
        span: SourceSpan,
        allow_iso_varying: bool,
    ) -> OccursClause {
        let mut meta = OccursSyntaxMeta::default();
        let (min, max) = if self.at_word("DYNAMIC") {
            let dyn_sp = self.current_span();
            self.advance();
            let spec = self.parse_dynamic_occurs_spec(dyn_sp);
            let lo = spec.from.unwrap_or(0);
            let hi = spec
                .to
                .map_or(OccursUpperBound::Unbounded, OccursUpperBound::Bounded);
            meta.dynamic_spec = Some(spec);
            (lo, hi)
        } else if let Some(lo) = self.eat_occurs_bound() {
            if self.consume_word("TO") {
                meta.has_to_clause = true;
                if self.consume_word("UNBOUNDED") {
                    (lo, OccursUpperBound::Unbounded)
                } else {
                    let hi = self.eat_occurs_bound().unwrap_or(lo);
                    (lo, OccursUpperBound::Bounded(hi))
                }
            } else {
                (lo, OccursUpperBound::Bounded(lo))
            }
        } else {
            let _ignored = self.consume_word("CAPACITY");
            let _ignored = self.eat_word();
            (0, OccursUpperBound::Unbounded)
        };
        let _ignored = self.consume_word("TIMES");

        let mut depending_on = None;
        let mut keys = Vec::new();
        let mut indexed_by = Vec::new();

        while !self.at_end_or_period() {
            if self.consume_word("DEPENDING") {
                let _ignored = self.consume_word("ON");
                meta.depending_on_span = Some(self.current_span());
                depending_on = Some(self.parse_simple_qualified_syms());
            } else if matches!(self.current_word(), Some("ASCENDING" | "DESCENDING")) {
                self.parse_occurs_key_clause(&indexed_by, &mut meta, &mut keys);
            } else if self.at_word("INDEXED") {
                let idx_sp = self.current_span();
                self.advance();
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::IndexedByClause,
                    "INDEXED BY clause",
                    idx_sp,
                );
                self.parse_occurs_indexed_by_list(&mut indexed_by);
            } else if allow_iso_varying && self.consume_word("VARYING") {
                self.parse_occurs_varying_list(span, &mut meta.varying_specs);
            } else if let Some(ref mut ds) = meta
                .dynamic_spec
                .as_mut()
                .filter(|_| self.at_word("INITIALIZED"))
            {
                self.advance();
                ds.initialized = true;
            } else {
                break;
            }
        }

        OccursClause {
            min,
            max,
            depending_on,
            keys,
            indexed_by,
            meta,
            span,
        }
    }

    /// Parses one `ASCENDING | DESCENDING [KEY [IS]] key-name ...` subclause inside `OCCURS`.
    ///
    /// # Arguments
    ///
    /// * `indexed_by` - Already-parsed `INDEXED BY` symbols (used to detect `INDEXED` before `KEY`).
    /// * `meta` - Mutable [`OccursSyntaxMeta`] recording key spans.
    /// * `keys` - Output [`OccursKeySpec`] list.
    fn parse_occurs_key_clause(
        &mut self,
        indexed_by: &[SymbolId],
        meta: &mut OccursSyntaxMeta,
        keys: &mut Vec<OccursKeySpec>,
    ) {
        let key_kw_sp = self.current_span();
        if !indexed_by.is_empty() && meta.indexed_before_key_span.is_none() {
            meta.indexed_before_key_span = Some(key_kw_sp);
        }
        let order = if self.consume_word("ASCENDING") {
            KeyOrder::Ascending
        } else {
            let _ignored = self.consume_word("DESCENDING");
            KeyOrder::Descending
        };
        let _ignored = self.consume_word("KEY");
        let _ignored = self.consume_word("IS");
        let mut key_paths = Vec::new();
        let mut path_spans = Vec::new();
        while !self.at_end_or_period()
            && !is_data_clause_starter(self.current_word())
            && !matches!(
                self.current_word(),
                Some("ASCENDING" | "DESCENDING" | "INDEXED" | "DEPENDING")
            )
        {
            let p_sp = self.current_span();
            let p = self.parse_simple_qualified_syms();
            if p.is_empty() {
                break;
            }
            key_paths.push(p);
            path_spans.push(p_sp);
        }
        meta.key_spans.push(path_spans);
        keys.push(OccursKeySpec {
            order,
            keys: key_paths,
        });
    }

    /// Parses `[CAPACITY [IN] cap-name] [FROM min] [TO max] [INITIALIZED]` after `OCCURS DYNAMIC` (`ISO/IEC 1989:2014`).
    ///
    /// # Arguments
    ///
    /// * `dyn_sp` - Source span of the `DYNAMIC` keyword.
    fn parse_dynamic_occurs_spec(
        &mut self,
        dyn_sp: SourceSpan,
    ) -> crate::ast::data_div::DynamicOccursSpec {
        if self.dialect.is_strict_standard_cobol()
            && self
                .dialect
                .base_dialect
                .standard_era()
                .is_some_and(|e| e < coblang_common::StandardEra::Cobol2014)
        {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(dyn_sp),
                String::from("OCCURS DYNAMIC does not conform to active dialect"),
            ));
        }
        let mut capacity_sym = None;
        let mut from = None;
        let mut to = None;
        let mut initialized = false;
        while !self.at_end_or_period() {
            if self.consume_word("CAPACITY") {
                let _ignored = self.consume_word("IN");
                if let Some((csym, _, _)) = self.eat_word() {
                    self.declared_data_names.insert(csym);
                    capacity_sym = Some(csym);
                }
            } else if self.consume_word("FROM") {
                from = self.eat_occurs_bound();
            } else if self.consume_word("TO") {
                to = self.eat_occurs_bound();
            } else if self.consume_word("INITIALIZED") {
                initialized = true;
            } else {
                break;
            }
        }
        crate::ast::data_div::DynamicOccursSpec {
            capacity_sym,
            from,
            to,
            initialized,
            span: dyn_sp,
        }
    }

    /// Parses `VARYING name-1 [FROM init] [BY step] ...` inside an ISO `OCCURS` clause.
    ///
    /// # Arguments
    ///
    /// * `span` - Enclosing `OCCURS` span used for era gating.
    /// * `varying_specs` - Mutable list of declared [`crate::ast::data_div::OccursVaryingSpec`]s.
    fn parse_occurs_varying_list(
        &mut self,
        span: SourceSpan,
        varying_specs: &mut Vec<crate::ast::data_div::OccursVaryingSpec>,
    ) {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ValidateStatement,
            "VARYING clause",
            span,
        );
        while !self.at_end_or_period()
            && !is_data_clause_starter(self.current_word())
            && !matches!(
                self.current_word(),
                Some("ASCENDING" | "DESCENDING" | "DEPENDING" | "INDEXED")
            )
        {
            let Some((idx_sym, _, _)) = self.eat_word() else {
                break;
            };
            self.declared_data_names.insert(idx_sym);
            let from = if self.consume_word("FROM") {
                self.parse_value_atom().ok().flatten()
            } else {
                None
            };
            let by = if self.consume_word("BY") {
                self.parse_value_atom().ok().flatten()
            } else {
                None
            };
            varying_specs.push(crate::ast::data_div::OccursVaryingSpec {
                index_sym: idx_sym,
                from,
                by,
            });
        }
    }

    /// Parses `[BY] index-name-1 ...` inside an `OCCURS` clause, rejecting qualified index names.
    ///
    /// # Arguments
    ///
    /// * `indexed_by` - Mutable list of declared index [`SymbolId`]s.
    fn parse_occurs_indexed_by_list(&mut self, indexed_by: &mut Vec<SymbolId>) {
        let _ignored = self.consume_word("BY");
        while !self.at_end_or_period()
            && !is_data_clause_starter(self.current_word())
            && !matches!(
                self.current_word(),
                Some("ASCENDING" | "DESCENDING" | "DEPENDING" | "VARYING")
            )
        {
            if let Some((idx_sym, idx_sp, _)) = self.eat_word() {
                let mut bad_qual = false;
                while self.consume_any_word(&["OF", "IN"]) {
                    bad_qual = true;
                    let _ignored = self.eat_word();
                }
                if bad_qual {
                    self.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(idx_sp),
                        String::from("`INDEXED BY` index-name cannot be qualified"),
                    ));
                } else {
                    indexed_by.push(idx_sym);
                }
            } else {
                break;
            }
        }
    }

    /// Parses `[IS | ARE] val [THRU high] ... [WHEN SET TO FALSE IS atom]` for non-constant data entries.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of the `VALUE` / `VALUES` keyword.
    /// * `_unused_fold` - Reserved compatibility parameter (`false` for storage/88 entries).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_value_clause_with_mode(
        &mut self,
        span: SourceSpan,
        _unused_fold: bool,
    ) -> Result<ValueClause> {
        let _ignored = self.consume_word("IS");
        let _ignored = self.consume_word("ARE");
        let _ignored = self.consume_word("FROM");

        let mut values = Vec::new();
        let mut false_value = None;

        while !self.at_end_or_period()
            && !self.starts_after_data_division()
            && !is_non_value_clause_starter(self.current_word())
            && !self.at_level88_validate_suffix()
        {
            if self.consume_word("WHEN")
                || (!values.is_empty() && (self.at_word("SET") || self.at_word("FALSE")))
            {
                let _ignored = self.consume_word("SET");
                let _ignored = self.consume_word("TO");
                let _ignored = self.consume_word("FALSE");
                let _ignored = self.consume_word("IS");
                false_value = self.parse_value_atom()?;
                break;
            }
            let r_span = self.current_span();
            let Some(low) = self.parse_value_atom()? else {
                break;
            };
            let high = if self.consume_any_word(&["THRU", "THROUGH"]) {
                self.parse_value_atom()?
            } else {
                None
            };
            values.push(ValueRange {
                low,
                high,
                span: r_span,
            });
        }

        Ok(ValueClause {
            values,
            false_value,
            span,
        })
    }

    /// Parses a compile-time constant expression (`78 ... VALUE` or `01 ... CONSTANT`) into [`ValueClause`] tokens,
    /// diagnosing unbalanced parentheses and misplaced operators (`syn_misc/0099`, `0101`, `0123`, `run_misc/0178`, `0179`).
    ///
    /// # Arguments
    ///
    /// * `span` - Opening span of the `VALUE` / `CONSTANT` value expression.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning constant expression tokens.
    fn parse_const_expr_value_clause(&mut self, span: SourceSpan) -> Result<ValueClause> {
        let _ignored = self.consume_word("IS");
        let _ignored = self.consume_word("ARE");
        let _ignored = self.consume_word("FROM");

        let mut values: Vec<ValueRange> = Vec::new();
        let mut state = ConstExprScanState::new();

        while !self.at_end_or_period()
            && !self.starts_after_data_division()
            && !is_non_value_clause_starter(self.current_word())
        {
            let tok = self.peek().clone();
            let t_sp = tok.span;
            if let Some(op_txt) = self.try_consume_const_expr_op(&tok.kind, t_sp, &mut state) {
                let s = self.interner.intern(op_txt)?;
                push_const_value_atom(&mut values, ValueAtom::Identifier(s), t_sp);
                continue;
            }
            if self.try_consume_infallible_const_literal(
                &tok.kind,
                t_sp,
                state.expect_operand,
                &mut values,
            ) {
                state.expect_operand = false;
                continue;
            }
            match tok.kind {
                TokenKind::IntegerLit(sym) => {
                    let raw = self.sym_str(sym).to_owned();
                    self.advance();
                    let op_txt = if raw.starts_with('-') { "-" } else { "+" };
                    let op_sym = self.interner.intern(op_txt)?;
                    let mag_sym = self.interner.intern(raw.get(1..).unwrap_or("0"))?;
                    push_const_value_atom(&mut values, ValueAtom::Identifier(op_sym), t_sp);
                    push_const_value_atom(&mut values, ValueAtom::Integer(mag_sym), t_sp);
                    state.expect_operand = false;
                }
                TokenKind::DecimalLit {
                    digits,
                    scale,
                    sign,
                } => {
                    self.advance();
                    let op_txt = if sign == crate::token::LiteralSign::Negative {
                        "-"
                    } else {
                        "+"
                    };
                    let op_sym = self.interner.intern(op_txt)?;
                    push_const_value_atom(&mut values, ValueAtom::Identifier(op_sym), t_sp);
                    push_unsigned_const_decimal(&mut values, digits, scale, t_sp);
                    state.expect_operand = false;
                }
                TokenKind::Word { sym, .. } => {
                    let kw = self.kw_str(sym).to_owned();
                    if !self.try_consume_simple_const_word_atom(sym, &kw, t_sp, &mut values) {
                        let is_byte_len = kw == "BYTE-LENGTH";
                        self.advance();
                        let _ignored = self.consume_word("OF");
                        if let TokenKind::StringLit { bytes, prefix } = &self.peek().kind {
                            let unit_len =
                                compute_const_string_unit_len(bytes, *prefix, is_byte_len);
                            self.advance();
                            let sz_sym = self.interner.intern(&unit_len.to_string())?;
                            push_const_value_atom(&mut values, ValueAtom::Integer(sz_sym), t_sp);
                        } else {
                            let target = self.parse_qualified_name()?;
                            let len_kw = self.interner.intern("LENGTH")?;
                            push_const_value_atom(&mut values, ValueAtom::Identifier(len_kw), t_sp);
                            push_const_value_atom(
                                &mut values,
                                ValueAtom::Identifier(target.base),
                                target.span,
                            );
                        }
                    }
                    state.expect_operand = false;
                }
                _ => break,
            }
        }

        if state.finish_and_has_error(self, span) {
            let zero_sym = self.interner.intern("0")?;
            let mut err_vals = Vec::with_capacity(1);
            push_const_value_atom(&mut err_vals, ValueAtom::Integer(zero_sym), span);
            return Ok(build_const_value_clause(err_vals, span));
        }

        Ok(build_const_value_clause(values, span))
    }

    /// Consumes a parenthesis or arithmetic/concatenation operator token inside a constant expression.
    ///
    /// # Arguments
    ///
    /// * `kind` - Peeked [`TokenKind`].
    /// * `t_sp` - Span of the peeked token.
    /// * `state` - Mutable [`ConstExprScanState`].
    fn try_consume_const_expr_op(
        &mut self,
        kind: &TokenKind,
        t_sp: SourceSpan,
        state: &mut ConstExprScanState,
    ) -> Option<&'static str> {
        let op_txt = match kind {
            TokenKind::LParen => {
                state.paren_depth += 1;
                state.expect_operand = true;
                "("
            }
            TokenKind::RParen => {
                if state.paren_depth == 0 {
                    self.emit_syntax_error(t_sp, "missing left parenthesis");
                    state.had_err = true;
                } else {
                    state.paren_depth -= 1;
                }
                state.expect_operand = false;
                ")"
            }
            TokenKind::Plus => {
                state.expect_operand = true;
                "+"
            }
            TokenKind::Minus => {
                state.expect_operand = true;
                "-"
            }
            TokenKind::Star | TokenKind::Slash | TokenKind::Ampersand => {
                let txt = match kind {
                    TokenKind::Star => "*",
                    TokenKind::Slash => "/",
                    _ => "&",
                };
                if state.expect_operand && !state.had_err {
                    self.emit_syntax_error(t_sp, &format!("'{txt}' operator misplaced"));
                    state.had_err = true;
                }
                state.expect_operand = true;
                txt
            }
            _ => return None,
        };
        self.advance();
        Some(op_txt)
    }

    /// Consumes a string, float, or non-split integer/decimal literal inside a constant expression.
    ///
    /// Returns `false` when `kind` is not a literal or is an adjacent signed integer/decimal that must be split into `(op, magnitude)`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Peeked [`TokenKind`].
    /// * `t_sp` - Span of the peeked token.
    /// * `expect_operand` - Whether the expression cursor currently expects an operand (no sign split needed).
    /// * `values` - Output [`ValueRange`] accumulator.
    fn try_consume_infallible_const_literal(
        &mut self,
        kind: &TokenKind,
        t_sp: SourceSpan,
        expect_operand: bool,
        values: &mut Vec<ValueRange>,
    ) -> bool {
        match kind {
            TokenKind::StringLit { bytes, prefix } => {
                let merged = self.consume_concatenated_const_string_lit(bytes.clone());
                push_const_value_atom(
                    values,
                    ValueAtom::String {
                        bytes: merged,
                        prefix: *prefix,
                    },
                    t_sp,
                );
                true
            }
            TokenKind::FloatLit(sym) => {
                let s = *sym;
                self.advance();
                push_const_value_atom(values, ValueAtom::Float(s), t_sp);
                true
            }
            TokenKind::IntegerLit(sym) => {
                let s = *sym;
                let has_sign = {
                    let raw = self.sym_str(s);
                    raw.starts_with('+') || raw.starts_with('-')
                };
                if !expect_operand && has_sign {
                    return false;
                }
                self.advance();
                push_const_value_atom(values, ValueAtom::Integer(s), t_sp);
                true
            }
            TokenKind::DecimalLit {
                digits,
                scale,
                sign,
            } => {
                if !expect_operand && *sign != crate::token::LiteralSign::Unsigned {
                    return false;
                }
                let atom = ValueAtom::Decimal {
                    digits: *digits,
                    scale: *scale,
                    sign: *sign,
                };
                self.advance();
                push_const_value_atom(values, atom, t_sp);
                true
            }
            _ => false,
        }
    }

    /// Consumes a string literal and any `-` / `&`-concatenated trailing string literals in a constant expression.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Initial string literal byte payload.
    fn consume_concatenated_const_string_lit(&mut self, mut bytes: Vec<u8>) -> Vec<u8> {
        self.advance();
        while matches!(self.peek().kind, TokenKind::Minus | TokenKind::Ampersand) {
            if let Some(TokenKind::StringLit { bytes: more, .. }) =
                self.peek_non_sep_at(1).map(|t| &t.kind)
            {
                let extra = more.clone();
                self.advance();
                self.skip_separators();
                self.advance();
                bytes.extend_from_slice(&extra);
            } else {
                break;
            }
        }
        bytes
    }

    /// Consumes non-`LENGTH OF` word atoms (`ALL`, `NEXT`, `START OF`, figuratives, or identifiers) in a constant expression.
    ///
    /// Returns `false` when the cursor sits on a `LENGTH` / `BYTE-LENGTH` / `SIZE` expression requiring caller handling.
    ///
    /// # Arguments
    ///
    /// * `sym` - Word [`SymbolId`].
    /// * `kw` - Uppercase keyword string of `sym`.
    /// * `t_sp` - Span of the word token.
    /// * `values` - Output [`ValueRange`] accumulator.
    fn try_consume_simple_const_word_atom(
        &mut self,
        sym: SymbolId,
        kw: &str,
        t_sp: SourceSpan,
        values: &mut Vec<ValueRange>,
    ) -> bool {
        if kw == "ALL" {
            let atom = self.parse_all_figurative_atom();
            push_const_value_atom(values, atom, t_sp);
            return true;
        }
        if kw == "NEXT" {
            self.advance();
            let next_sym = self.interner.lookup("NEXT").unwrap_or(sym);
            push_const_value_atom(values, ValueAtom::Identifier(next_sym), t_sp);
            return true;
        }
        if kw == "START" && self.peek_word_at(1, "OF") {
            self.advance();
            let _ignored = self.consume_word("OF");
            let st_sym = self.interner.lookup("START").unwrap_or(sym);
            push_const_value_atom(values, ValueAtom::Identifier(st_sym), t_sp);
            if let Some((tsym, tsp, _)) = self.eat_word() {
                push_const_value_atom(values, ValueAtom::Identifier(tsym), tsp);
            }
            return true;
        }
        if matches!(kw, "LENGTH" | "BYTE-LENGTH" | "SIZE")
            && (self.peek_word_at(1, "OF")
                || matches!(
                    self.peek_non_sep_at(1).map(|t| &t.kind),
                    Some(TokenKind::StringLit { .. } | TokenKind::Word { .. })
                ))
        {
            return false;
        }
        self.advance();
        let atom =
            match_figurative_word(kw).map_or(ValueAtom::Identifier(sym), ValueAtom::Figurative);
        push_const_value_atom(values, atom, t_sp);
        true
    }

    /// Evaluates a tokenized [`ValueRange`] slice to a signed 64-bit integer when all operands are known in the parser.
    ///
    /// # Arguments
    ///
    /// * `ranges` - Tokenized [`ValueRange`] slice from [`Self::parse_const_expr_value_clause`].
    /// * `left_to_right` - `true` for `78 VALUE` left-to-right precedence, `false` for `01 CONSTANT` normal precedence.
    #[must_use]
    fn eval_const_int_slice(&self, ranges: &[ValueRange], left_to_right: bool) -> Option<i64> {
        if let [single] = ranges {
            return self.eval_const_int_atom(&single.low);
        }
        let mut idx = 0_usize;
        self.eval_const_slice_expr(ranges, &mut idx, left_to_right)
    }

    /// Evaluates `+`/`-` (or all binary ops when `left_to_right`) over `ranges` starting at `idx`.
    ///
    /// # Arguments
    ///
    /// * `ranges` - Tokenized [`ValueRange`] slice.
    /// * `idx` - Mutable cursor index.
    /// * `left_to_right` - Active precedence mode.
    fn eval_const_slice_expr(
        &self,
        ranges: &[ValueRange],
        idx: &mut usize,
        left_to_right: bool,
    ) -> Option<i64> {
        if left_to_right {
            let mut acc = self.eval_const_slice_primary(ranges, idx, true)?;
            while let Some(op) = self.peek_const_op_str(ranges, *idx) {
                if !matches!(op, "+" | "-" | "*" | "/") {
                    break;
                }
                *idx += 1;
                let rhs = self.eval_const_slice_primary(ranges, idx, true)?;
                acc = match op {
                    "+" => acc.saturating_add(rhs),
                    "-" => acc.saturating_sub(rhs),
                    "*" => acc.saturating_mul(rhs),
                    _ => acc.checked_div(rhs).unwrap_or(0),
                };
            }
            Some(acc)
        } else {
            let mut acc = self.eval_const_slice_term(ranges, idx)?;
            while let Some(op) = self.peek_const_op_str(ranges, *idx) {
                if !matches!(op, "+" | "-") {
                    break;
                }
                *idx += 1;
                let rhs = self.eval_const_slice_term(ranges, idx)?;
                acc = if op == "-" {
                    acc.saturating_sub(rhs)
                } else {
                    acc.saturating_add(rhs)
                };
            }
            Some(acc)
        }
    }

    /// Evaluates `*`/`/` terms over `ranges` starting at `idx` under standard precedence.
    ///
    /// # Arguments
    ///
    /// * `ranges` - Tokenized [`ValueRange`] slice.
    /// * `idx` - Mutable cursor index.
    fn eval_const_slice_term(&self, ranges: &[ValueRange], idx: &mut usize) -> Option<i64> {
        let mut acc = self.eval_const_slice_primary(ranges, idx, false)?;
        while let Some(op) = self.peek_const_op_str(ranges, *idx) {
            if !matches!(op, "*" | "/") {
                break;
            }
            *idx += 1;
            let rhs = self.eval_const_slice_primary(ranges, idx, false)?;
            acc = if op == "*" {
                acc.saturating_mul(rhs)
            } else {
                acc.checked_div(rhs).unwrap_or(0)
            };
        }
        Some(acc)
    }

    /// Evaluates a primary constant atom, unary sign, `LENGTH <sym>`, or `(...)` over `ranges` at `idx`.
    ///
    /// # Arguments
    ///
    /// * `ranges` - Tokenized [`ValueRange`] slice.
    /// * `idx` - Mutable cursor index.
    /// * `left_to_right` - Active precedence mode.
    fn eval_const_slice_primary(
        &self,
        ranges: &[ValueRange],
        idx: &mut usize,
        left_to_right: bool,
    ) -> Option<i64> {
        if let Some(op) = self.peek_const_op_str(ranges, *idx) {
            match op {
                "+" => {
                    *idx += 1;
                    return self.eval_const_slice_primary(ranges, idx, left_to_right);
                }
                "-" => {
                    *idx += 1;
                    return self
                        .eval_const_slice_primary(ranges, idx, left_to_right)
                        .map(i64::saturating_neg);
                }
                "(" => {
                    *idx += 1;
                    let inner = self.eval_const_slice_expr(ranges, idx, left_to_right)?;
                    if self.peek_const_op_str(ranges, *idx) == Some(")") {
                        *idx += 1;
                    }
                    return Some(inner);
                }
                "LENGTH" => {
                    *idx += 1;
                    let t_vr = ranges.get(*idx)?;
                    let ValueAtom::Identifier(tsym) = t_vr.low else {
                        return None;
                    };
                    *idx += 1;
                    return self.data_item_sizes.get(&tsym).copied().map(i64::from);
                }
                _ => {}
            }
        }
        let vr = ranges.get(*idx)?;
        *idx += 1;
        self.eval_const_int_atom(&vr.low)
    }

    /// Returns the canonical operator/keyword string if `ranges[idx]` is a `ValueAtom::Identifier`.
    ///
    /// # Arguments
    ///
    /// * `ranges` - Tokenized [`ValueRange`] slice.
    /// * `idx` - Index to inspect.
    #[must_use]
    fn peek_const_op_str(&self, ranges: &[ValueRange], idx: usize) -> Option<&str> {
        match ranges.get(idx)?.low {
            ValueAtom::Identifier(sym) => Some(self.sym_str(sym)),
            _ => None,
        }
    }

    /// Evaluates `atom` to a signed 64-bit integer when it is an integer literal, hex byte literal (`<= 8` bytes), or known `78`/`CONSTANT` integer.
    ///
    /// # Arguments
    ///
    /// * `atom` - Candidate [`ValueAtom`].
    #[must_use]
    fn eval_const_int_atom(&self, atom: &ValueAtom) -> Option<i64> {
        match atom {
            ValueAtom::Integer(vsym) => self.sym_str(*vsym).parse::<i64>().ok(),
            ValueAtom::String { bytes, prefix }
                if matches!(
                    prefix,
                    crate::token::StringPrefix::HexH
                        | crate::token::StringPrefix::HexX
                        | crate::token::StringPrefix::HpOctal
                ) && !bytes.is_empty()
                    && bytes.len() <= 8 =>
            {
                let mut acc = 0_u64;
                for &b in bytes {
                    acc = (acc << 8) | u64::from(b);
                }
                i64::try_from(acc).ok()
            }
            ValueAtom::Identifier(isym) => self.level_78_ints.get(isym).copied().map(i64::from),
            _ => None,
        }
    }

    /// Parses an `ALL <literal | figurative>` atom assuming `self.at_word("ALL")` is true.
    pub(crate) fn parse_all_figurative_atom(&mut self) -> ValueAtom {
        self.advance();
        match &self.peek().kind {
            TokenKind::StringLit { bytes, .. } => {
                let b = bytes.clone();
                self.advance();
                ValueAtom::Figurative(FigurativeValue::All(b))
            }
            TokenKind::Word { sym, .. } => {
                let fig_opt = match self.sym_str(*sym) {
                    "ZERO" | "ZEROS" | "ZEROES" => Some(FigurativeValue::Zero),
                    "SPACE" | "SPACES" => Some(FigurativeValue::Space),
                    "QUOTE" | "QUOTES" => Some(FigurativeValue::Quote),
                    "HIGH-VALUE" | "HIGH-VALUES" => Some(FigurativeValue::HighValue),
                    "LOW-VALUE" | "LOW-VALUES" => Some(FigurativeValue::LowValue),
                    "NULL" | "NULLS" => Some(FigurativeValue::Null),
                    _ => None,
                };
                self.advance();
                ValueAtom::Figurative(fig_opt.unwrap_or_else(|| FigurativeValue::All(Vec::new())))
            }
            _ => ValueAtom::Figurative(FigurativeValue::All(Vec::new())),
        }
    }

    /// Parses a single literal, figurative constant, or constant identifier [`ValueAtom`].
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_value_atom(&mut self) -> Result<Option<ValueAtom>> {
        self.skip_separators();
        if self.at_word("ALL") {
            return Ok(Some(self.parse_all_figurative_atom()));
        }

        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::StringLit { mut bytes, prefix } => {
                self.advance();
                while matches!(self.peek().kind, TokenKind::Minus | TokenKind::Ampersand) {
                    if let Some(TokenKind::StringLit { bytes: more, .. }) =
                        self.peek_non_sep_at(1).map(|t| &t.kind)
                    {
                        let extra = more.clone();
                        self.advance();
                        self.advance();
                        bytes.extend_from_slice(&extra);
                    } else {
                        break;
                    }
                }
                Ok(Some(ValueAtom::String { bytes, prefix }))
            }
            TokenKind::IntegerLit(sym) => {
                self.advance();
                Ok(Some(ValueAtom::Integer(sym)))
            }
            TokenKind::DecimalLit {
                digits,
                scale,
                sign,
            } => {
                self.advance();
                Ok(Some(ValueAtom::Decimal {
                    digits,
                    scale,
                    sign,
                }))
            }
            TokenKind::FloatLit(sym) => {
                self.advance();
                Ok(Some(ValueAtom::Float(sym)))
            }
            TokenKind::Plus | TokenKind::Minus => {
                let is_neg = tok.kind == TokenKind::Minus;
                self.advance();
                match self.peek().kind {
                    TokenKind::IntegerLit(sym) => {
                        let raw = self.sym_str(sym).to_owned();
                        self.advance();
                        let signed = if is_neg {
                            format!("-{raw}")
                        } else {
                            format!("+{raw}")
                        };
                        let s_sym = self.interner.intern(&signed)?;
                        Ok(Some(ValueAtom::Integer(s_sym)))
                    }
                    TokenKind::DecimalLit { digits, scale, .. } => {
                        self.advance();
                        let sign = if is_neg {
                            crate::token::LiteralSign::Negative
                        } else {
                            crate::token::LiteralSign::Positive
                        };
                        Ok(Some(ValueAtom::Decimal {
                            digits,
                            scale,
                            sign,
                        }))
                    }
                    _ => Ok(None),
                }
            }
            TokenKind::Word { sym, .. } => self.parse_word_value_atom(sym),
            _ => Ok(None),
        }
    }

    /// Parses a word-headed [`ValueAtom`] (`LENGTH OF`, `BYTE-LENGTH OF`, `SIZE OF`, figurative constant, or identifier).
    ///
    /// # Arguments
    ///
    /// * `sym` - Leading word [`SymbolId`].
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_word_value_atom(&mut self, sym: SymbolId) -> Result<Option<ValueAtom>> {
        let w = self.kw_str(sym);
        if matches!(w, "LENGTH" | "BYTE-LENGTH" | "SIZE")
            && (self.peek_word_at(1, "OF")
                || matches!(
                    self.peek_non_sep_at(1).map(|t| &t.kind),
                    Some(TokenKind::StringLit { .. } | TokenKind::Word { .. })
                ))
        {
            let is_byte_len = w == "BYTE-LENGTH";
            self.advance();
            let _ignored = self.consume_word("OF");
            let sz = if let TokenKind::StringLit { bytes, prefix } = &self.peek().kind {
                let byte_count = bytes.len();
                let unit_len = if !is_byte_len
                    && matches!(
                        prefix,
                        crate::token::StringPrefix::NationalN
                            | crate::token::StringPrefix::NationalHexNX
                    ) {
                    byte_count / 2
                } else {
                    byte_count
                };
                self.advance();
                u32::try_from(unit_len).unwrap_or(u32::MAX)
            } else {
                let target = self.parse_qualified_name()?;
                self.data_item_sizes.get(&target.base).copied().unwrap_or(1)
            };
            let sz_sym = self.interner.intern(&sz.to_string())?;
            Ok(Some(ValueAtom::Integer(sz_sym)))
        } else if let Some(fig) = match_figurative_word(w) {
            self.advance();
            Ok(Some(ValueAtom::Figurative(fig)))
        } else {
            self.advance();
            Ok(Some(ValueAtom::Identifier(sym)))
        }
    }

    /// Estimates the storage byte size of an elementary [`DataEntry`] from its `PICTURE` and `USAGE`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Parsed [`DataEntry`].
    #[must_use]
    fn estimate_elementary_byte_size(&self, entry: &DataEntry) -> Option<u32> {
        if let Some((bl, _)) = entry.flags.utf8_byte_length {
            return Some(bl.max(1));
        }
        if let Some((pic_sym, _)) = entry.picture {
            let pic_raw = self.sym_str(pic_sym);
            let chars = pic_display_char_count(pic_raw).max(1);
            if pic_raw.bytes().any(|b| b.eq_ignore_ascii_case(&b'U'))
                || entry.usage == Some(UsageKind::Utf8)
            {
                return Some(chars.saturating_mul(4));
            }
            let mult = match entry.usage {
                Some(UsageKind::National) => 2,
                Some(UsageKind::PackedDecimal) => return Some(chars.div_ceil(2)),
                Some(
                    UsageKind::Binary | UsageKind::Comp5 | UsageKind::CompX | UsageKind::CompN,
                ) => {
                    if self.sym_str(pic_sym).contains('9') {
                        return Some(match chars {
                            0..=2 => 1,
                            3..=4 => 2,
                            5..=9 => 4,
                            _ => 8,
                        });
                    }
                    1
                }
                _ => 1,
            };
            return Some(chars.saturating_mul(mult));
        }
        if let Some(c60) = entry.flags.cobol60.as_deref()
            && let Some(sz) = c60.size
        {
            return Some(sz.count.max(1));
        }
        match entry.usage.as_ref()? {
            UsageKind::BinaryCharSigned | UsageKind::BinaryCharUnsigned => Some(1),
            UsageKind::BinaryShortSigned | UsageKind::BinaryShortUnsigned => Some(2),
            UsageKind::BinaryLongSigned
            | UsageKind::BinaryLongUnsigned
            | UsageKind::FloatShort
            | UsageKind::FloatDecimal16
            | UsageKind::Index => Some(4),
            UsageKind::BinaryCLongSigned | UsageKind::BinaryCLongUnsigned => {
                Some(u32::from(self.dialect.data_model.c_long_byte_width()))
            }
            UsageKind::BinaryDoubleSigned
            | UsageKind::BinaryDoubleUnsigned
            | UsageKind::FloatLong
            | UsageKind::FloatDecimal34
            | UsageKind::Pointer
            | UsageKind::ProgramPointer
            | UsageKind::FunctionPointer
            | UsageKind::AsyncHandle
            | UsageKind::ObjectReference(_) => Some(8),
            _ => None,
        }
    }

    /// Parses `RD` entries and report groups inside `REPORT SECTION.`.
    ///
    /// # Arguments
    ///
    /// * `out` - Output `RD` list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_report_section(&mut self, out: &mut Vec<RdEntry>) -> Result<()> {
        self.parse_report_section_m18(out)
    }

    /// Parses `01`..`49` screen description entries inside `SCREEN SECTION.`.
    ///
    /// # Arguments
    ///
    /// * `out` - Output screen entry list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_screen_section(&mut self, out: &mut Vec<ScreenEntry>) -> Result<()> {
        self.parse_screen_section_m19(out)
    }

    /// Peeks whether the current token is an `IntegerLit` (level number candidate).
    #[must_use]
    fn peek_level_number(&self) -> Option<u8> {
        let tok = self.peek_non_sep_at(0)?;
        if let TokenKind::IntegerLit(sym) = tok.kind {
            self.sym_str(sym).parse::<u8>().ok()
        } else {
            None
        }
    }

    /// Consumes a level-number `IntegerLit` (`01`..`49`, `66`, `77`, `78`, `88`), diagnosing invalid numbers.
    pub(crate) fn eat_level_number(&mut self) -> Option<(LevelNumber, SourceSpan)> {
        self.skip_separators();
        let tok = self.peek();
        let TokenKind::IntegerLit(sym) = tok.kind else {
            return None;
        };
        let span = tok.span;
        let raw_str = self.sym_str(sym).to_owned();
        self.advance();
        let raw_num = raw_str.parse::<u8>().unwrap_or(0);
        if let Ok(lvl) = LevelNumber::parse(raw_num) {
            Some((lvl, span))
        } else {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("invalid COBOL level-number `{raw_str}`"),
            ));
            Some((LevelNumber::Hierarchy(1), span))
        }
    }

    /// Consumes an unsigned `u32` integer literal if present.
    pub(crate) fn eat_u32_lit(&mut self) -> Option<u32> {
        self.skip_separators();
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            let val = self.sym_str(sym).parse::<u32>().ok()?;
            self.advance();
            Some(val)
        } else {
            None
        }
    }

    /// Consumes an `OCCURS` integer bound (literal or `78`-level constant symbol).
    fn eat_occurs_bound(&mut self) -> Option<u32> {
        self.skip_separators();
        if matches!(self.peek().kind, TokenKind::Plus | TokenKind::Minus) {
            let sp = self.current_span();
            self.advance();
            if matches!(
                self.peek().kind,
                TokenKind::IntegerLit(_) | TokenKind::DecimalLit { .. }
            ) {
                self.advance();
            }
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(sp),
                String::from("unsigned integer value expected in `OCCURS` bound"),
            ));
            return Some(1);
        }
        if let TokenKind::DecimalLit { sign, .. } = self.peek().kind {
            let sp = self.current_span();
            self.advance();
            let msg = if sign == crate::token::LiteralSign::Unsigned {
                "integer value expected in `OCCURS` bound"
            } else {
                "unsigned integer value expected in `OCCURS` bound"
            };
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(sp),
                String::from(msg),
            ));
            return Some(1);
        }
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            let sp = self.current_span();
            let raw = self.sym_str(sym).to_owned();
            self.advance();
            let trimmed_sign = raw.strip_prefix('+').or_else(|| raw.strip_prefix('-'));
            if trimmed_sign.is_some() {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(sp),
                    String::from("unsigned integer value expected in `OCCURS` bound"),
                ));
                return Some(1);
            }
            if let Ok(val) = raw.parse::<u128>()
                && val <= i64::MAX as u128
            {
                return Some(u32::try_from(val).unwrap_or(u32::MAX - 1));
            }
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("numeric literal '{raw}' exceeds limit '9223372036854775807'"),
            ));
            return Some(1);
        }
        if let TokenKind::Word { sym, .. } = self.peek().kind
            && let Some(&val) = self.level_78_ints.get(&sym)
        {
            self.advance();
            return Some(val);
        }
        None
    }

    /// Returns `true` when positioned at `PROCEDURE DIVISION` or unit end.
    #[must_use]
    pub(crate) fn starts_after_data_division(&self) -> bool {
        self.at_word_pair("PROCEDURE", "DIVISION")
            || self.at_word("FACTORY")
            || (self.at_word("OBJECT") && !self.peek_word_at(1, "REFERENCE"))
            || self.starts_nested_program()
            || self.at_end_unit_header()
    }

    /// Parses `PIC` / `PICTURE [IS] <picture-string>`, rejecting `PICTURE` under strict `COBOL-60`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving the parsed `PICTURE` string and span.
    fn parse_data_picture_clause(&mut self, entry: &mut DataEntry) {
        let pic_kw_sp = self.current_span();
        self.advance();
        if self.dialect.base_dialect == coblang_common::Dialect::Cobol60
            && self.dialect.is_strict_standard_cobol()
        {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(pic_kw_sp),
                String::from("PICTURE clause does not conform to COBOL-60"),
            ));
        }
        let _ignored = self.consume_word("IS");
        entry.clause_counts.pic_count = entry.clause_counts.pic_count.saturating_add(1);
        if let TokenKind::PictureString(sym) = self.peek().kind {
            let pic_span = self.current_span();
            self.advance();
            entry.picture = Some((sym, pic_span));
        }
    }

    /// Returns `true` when pre-`PICTURE` `COBOL-60`/`61`/`65` elementary Data Division clauses are active.
    #[must_use]
    const fn is_cobol60_elementary_clauses_enabled(&self) -> bool {
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Cobol60
                | coblang_common::Dialect::Cobol61
                | coblang_common::Dialect::Cobol61Extended
                | coblang_common::Dialect::Cobol65
        )
    }

    /// Parses one pre-`PICTURE` `COBOL-60`/`61` elementary clause (`SIZE`, `CLASS`, `POINT LOCATION`, `SIGNED`, or editing).
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving the parsed [`Cobol60ElementarySpec`] field.
    fn try_parse_cobol60_elementary_clause(&mut self, entry: &mut DataEntry) -> bool {
        let start = self.current_span();
        if self.consume_word("SIZE") {
            let _ignored = self.consume_word("IS");
            let count = self.eat_u32_lit().unwrap_or(0);
            let unit = if self.consume_any_word(&["CHARACTERS", "CHARACTER"]) {
                Cobol60SizeUnit::Characters
            } else if self.consume_any_word(&["DIGITS", "DIGIT"]) {
                Cobol60SizeUnit::Digits
            } else {
                Cobol60SizeUnit::Unspecified
            };
            Self::ensure_cobol60_spec(entry).size = Some(Cobol60SizeClause {
                count,
                unit,
                span: start.merge(self.current_span()),
            });
            true
        } else if self.consume_word("CLASS") {
            let _ignored = self.consume_word("IS");
            let cls = if self.consume_any_word(&["ALPHANUMERIC", "AN"]) {
                Some(Cobol60ClassKind::Alphanumeric)
            } else if self.consume_any_word(&["NUMERIC", "N"]) {
                Some(Cobol60ClassKind::Numeric)
            } else if self.consume_any_word(&["ALPHABETIC", "A"]) {
                Some(Cobol60ClassKind::Alphabetic)
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "expected `ALPHANUMERIC`, `NUMERIC`, or `ALPHABETIC` in `CLASS` clause",
                );
                None
            };
            if let Some(kind) = cls {
                Self::ensure_cobol60_spec(entry).class =
                    Some((kind, start.merge(self.current_span())));
            }
            true
        } else if self.consume_word("POINT") {
            let _ignored = self.consume_word("LOCATION");
            let _ignored = self.consume_word("IS");
            let direction = if self.consume_word("RIGHT") {
                Cobol60PointDirection::Right
            } else {
                let _ignored = self.consume_word("LEFT");
                Cobol60PointDirection::Left
            };
            let count = self.eat_u32_lit().unwrap_or(0);
            let unit = if self.consume_any_word(&["BITS", "BIT"]) {
                Cobol60PointUnit::Bits
            } else {
                let _ignored = self.consume_any_word(&["PLACES", "PLACE"]);
                Cobol60PointUnit::Places
            };
            Self::ensure_cobol60_spec(entry).point = Some(Cobol60PointClause {
                direction,
                count,
                unit,
                span: start.merge(self.current_span()),
            });
            true
        } else {
            self.try_parse_cobol60_sign_or_edit_clause(entry, start)
        }
    }

    /// Parses `SIGNED`, `ZERO SUPPRESS`, `CHECK PROTECT`, `FLOAT DOLLAR [SIGN]`, or `DOLLAR [SIGN]`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving the parsed [`Cobol60ElementarySpec`] field.
    /// * `start` - Opening span of the clause.
    fn try_parse_cobol60_sign_or_edit_clause(
        &mut self,
        entry: &mut DataEntry,
        start: SourceSpan,
    ) -> bool {
        if self.consume_word("SIGNED") {
            let spec = Self::ensure_cobol60_spec(entry);
            spec.sign = Cobol60SignPresence::Signed;
            spec.sign_span = Some(start);
            true
        } else if self.consume_word_pair("ZERO", "SUPPRESS") {
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::ZeroSuppress,
                start.merge(self.current_span()),
            ));
            true
        } else if self.consume_word_pair("CHECK", "PROTECT") {
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::CheckProtect,
                start.merge(self.current_span()),
            ));
            true
        } else if self.consume_word_pair("FLOAT", "DOLLAR") {
            let _ignored = self.consume_word("SIGN");
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::FloatDollarSign,
                start.merge(self.current_span()),
            ));
            true
        } else if self.consume_word("DOLLAR") {
            let _ignored = self.consume_word("SIGN");
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::DollarSign,
                start.merge(self.current_span()),
            ));
            true
        } else {
            false
        }
    }

    /// Initializes `entry.flags.cobol60` if unset and returns a mutable reference to it.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`].
    fn ensure_cobol60_spec(entry: &mut DataEntry) -> &mut Cobol60ElementarySpec {
        entry
            .flags
            .cobol60
            .get_or_insert_with(|| Box::new(Cobol60ElementarySpec::default()))
    }

    /// Returns `true` when positioned at the header of another `DATA DIVISION` section.
    #[must_use]
    pub(crate) fn starts_other_data_section(&self) -> bool {
        matches!(
            self.current_word(),
            Some(
                "FILE"
                    | "WORKING-STORAGE"
                    | "CONSTANT"
                    | "LOCAL-STORAGE"
                    | "LINKAGE"
                    | "REPORT"
                    | "SCREEN"
                    | "COMMUNICATION"
            )
        ) && self.peek_word_at(1, "SECTION")
    }
}

/// Maps a canonical uppercase COBOL word to its [`FigurativeValue`], if it is a figurative constant.
///
/// # Arguments
///
/// * `word` - Canonical uppercase word.
#[must_use]
pub(crate) fn match_figurative_word(word: &str) -> Option<FigurativeValue> {
    match word {
        "ZERO" | "ZEROS" | "ZEROES" => Some(FigurativeValue::Zero),
        "SPACE" | "SPACES" => Some(FigurativeValue::Space),
        "HIGH-VALUE" | "HIGH-VALUES" => Some(FigurativeValue::HighValue),
        "LOW-VALUE" | "LOW-VALUES" => Some(FigurativeValue::LowValue),
        "QUOTE" | "QUOTES" => Some(FigurativeValue::Quote),
        "NULL" | "NULLS" => Some(FigurativeValue::Null),
        _ => None,
    }
}

/// Checks if `w` starts an `FD`/`SD` sub-clause.
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
fn is_fd_clause_keyword(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "EXTERNAL"
                | "GLOBAL"
                | "BLOCK"
                | "RECORD"
                | "RECORDING"
                | "LABEL"
                | "VALUE"
                | "DATA"
                | "LINAGE"
                | "REPORT"
                | "REPORTS"
                | "CODE-SET"
        )
    )
}

/// Counts expanded character positions in a raw `PICTURE` string (e.g. `X(479)` -> `479`, `XX` -> `2`).
///
/// # Arguments
///
/// * `pic` - Raw `PICTURE` string.
#[must_use]
fn pic_display_char_count(pic: &str) -> u32 {
    let bytes = pic.as_bytes();
    let mut i = 0;
    let mut total = 0_u32;
    let mut prevcounted = false;
    while let Some(&b) = bytes.get(i) {
        if b == b'(' {
            let start = i + 1;
            let mut end = start;
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
            if let Some(rep) = pic
                .get(start..end)
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|_| prevcounted)
            {
                total = total.saturating_sub(1).saturating_add(rep);
            }
            i = if bytes.get(end) == Some(&b')') {
                end + 1
            } else {
                end
            };
            prevcounted = false;
            continue;
        }
        prevcounted = !matches!(b, b'V' | b'v' | b'P' | b'p' | b'S' | b's');
        if prevcounted {
            total = total.saturating_add(1);
        }
        i += 1;
    }
    total
}

/// Checks if `w` starts a subsequent `DATA DIVISION` entry clause after `USAGE HANDLE`.
///
/// # Arguments
///
/// * `w` - Optional uppercase word.
#[must_use]
fn is_handle_stop_clause_word(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "VALUE"
                | "VALUES"
                | "OCCURS"
                | "PIC"
                | "PICTURE"
                | "REDEFINES"
                | "SYNCHRONIZED"
                | "SYNC"
                | "JUSTIFIED"
                | "JUST"
                | "BLANK"
                | "SIGN"
                | "EXTERNAL"
                | "GLOBAL"
                | "TYPEDEF"
                | "BASED"
                | "VOLATILE"
        )
    )
}

/// Checks if `w` is an unadorned `USAGE` representation keyword (`COMP`, `COMP-3`, `COMP-5`, `BINARY`, etc.).
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
pub(crate) fn is_bare_usage_keyword(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "DISPLAY"
                | "DISPLAY-1"
                | "NATIONAL"
                | "UTF-8"
                | "BINARY"
                | "COMP"
                | "COMPUTATIONAL"
                | "COMP-1"
                | "COMPUTATIONAL-1"
                | "COMP-2"
                | "COMPUTATIONAL-2"
                | "COMP-3"
                | "COMPUTATIONAL-3"
                | "COMP-4"
                | "COMPUTATIONAL-4"
                | "COMP-5"
                | "COMPUTATIONAL-5"
                | "COMP-6"
                | "COMPUTATIONAL-6"
                | "COMP-X"
                | "COMPUTATIONAL-X"
                | "COMP-N"
                | "COMPUTATIONAL-N"
                | "COMP-9"
                | "COMPUTATIONAL-9"
                | "COMP-10"
                | "COMPUTATIONAL-10"
                | "COMP-15"
                | "COMPUTATIONAL-15"
                | "PACKED-DECIMAL"
                | "FLOAT-SHORT"
                | "FLOAT-LONG"
                | "FLOAT-EXTENDED"
                | "FLOAT-DECIMAL-16"
                | "FLOAT-DECIMAL-34"
                | "BINARY-CHAR"
                | "BINARY-SHORT"
                | "BINARY-INT"
                | "BINARY-LONG"
                | "BINARY-DOUBLE"
                | "BINARY-LONG-LONG"
                | "BINARY-C-LONG"
                | "SIGNED-CHAR"
                | "UNSIGNED-CHAR"
                | "SIGNED-SHORT"
                | "UNSIGNED-SHORT"
                | "SIGNED-INT"
                | "UNSIGNED-INT"
                | "SIGNED-LONG"
                | "UNSIGNED-LONG"
                | "BIT"
                | "INDEX"
                | "POINTER"
                | "PROGRAM-POINTER"
                | "PROCEDURE-POINTER"
                | "FUNCTION-POINTER"
                | "ASYNC-HANDLE"
                | "OBJECT"
        )
    )
}

/// Checks if `w` begins any Data Division clause (used to detect unnamed `FILLER` entries).
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
fn is_data_clause_starter(w: Option<&str>) -> bool {
    is_non_value_clause_starter(w) || matches!(w, Some("VALUE" | "VALUES"))
}

/// Tracks whether `EXTERNAL-FORM` was declared on the active `DataEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalFormPresence {
    /// Entry does not carry `EXTERNAL-FORM`.
    Absent,
    /// Entry carries `EXTERNAL-FORM`.
    Present,
}

/// Checks if `w` starts a new `DataEntry` clause that terminates a `VALUE` literal list.
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
fn is_non_value_clause_starter(w: Option<&str>) -> bool {
    is_bare_usage_keyword(w)
        || matches!(
            w,
            Some(
                "REDEFINES"
                    | "RENAMES"
                    | "PIC"
                    | "PICTURE"
                    | "USAGE"
                    | "SIGN"
                    | "LEADING"
                    | "TRAILING"
                    | "OCCURS"
                    | "SYNCHRONIZED"
                    | "SYNC"
                    | "JUSTIFIED"
                    | "JUST"
                    | "BLANK"
                    | "EXTERNAL"
                    | "EXTERNAL-FORM"
                    | "IDENTIFIED"
                    | "ALIGNED"
                    | "CLASS"
                    | "GLOBAL"
                    | "BASED"
                    | "PROPERTY"
                    | "VOLATILE"
                    | "ANY"
                    | "DYNAMIC"
                    | "TYPEDEF"
                    | "TYPE"
                    | "SAME"
                    | "CONSTANT"
                    | "SPECIAL-NAMES"
                    | "VALIDATE-STATUS"
                    | "DESTINATION"
                    | "VALID"
                    | "INVALID"
                    | "PRESENT"
                    | "DEFAULT"
            )
        )
}

impl Parser<'_> {
    /// Consumes ACUCOBOL CGI `EXTERNAL-FORM` / `IDENTIFIED [BY]` or ISO `ALIGNED` clauses.
    ///
    /// # Arguments
    ///
    /// * `ext_form` - Mutable [`ExternalFormPresence`] state for the active `DataEntry`.
    fn consume_cgi_or_alignment_clause(&mut self, ext_form: &mut ExternalFormPresence) -> bool {
        if self.at_word("EXTERNAL-FORM") {
            let ef_sp = self.current_span();
            self.advance();
            *ext_form = ExternalFormPresence::Present;
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(ef_sp),
                String::from("EXTERNAL-FORM is not implemented"),
            ));
            true
        } else if self.at_word("IDENTIFIED") {
            let id_sp = self.current_span();
            self.advance();
            let _ignored = self.consume_word("BY");
            let _ignored = self.parse_value_atom();
            if *ext_form == ExternalFormPresence::Absent {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Unfinished,
                    Some(id_sp),
                    String::from("EXTERNAL-FORM (IDENTIFIED BY) is not implemented"),
                ));
            }
            true
        } else {
            self.consume_word("ALIGNED")
        }
    }

    /// Checks whether the cursor sits at `[IS | ARE] {VALID | INVALID}` following a `VALUE` range.
    #[must_use]
    fn at_level88_validate_suffix(&self) -> bool {
        matches!(self.current_word(), Some("IS" | "ARE"))
            && (self.peek_word_at(1, "VALID") || self.peek_word_at(1, "INVALID"))
    }

    /// Parses ISO Data Division `VALIDATE` clauses (`DESTINATION`, `DEFAULT`, `PRESENT WHEN`,
    /// `CLASS`, `VALID [WHEN]`, `INVALID [WHEN]`, and `VALIDATE-STATUS`) onto `entry.flags.validation`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn try_parse_data_validation_clause(&mut self, entry: &mut DataEntry) -> Result<bool> {
        let clause_sp = self.current_span();
        let matched = self.try_parse_data_validation_clause_inner(entry)?;
        if matched {
            self.check_era_feature(
                coblang_diag::FeatureRuleKey::ValidateStatement,
                "VALIDATE data-description clause",
                clause_sp,
            );
        }
        Ok(matched)
    }

    /// Parses one Data Division `VALIDATE` clause without era-gate emission.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn try_parse_data_validation_clause_inner(&mut self, entry: &mut DataEntry) -> Result<bool> {
        use crate::ast::data_div::{Validate88Role, ValidateDefaultSpec};

        let _ignored = self.consume_word("ERROR");
        if self.consume_word("CLASS") {
            let _ignored = self.consume_word("IS");
            let _ignored = self.eat_word();
            return Ok(true);
        }
        if self.consume_word("DESTINATION") {
            let _ignored = self.consume_word("IS");
            let mut parsed_targets = Vec::new();
            while !self.at_end_or_period() && !is_data_clause_starter(self.current_word()) {
                let Some(_) = self.current_word() else {
                    break;
                };
                let dref = self.parse_data_ref()?;
                let mut path = Vec::with_capacity(1 + dref.name.qualifiers.len());
                path.push(dref.name.base);
                path.extend_from_slice(&dref.name.qualifiers);
                let explicit_ref = if !dref.subscripts.is_empty() || dref.refmod.is_some() {
                    Some(dref)
                } else {
                    None
                };
                parsed_targets.push((path, explicit_ref));
            }
            let v = ensure_validation_spec(entry);
            for (path, explicit_ref) in parsed_targets {
                v.destinations.push(path);
                v.destination_refs.push(explicit_ref);
            }
            return Ok(true);
        }
        if self.consume_word("DEFAULT") {
            let _ignored = self.consume_word("IS");
            let spec = if self.consume_word("NONE") {
                ValidateDefaultSpec::NoneSpec
            } else if matches!(
                self.current_word(),
                Some("PROCEDURE" | "IDENTIFICATION" | "ENVIRONMENT" | "DATA")
            ) {
                let bad_sp = self.current_span();
                let bad_kw = self.current_word().unwrap_or("PROCEDURE").to_owned();
                self.emit_syntax_error(bad_sp, &format!("syntax error, unexpected {bad_kw}"));
                self.emit_optional_period_warning(bad_sp);
                self.advance();
                ValidateDefaultSpec::NoneSpec
            } else if let Some(atom) = self.parse_value_atom()? {
                ValidateDefaultSpec::Atom(atom)
            } else {
                ValidateDefaultSpec::NoneSpec
            };
            ensure_validation_spec(entry).default_value = Some(spec);
            return Ok(true);
        }
        if self.consume_word("PRESENT") {
            let _ignored = self.consume_word("WHEN");
            let cond = self.parse_condition()?;
            ensure_validation_spec(entry).present_when = Some(Box::new(cond));
            return Ok(true);
        }
        if self.consume_word("VALID") {
            if self.consume_word("WHEN") {
                let _ignored = self.parse_condition()?;
            }
            ensure_validation_spec(entry).cond88_role = Some(Validate88Role::Valid);
            return Ok(true);
        }
        if self.consume_word("INVALID") {
            if entry.level == LevelNumber::Condition88 && !self.at_word("WHEN") {
                ensure_validation_spec(entry).cond88_role = Some(Validate88Role::Invalid);
            } else {
                let _ignored = self.consume_word("WHEN");
                let cond = self.parse_condition()?;
                ensure_validation_spec(entry).invalid_when = Some(Box::new(cond));
            }
            return Ok(true);
        }
        if self.consume_word("VALIDATE-STATUS") {
            let clause = self.parse_validate_status_clause()?;
            ensure_validation_spec(entry).status_clauses.push(clause);
            return Ok(true);
        }
        Ok(false)
    }

    /// Parses the body of a `VALIDATE-STATUS [IS] ...` clause after `VALIDATE-STATUS` has been consumed.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_validate_status_clause(
        &mut self,
    ) -> Result<crate::ast::data_div::ValidateStatusClause> {
        use crate::ast::data_div::{ValidateStageFilter, ValidateStatusClause};

        let _ignored = self.consume_word("IS");
        let saved = self.pos;
        let atom_opt = self.parse_value_atom()?;
        if let Some(err_val) = atom_opt
            && self.consume_word("WHEN")
        {
            let _ignored = self.consume_word("NO");
            let _ignored = self.consume_word("ERROR");
            let stage = if self.consume_word("ON") {
                if self.consume_word("FORMAT") {
                    ValidateStageFilter::Format
                } else if self.consume_word("CONTENT") {
                    ValidateStageFilter::Content
                } else if self.consume_word("RELATION") {
                    ValidateStageFilter::Relation
                } else {
                    let _ignored = self.consume_word("ALL");
                    ValidateStageFilter::All
                }
            } else {
                ValidateStageFilter::All
            };
            let _ignored = self.consume_any_word(&["TO", "INTO", "FOR"]);
            let target = self.parse_simple_qualified_syms();
            Ok(ValidateStatusClause {
                target,
                error_value: Some(err_val),
                stage,
            })
        } else {
            self.pos = saved;
            let target = self.parse_simple_qualified_syms();
            Ok(ValidateStatusClause {
                target,
                error_value: None,
                stage: ValidateStageFilter::All,
            })
        }
    }
}

/// Lazily initializes and returns a mutable reference to `entry.flags.validation`.
///
/// # Arguments
///
/// * `entry` - Mutable [`DataEntry`] receiving validation metadata.
fn ensure_validation_spec(entry: &mut DataEntry) -> &mut crate::ast::data_div::DataValidationSpec {
    entry
        .flags
        .validation
        .get_or_insert_with(|| Box::new(crate::ast::data_div::DataValidationSpec::default()))
}

/// Returns `true` when `pic` is an ISO COBOL `PIC 1` boolean bit picture string.
///
/// # Arguments
///
/// * `pic` - Canonical uppercase `PICTURE` string.
#[must_use]
fn is_boolean_bit_pic(pic: &str) -> bool {
    pic.contains('1')
        && pic
            .bytes()
            .all(|b| matches!(b, b'1' | b'(' | b')' | b'0'..=b'9'))
}

/// Mutable accumulator for clauses parsed inside a single `FD` or `SD` header.
#[derive(Debug)]
struct FdEntryClauseAccum {
    /// `IS EXTERNAL [AS alias]` linkage specifier.
    external: ExternalLinkage,
    /// `IS GLOBAL` visibility specifier.
    global: GlobalVisibility,
    /// Optional `RECORD CONTAINS / IS VARYING` size clause.
    record_size: Option<RecordSizeClause>,
    /// Optional `LINAGE IS` page-body layout clause.
    linage: Option<LinageSpec>,
    /// Referenced report names in `REPORT IS / REPORTS ARE`.
    reports: Vec<SymbolId>,
    /// `(report_sym, span)` pairs for `REPORT IS / REPORTS ARE`.
    report_spans: Vec<(SymbolId, SourceSpan)>,
    /// Span of `LABEL RECORD(S)`, if present.
    label_records_span: Option<SourceSpan>,
    /// Span of `DATA RECORD(S)`, if present.
    data_records_span: Option<SourceSpan>,
    /// Span of `RECORD CONTAINS / IS VARYING`, if present.
    record_clause_span: Option<SourceSpan>,
    /// Optional `CODE-SET IS` alphabet symbol.
    code_set: Option<SymbolId>,
    /// Auxiliary `FD`/`SD` syntax validation metadata.
    syntax_meta: FdSyntaxMeta,
    /// Whether an EOF missing-name diagnostic was already emitted by `REPORT IS`.
    emitted_eof_err: bool,
}

impl FdEntryClauseAccum {
    /// Creates an empty [`FdEntryClauseAccum`] with default internal/local linkage.
    fn new() -> Self {
        Self {
            external: ExternalLinkage::Internal,
            global: GlobalVisibility::Local,
            record_size: None,
            linage: None,
            reports: Vec::new(),
            report_spans: Vec::new(),
            label_records_span: None,
            data_records_span: None,
            record_clause_span: None,
            code_set: None,
            syntax_meta: FdSyntaxMeta::default(),
            emitted_eof_err: false,
        }
    }
}

/// Parenthesis depth and operand-expectation state while scanning a `78` / `01 CONSTANT` expression.
#[derive(Debug)]
struct ConstExprScanState {
    /// Current open-parenthesis nesting depth.
    paren_depth: i32,
    /// Whether the next token is expected to be an operand or unary prefix.
    expect_operand: bool,
    /// Whether a syntax error has already been emitted for this constant expression.
    had_err: bool,
}

impl ConstExprScanState {
    /// Constructs a fresh [`ConstExprScanState`] expecting an initial operand at depth `0`.
    const fn new() -> Self {
        Self {
            paren_depth: 0,
            expect_operand: true,
            had_err: false,
        }
    }

    /// Diagnoses unclosed parentheses at the end of a constant expression and returns whether any error occurred.
    ///
    /// # Arguments
    ///
    /// * `parser` - Enclosing [`Parser`] receiving any unclosed-parenthesis error.
    /// * `span` - Opening span of the constant value clause.
    fn finish_and_has_error(&mut self, parser: &mut Parser<'_>, span: SourceSpan) -> bool {
        if self.paren_depth > 0 && !self.had_err {
            parser.emit_syntax_error(span, "missing right parenthesis");
            self.had_err = true;
        }
        self.had_err
    }
}

/// Appends a single non-range [`ValueAtom`] onto `values`.
///
/// # Arguments
///
/// * `values` - Output [`ValueRange`] vector.
/// * `low` - Single [`ValueAtom`] to append.
/// * `span` - Source span of `low`.
fn push_const_value_atom(values: &mut Vec<ValueRange>, low: ValueAtom, span: SourceSpan) {
    values.push(ValueRange {
        low,
        high: None,
        span,
    });
}

/// Appends an unsigned decimal magnitude [`ValueAtom::Decimal`] onto `values`.
///
/// # Arguments
///
/// * `values` - Output [`ValueRange`] vector.
/// * `digits` - Unscaled decimal digit [`SymbolId`].
/// * `scale` - Fractional decimal [`coblang_common::ScaleFactor`].
/// * `span` - Source span of the literal.
fn push_unsigned_const_decimal(
    values: &mut Vec<ValueRange>,
    digits: SymbolId,
    scale: coblang_common::ScaleFactor,
    span: SourceSpan,
) {
    push_const_value_atom(
        values,
        ValueAtom::Decimal {
            digits,
            scale,
            sign: crate::token::LiteralSign::Unsigned,
        },
        span,
    );
}

/// Wraps `values` into a [`ValueClause`] without a `WHEN SET TO FALSE` branch.
///
/// # Arguments
///
/// * `values` - Tokenized [`ValueRange`] entries.
/// * `span` - Enclosing [`SourceSpan`] of the `VALUE` clause.
#[must_use]
const fn build_const_value_clause(values: Vec<ValueRange>, span: SourceSpan) -> ValueClause {
    ValueClause {
        values,
        false_value: None,
        span,
    }
}

/// Computes the character or byte unit length of a string literal operand in `LENGTH OF` / `BYTE-LENGTH OF`.
///
/// # Arguments
///
/// * `bytes` - Decoded literal byte slice.
/// * `prefix` - Literal [`crate::token::StringPrefix`].
/// * `is_byte_len` - `true` for `BYTE-LENGTH OF`, `false` for `LENGTH OF` / `SIZE OF`.
#[must_use]
const fn compute_const_string_unit_len(
    bytes: &[u8],
    prefix: crate::token::StringPrefix,
    is_byte_len: bool,
) -> usize {
    let byte_count = bytes.len();
    if !is_byte_len
        && matches!(
            prefix,
            crate::token::StringPrefix::NationalN | crate::token::StringPrefix::NationalHexNX
        )
    {
        byte_count / 2
    } else {
        byte_count
    }
}
