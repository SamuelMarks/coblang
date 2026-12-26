//! Cohesive `sections` submodule for `data`.

use super::validate_clauses::{is_boolean_bit_pic, is_data_clause_starter, is_fd_clause_keyword};
use super::{
    ExternalFormPresence, FdEntryClauseAccum, is_bare_usage_keyword, match_figurative_word,
};
use crate::ast::{
    BlankWhenZeroMode, DataClauseCounts, DataDivision, DataEntry, DataEntryName, ExternalLinkage,
    FdOrSd, FdSdEntry, FdSyntaxMeta, GlobalVisibility, JustificationMode, LinageSpec,
    RecordSizeClause, RenamesRange, ResidencyKind, StorageLinkageFlags, SyncAlignment, UsageKind,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};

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
    pub(super) fn parse_constant_section(&mut self, out: &mut Vec<DataEntry>) -> Result<()> {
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
    pub(in super::super::super) fn starts_data_division_body_without_header(&self) -> bool {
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
    pub(super) fn consume_data_section_period(&mut self) -> bool {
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
    pub(super) fn parse_file_section(&mut self, out: &mut Vec<FdSdEntry>) -> Result<()> {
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
    pub(super) fn parse_single_fd_sd_entry(&mut self, kind: FdOrSd) -> Result<FdSdEntry> {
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
    pub(super) fn step_fd_sd_clause(&mut self, acc: &mut FdEntryClauseAccum) {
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
    pub(super) fn parse_fd_value_of_clause(
        &mut self,
        cl_sp: SourceSpan,
        syntax_meta: &mut FdSyntaxMeta,
    ) {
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
    pub(super) fn parse_fd_report_list(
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
    pub(super) fn parse_record_size_clause_with_meta(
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
    pub(super) fn parse_linage_clause(&mut self) -> LinageSpec {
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
    pub(super) fn parse_int_or_path(&mut self) -> Vec<SymbolId> {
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
    pub(super) fn check_reserved_data_entry_name(
        &mut self,
        sym: SymbolId,
        span: SourceSpan,
    ) -> bool {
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
    pub(super) fn parse_data_entry_header_name(&mut self, level: LevelNumber) -> DataEntryName {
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
    pub(super) fn register_parsed_data_entry_metadata(&mut self, entry: &DataEntry) {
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
    pub(super) fn parse_data_entry_clause(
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
}
