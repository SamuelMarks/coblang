//! Cohesive `report_section` submodule for `report_screen`.

use super::RdHeaderAccum;
use super::extended_display_accept::{is_rd_clause_starter, is_report_clause_starter};
use crate::ast::data_div::{
    BlankWhenZeroMode, DataEntryName, GlobalVisibility, JustificationMode, UsageKind,
};
use crate::ast::report_screen::{
    RdCodeClauseAst, RdColLimitAst, RdEntry, ReportColAlignAst, ReportColCoordAst,
    ReportControlAst, ReportGroupEntry, ReportGroupType, ReportLineClauseAst, ReportNextGroupAst,
    ReportOccursExtAst, SpecialNamesDataRole,
};
use crate::parser::Parser;
use crate::parser::data::is_bare_usage_keyword;
use crate::token::TokenKind;
use coblang_common::{Dialect, LevelNumber, Result, SourceSpan, SymbolId};

impl RdHeaderAccum {
    /// Duplicate `HEADING` clause bit.
    const DUP_HEADING: u8 = 1 << 0;
    /// Duplicate `FIRST DETAIL` clause bit.
    const DUP_FIRST_DETAIL: u8 = 1 << 1;
    /// Duplicate `LAST DETAIL` clause bit.
    const DUP_LAST_DETAIL: u8 = 1 << 2;
    /// Duplicate `FOOTING` clause bit.
    const DUP_FOOTING: u8 = 1 << 3;
    /// Duplicate `LINE LIMIT` / `COL LIMIT` clause bit.
    const DUP_COL_LIMIT: u8 = 1 << 4;
}

impl Default for RdHeaderAccum {
    /// Returns an empty `RD` header clause accumulator (`Local` visibility, no clauses).
    fn default() -> Self {
        Self {
            global: GlobalVisibility::Local,
            code_clause: None,
            control_items: Vec::new(),
            controls: Vec::new(),
            page_limit: None,
            page_limit_span: None,
            col_limit: None,
            heading: None,
            heading_span: None,
            first_detail: None,
            first_detail_span: None,
            last_detail: None,
            last_detail_span: None,
            footing: None,
            footing_span: None,
            dup_mask: 0,
        }
    }
}

impl Parser<'_> {
    /// Parses `[IS] SPECIAL-NAMES {CRT STATUS | CURSOR}` on a Data Division entry.
    pub(crate) fn try_parse_special_names_data_role(&mut self) -> Option<SpecialNamesDataRole> {
        if !self.consume_word("SPECIAL-NAMES") {
            return None;
        }
        if self.consume_word("CRT") {
            let _ignored = self.consume_word("STATUS");
            Some(SpecialNamesDataRole::CrtStatus)
        } else if self.consume_word("CURSOR") {
            Some(SpecialNamesDataRole::Cursor)
        } else {
            None
        }
    }

    /// Parses `REPORT SECTION` (`RD` entries and subordinate `01`..`49` report groups).
    ///
    /// # Arguments
    ///
    /// * `out` - Output `RD` descriptor accumulator.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_report_section_m18(&mut self, out: &mut Vec<RdEntry>) -> Result<()> {
        loop {
            self.tick()?;
            self.skip_separators();
            if self.at_eof()
                || self.starts_after_data_division()
                || self.starts_other_data_section()
            {
                break;
            }
            if self.at_word("RD") {
                out.push(self.parse_rd_entry_m18()?);
            } else {
                self.emit_syntax_error(self.current_span(), "expected `RD` in REPORT SECTION");
                self.consume_to_period();
            }
        }
        Ok(())
    }

    /// Parses a single `RD report-name ... .` entry and its subordinate `01`..`49` items.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_rd_entry_m18(&mut self) -> Result<RdEntry> {
        let start = self.current_span();
        self.advance();
        let (report_name, name_span) = if let Some((sym, sp, _)) = self.eat_word() {
            (sym, sp)
        } else {
            self.emit_syntax_error(start, "expected report-name after `RD`");
            (self.interner.intern("__MISSING_RD")?, start)
        };
        let mut hdr = RdHeaderAccum::default();

        while !self.at_end_or_period() {
            self.tick()?;
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("ARE");
            let clause_sp = self.current_span();
            self.parse_one_rd_header_clause(clause_sp, &mut hdr)?;
        }
        let end_hdr = self.current_span();
        for (bit, label) in [
            (RdHeaderAccum::DUP_HEADING, "duplicate `HEADING` clause"),
            (
                RdHeaderAccum::DUP_FIRST_DETAIL,
                "duplicate `FIRST DETAIL` clause",
            ),
            (
                RdHeaderAccum::DUP_LAST_DETAIL,
                "duplicate `LAST DETAIL` clause",
            ),
            (RdHeaderAccum::DUP_FOOTING, "duplicate `FOOTING` clause"),
            (
                RdHeaderAccum::DUP_COL_LIMIT,
                "duplicate `LINE LIMIT` clause",
            ),
        ] {
            if (hdr.dup_mask & bit) != 0 {
                self.emit_syntax_error(end_hdr, label);
            }
        }
        if hdr.page_limit.is_none()
            && (hdr.heading.is_some()
                || hdr.first_detail.is_some()
                || hdr.last_detail.is_some()
                || hdr.footing.is_some())
        {
            self.emit_syntax_error(
                end_hdr,
                "cannot specify `HEADING`/`DETAIL`/`FOOTING` without number of lines on page",
            );
        }
        let _ignored = self.consume_period();
        let groups = self.parse_rd_subordinate_groups()?;

        Ok(RdEntry {
            report_name,
            global: hdr.global,
            code_clause: hdr.code_clause,
            control_items: hdr.control_items,
            controls: hdr.controls,
            page_limit: hdr.page_limit,
            page_limit_span: hdr.page_limit_span,
            col_limit: hdr.col_limit,
            heading: hdr.heading,
            heading_span: hdr.heading_span,
            first_detail: hdr.first_detail,
            first_detail_span: hdr.first_detail_span,
            last_detail: hdr.last_detail,
            last_detail_span: hdr.last_detail_span,
            footing: hdr.footing,
            footing_span: hdr.footing_span,
            groups,
            span: start.merge(name_span).merge(end_hdr),
        })
    }

    /// Parses one header clause inside an `RD` entry into `hdr`.
    ///
    /// # Arguments
    ///
    /// * `clause_sp` - Starting span of the clause.
    /// * `hdr` - Mutable `RD` header clause accumulator.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_one_rd_header_clause(
        &mut self,
        clause_sp: SourceSpan,
        hdr: &mut RdHeaderAccum,
    ) -> Result<()> {
        if self.consume_word("GLOBAL") {
            self.reject_in_pre_cobol85("GLOBAL clause", clause_sp);
            hdr.global = GlobalVisibility::Global;
        } else if self.consume_word("CODE") {
            let _ignored = self.consume_word("IS");
            hdr.code_clause = self.parse_rd_code_clause(clause_sp)?;
        } else if self.consume_any_word(&["CONTROL", "CONTROLS"]) {
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("ARE");
            self.parse_rd_controls(&mut hdr.control_items, &mut hdr.controls);
        } else if self.at_word("PAGE")
            || (self.at_word("LINE")
                && matches!(self.peek_word_str_at(1), Some("LIMIT" | "LIMITS")))
            || matches!(
                self.current_word(),
                Some("COL" | "COLS" | "COLUMN" | "COLUMNS")
            )
        {
            let mut dup = false;
            self.parse_rd_page_or_col_limit(
                clause_sp,
                &mut hdr.page_limit,
                &mut hdr.page_limit_span,
                &mut hdr.col_limit,
                &mut dup,
            );
            if dup {
                hdr.dup_mask |= RdHeaderAccum::DUP_COL_LIMIT;
            }
        } else if self.consume_word("HEADING") {
            let mut dup = false;
            self.parse_rd_zone_line_clause(
                clause_sp,
                &mut hdr.heading,
                &mut hdr.heading_span,
                &mut dup,
            );
            if dup {
                hdr.dup_mask |= RdHeaderAccum::DUP_HEADING;
            }
        } else if self.consume_word_pair("FIRST", "DETAIL") {
            let mut dup = false;
            self.parse_rd_zone_line_clause(
                clause_sp,
                &mut hdr.first_detail,
                &mut hdr.first_detail_span,
                &mut dup,
            );
            if dup {
                hdr.dup_mask |= RdHeaderAccum::DUP_FIRST_DETAIL;
            }
        } else if self.consume_word_pair("LAST", "DETAIL") {
            let mut dup = false;
            self.parse_rd_zone_line_clause(
                clause_sp,
                &mut hdr.last_detail,
                &mut hdr.last_detail_span,
                &mut dup,
            );
            if dup {
                hdr.dup_mask |= RdHeaderAccum::DUP_LAST_DETAIL;
            }
        } else if self.consume_word("FOOTING") {
            let mut dup = false;
            self.parse_rd_zone_line_clause(
                clause_sp,
                &mut hdr.footing,
                &mut hdr.footing_span,
                &mut dup,
            );
            if dup {
                hdr.dup_mask |= RdHeaderAccum::DUP_FOOTING;
            }
        } else {
            self.advance();
        }
        Ok(())
    }

    /// Parses `PAGE LIMIT`, `LINE LIMIT`, or `COL LIMIT` clauses on an `RD` entry.
    ///
    /// # Arguments
    ///
    /// * `clause_sp` - Starting span of the clause keyword.
    /// * `page_limit` - Output slot for `PAGE LIMIT` line count.
    /// * `page_limit_span` - Output slot for `PAGE LIMIT` span.
    /// * `col_limit` - Output slot for `COL` / `LINE LIMIT` horizontal column limit.
    /// * `dup_col_limit` - Set to `true` when duplicate horizontal limits occur.
    pub(super) fn parse_rd_page_or_col_limit(
        &mut self,
        clause_sp: SourceSpan,
        page_limit: &mut Option<u32>,
        page_limit_span: &mut Option<SourceSpan>,
        col_limit: &mut Option<RdColLimitAst>,
        dup_col_limit: &mut bool,
    ) {
        if self.consume_word("PAGE") {
            let _ignored = self.consume_any_word(&["LIMIT", "LIMITS"]);
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("ARE");
            if let Some((v, v_sp)) = self.eat_u32_with_span() {
                if self.consume_any_word(&["COL", "COLS", "COLUMN", "COLUMNS"]) {
                    if col_limit.is_some() {
                        *dup_col_limit = true;
                    }
                    *col_limit = Some(RdColLimitAst::Literal(v, clause_sp.merge(v_sp)));
                } else {
                    let _ignored = self.consume_any_word(&["LINE", "LINES"]);
                    *page_limit = Some(v);
                    *page_limit_span = Some(clause_sp.merge(v_sp));
                    if let Some(cl) = self.try_parse_rd_trailing_columns() {
                        if col_limit.is_some() {
                            *dup_col_limit = true;
                        }
                        *col_limit = Some(cl);
                    }
                }
            } else if let Some(cl) = self.try_parse_rd_trailing_columns() {
                if col_limit.is_some() {
                    *dup_col_limit = true;
                }
                *col_limit = Some(cl);
            }
        } else if self.consume_word_pair("LINE", "LIMIT")
            || self.consume_word_pair("LINE", "LIMITS")
        {
            let _ignored = self.consume_word("IS");
            if col_limit.is_some() {
                *dup_col_limit = true;
            }
            if let Some((v, v_sp)) = self.eat_u32_with_span() {
                let _ignored = self.consume_any_word(&["COL", "COLS", "COLUMN", "COLUMNS"]);
                *col_limit = Some(RdColLimitAst::Literal(v, clause_sp.merge(v_sp)));
            } else if !is_rd_clause_starter(self.current_word()) && !self.at_end_or_period() {
                let p_sp = self.current_span();
                let path = self.parse_simple_qualified_syms();
                let _ignored = self.consume_any_word(&["COL", "COLS", "COLUMN", "COLUMNS"]);
                if !path.is_empty() {
                    *col_limit = Some(RdColLimitAst::DataName(path, clause_sp.merge(p_sp)));
                }
            }
        } else {
            let _ignored = self.consume_any_word(&["COL", "COLS", "COLUMN", "COLUMNS"]);
            let _ignored = self.consume_any_word(&["LIMIT", "LIMITS"]);
            let _ignored = self.consume_word("IS");
            if col_limit.is_some() {
                *dup_col_limit = true;
            }
            if let Some((v, v_sp)) = self.eat_u32_with_span() {
                *col_limit = Some(RdColLimitAst::Literal(v, clause_sp.merge(v_sp)));
            }
        }
    }

    /// Parses `HEADING`, `FIRST DETAIL`, `LAST DETAIL`, or `FOOTING` line number on an `RD` entry.
    ///
    /// # Arguments
    ///
    /// * `clause_sp` - Starting span of the zone keyword.
    /// * `slot` - Output line-number slot.
    /// * `span_slot` - Output span slot for diagnostics.
    /// * `dup_flag` - Set to `true` when the clause is duplicated.
    pub(super) fn parse_rd_zone_line_clause(
        &mut self,
        clause_sp: SourceSpan,
        slot: &mut Option<u32>,
        span_slot: &mut Option<SourceSpan>,
        dup_flag: &mut bool,
    ) {
        let _ignored = self.consume_word("IS");
        if slot.is_some() {
            *dup_flag = true;
        }
        if let Some((v, v_sp)) = self.eat_u32_with_span() {
            *slot = Some(v);
            *span_slot = Some(clause_sp.merge(v_sp));
        } else if !is_rd_clause_starter(self.current_word()) && !self.at_end_or_period() {
            let p_sp = self.current_span();
            let _ignored = self.parse_simple_qualified_syms();
            *slot = Some(1);
            *span_slot = Some(clause_sp.merge(p_sp));
        }
        let _ignored = self.try_consume_rd_optional_lines_word();
    }

    /// Parses subordinate `01`..`49` `ReportGroupEntry` nodes following an `RD` header.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_rd_subordinate_groups(&mut self) -> Result<Vec<ReportGroupEntry>> {
        let mut groups = Vec::new();
        loop {
            self.tick()?;
            self.skip_separators();
            if self.at_eof()
                || self.starts_after_data_division()
                || self.starts_other_data_section()
                || self.at_word("RD")
            {
                break;
            }
            if let Some((lvl, lvl_span)) = self.eat_level_number() {
                groups.push(self.parse_report_group_entry_m18(lvl, lvl_span)?);
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "expected level-number in REPORT SECTION",
                );
                self.consume_to_period();
            }
        }
        Ok(groups)
    }

    /// Parses `CODE IS <string-lit | qualified-data-name>`.
    ///
    /// # Arguments
    ///
    /// * `clause_sp` - Starting span of `CODE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_rd_code_clause(
        &mut self,
        clause_sp: SourceSpan,
    ) -> Result<Option<RdCodeClauseAst>> {
        self.skip_separators();
        let tok = self.peek().clone();
        if let TokenKind::StringLit { bytes, .. } = tok.kind {
            self.advance();
            let text = String::from_utf8_lossy(&bytes);
            let sym = self.interner.intern(&text)?;
            Ok(Some(RdCodeClauseAst::Literal(
                sym,
                clause_sp.merge(tok.span),
            )))
        } else {
            let sp = self.current_span();
            let path = self.parse_simple_qualified_syms();
            if path.is_empty() {
                Ok(None)
            } else {
                Ok(Some(RdCodeClauseAst::DataName(path, clause_sp.merge(sp))))
            }
        }
    }

    /// Consumes optional `LINE` / `LINES` noise word unless `LINE LIMIT(S)` starts the next `RD` clause.
    pub(super) fn try_consume_rd_optional_lines_word(&mut self) -> bool {
        let save = self.pos;
        if self.consume_any_word(&["LINE", "LINES"]) {
            if self.at_word("LIMIT") || self.at_word("LIMITS") {
                self.pos = save;
                return false;
            }
            return true;
        }
        false
    }

    /// Parses optional `<n | data-name> COLUMNS` immediately following `PAGE LIMIT n LINES`.
    pub(super) fn try_parse_rd_trailing_columns(&mut self) -> Option<RdColLimitAst> {
        let save = self.pos;
        if let Some((c, c_sp)) = self.eat_u32_with_span() {
            if self.consume_any_word(&["COL", "COLS", "COLUMN", "COLUMNS"]) {
                return Some(RdColLimitAst::Literal(c, c_sp));
            }
            self.pos = save;
            return None;
        }
        if !is_rd_clause_starter(self.current_word()) && !self.at_end_or_period() {
            let sp = self.current_span();
            let path = self.parse_simple_qualified_syms();
            if !path.is_empty() && self.consume_any_word(&["COL", "COLS", "COLUMN", "COLUMNS"]) {
                return Some(RdColLimitAst::DataName(path, sp));
            }
            self.pos = save;
        }
        None
    }

    /// Parses `CONTROLS ARE {FINAL | qualified-name} ...` inside an `RD` entry.
    ///
    /// # Arguments
    ///
    /// * `items` - Span-annotated control item accumulator.
    /// * `legacy` - Symbol-path accumulator.
    pub(super) fn parse_rd_controls(
        &mut self,
        items: &mut Vec<ReportControlAst>,
        legacy: &mut Vec<Vec<SymbolId>>,
    ) {
        while !self.at_end_or_period() && !is_rd_clause_starter(self.current_word()) {
            self.skip_separators();
            let item_sp = self.current_span();
            if self.consume_word("FINAL") {
                let sym = self.interner.lookup("FINAL").unwrap_or(SymbolId::new(0));
                legacy.push(vec![sym]);
                items.push(ReportControlAst::Final(item_sp));
            } else {
                let path = self.parse_simple_qualified_syms();
                if path.is_empty() {
                    break;
                }
                legacy.push(path.clone());
                items.push(ReportControlAst::Field(path, item_sp));
            }
        }
    }

    /// Parses a single `01`..`49` `ReportGroupEntry` inside `REPORT SECTION`.
    ///
    /// # Arguments
    ///
    /// * `level` - Validated level number.
    /// * `start` - Level token span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_report_group_entry_m18(
        &mut self,
        level: LevelNumber,
        start: SourceSpan,
    ) -> Result<ReportGroupEntry> {
        let name = if self.consume_word("FILLER") {
            DataEntryName::Filler
        } else if !self.at_end_or_period() && !is_report_clause_starter(self.current_word()) {
            if let Some((sym, _, _)) = self.eat_word() {
                self.declared_data_names.insert(sym);
                DataEntryName::Named(sym)
            } else {
                DataEntryName::Filler
            }
        } else {
            DataEntryName::Filler
        };

        let mut entry = ReportGroupEntry {
            level,
            name,
            group_type: None,
            group_type_span: None,
            type_control: None,
            line_clauses: Vec::new(),
            next_group: None,
            columns: Vec::new(),
            picture: None,
            usage: None,
            sign: None,
            justified: JustificationMode::StandardLeft,
            blank_when_zero: BlankWhenZeroMode::Normal,
            group_indicate: None,
            sources: Vec::new(),
            sums: Vec::new(),
            values: Vec::new(),
            present_gate: None,
            occurs: None,
            span: start,
        };
        let mut pending_step: Option<u32> = None;
        let mut pending_varying: Option<(SymbolId, i64, i64, SourceSpan)> = None;

        while !self.at_end_or_period() {
            self.tick()?;
            self.parse_one_report_group_clause(
                &mut entry,
                &mut pending_step,
                &mut pending_varying,
            )?;
        }
        let end_sp = self.current_span();
        let _ignored = self.consume_period();
        entry.span = start.merge(end_sp);
        Ok(entry)
    }

    /// Parses one clause on a `01`..`49` `ReportGroupEntry`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Target [`ReportGroupEntry`] being populated.
    /// * `pending_step` - Pre-`OCCURS` `STEP` value if encountered before `OCCURS`.
    /// * `pending_varying` - Pre-`OCCURS` `VARYING` spec if encountered before `OCCURS`.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if subordinate expression or condition parsing fails.
    pub(super) fn parse_one_report_group_clause(
        &mut self,
        entry: &mut ReportGroupEntry,
        pending_step: &mut Option<u32>,
        pending_varying: &mut Option<(SymbolId, i64, i64, SourceSpan)>,
    ) -> Result<()> {
        let cl_sp = self.current_span();
        if self.consume_word("TYPE") {
            let _ignored = self.consume_word("IS");
            if let Some(gt) = self.parse_report_group_type_m18() {
                entry.group_type = Some(gt);
                entry.group_type_span = Some(cl_sp.merge(self.current_span()));
                if matches!(
                    gt,
                    ReportGroupType::ControlHeading | ReportGroupType::ControlFooting
                ) {
                    entry.type_control = self.try_parse_report_control_ref();
                }
            } else {
                self.emit_syntax_error(self.current_span(), "expected valid report group `TYPE`");
                if !self.at_end_or_period() {
                    self.advance();
                }
            }
        } else if self.consume_word_pair("NEXT", "GROUP") {
            let _ignored = self.consume_word("IS");
            entry.next_group = self.parse_report_next_group_m18(cl_sp);
        } else if self.consume_any_word(&["LINE", "LINES"]) {
            let _ignored = self.consume_any_word(&["NUMBER", "NUMBERS"]);
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("ARE");
            self.parse_report_line_clauses_m18(cl_sp, &mut entry.line_clauses);
        } else if self.consume_any_word(&["COLUMN", "COL", "COLUMNS", "COLS"]) {
            let _ignored = self.consume_any_word(&["NUMBER", "NUMBERS"]);
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("ARE");
            self.parse_report_column_coords_m18(cl_sp, &mut entry.columns);
        } else if matches!(self.current_word(), Some("LEFT" | "CENTER" | "RIGHT")) {
            self.parse_report_column_coords_m18(cl_sp, &mut entry.columns);
        } else if self.at_word("PIC") || self.at_word("PICTURE") {
            entry.picture = self.eat_picture_clause_m18_m19();
        } else if self.consume_word("USAGE") || is_bare_usage_keyword(self.current_word()) {
            let _ignored = self.consume_word("IS");
            let u_sp = self.current_span();
            let uk = self.parse_usage_kind();
            if let Some(ref k) = uk
                && !matches!(
                    k,
                    UsageKind::Display | UsageKind::National | UsageKind::Utf8
                )
            {
                self.emit_syntax_error(
                    u_sp,
                    "only `DISPLAY`, `NATIONAL`, or `UTF-8` `USAGE` is permitted in `REPORT SECTION`",
                );
            } else {
                entry.usage = uk;
            }
        } else if self.at_word("SIGN") || self.at_word("LEADING") || self.at_word("TRAILING") {
            entry.sign = Some(self.parse_report_or_screen_sign_clause());
        } else if self.consume_any_word(&["JUSTIFIED", "JUST"]) {
            let _ignored = self.consume_word("RIGHT");
            entry.justified = JustificationMode::JustifiedRight;
        } else if self.consume_word("BLANK") {
            let _ignored = self.consume_word("WHEN");
            let _ignored = self.consume_any_word(&["ZERO", "ZEROS", "ZEROES"]);
            entry.blank_when_zero = BlankWhenZeroMode::BlankWhenZero;
        } else if self.consume_word("GROUP") {
            let _ignored = self.consume_word("INDICATE");
            entry.group_indicate = Some(cl_sp);
        } else if self.consume_word("SOURCE") {
            let _ignored = self.consume_word("IS");
            let expr = self.parse_report_source_expr()?;
            let end_sp = expr.span();
            entry.sources.push((expr, cl_sp.merge(end_sp)));
        } else if self.consume_word("SUM") {
            entry.sums.push(self.parse_report_sum_clause_m18(cl_sp)?);
        } else if self.consume_any_word(&["VALUE", "VALUES"]) {
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("ARE");
            while !self.at_end_or_period() && !is_report_clause_starter(self.current_word()) {
                let a_sp = self.current_span();
                let Some(atom) = self.parse_value_atom()? else {
                    break;
                };
                entry.values.push((atom, a_sp));
            }
        } else if self.at_word("PRESENT")
            || self.at_word("ABSENT")
            || (self.at_word("NOT") && self.peek_word_at(1, "PRESENT"))
        {
            entry.present_gate = self.parse_report_present_gate_m18(cl_sp)?;
        } else {
            self.parse_report_occurs_or_skip(entry, pending_step, pending_varying);
        }
        Ok(())
    }

    /// Parses `OCCURS`, `STEP`, `VARYING`, or skips an unknown token inside `REPORT SECTION`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Target [`ReportGroupEntry`] being populated.
    /// * `pending_step` - Pre-`OCCURS` `STEP` accumulator.
    /// * `pending_varying` - Pre-`OCCURS` `VARYING` accumulator.
    pub(super) fn parse_report_occurs_or_skip(
        &mut self,
        entry: &mut ReportGroupEntry,
        pending_step: &mut Option<u32>,
        pending_varying: &mut Option<(SymbolId, i64, i64, SourceSpan)>,
    ) {
        if self.consume_word("OCCURS") {
            let base = self.parse_report_occurs_base();
            let mut step = pending_step.take();
            let mut varying = pending_varying.take();
            loop {
                if self.consume_word("STEP") {
                    step = self.eat_u32_lit();
                } else if self.at_word("VARYING") {
                    varying = self.parse_report_varying_clause();
                } else {
                    break;
                }
            }
            entry.occurs = Some(ReportOccursExtAst {
                base,
                step,
                varying,
            });
        } else if self.consume_word("STEP") {
            let st = self.eat_u32_lit();
            if let Some(occ) = &mut entry.occurs {
                occ.step = st;
            } else {
                *pending_step = st;
            }
        } else if self.at_word("VARYING") {
            let var = self.parse_report_varying_clause();
            if let Some(occ) = &mut entry.occurs {
                occ.varying = var;
            } else {
                *pending_varying = var;
            }
        } else {
            self.advance();
        }
    }

    /// Parses `TYPE IS ...` keyword combinations and ISO/ANSI-85 abbreviations.
    pub(super) fn parse_report_group_type_m18(&mut self) -> Option<ReportGroupType> {
        if self.consume_word_pair("REPORT", "HEADING") || self.consume_word("RH") {
            Some(ReportGroupType::ReportHeading)
        } else if self.consume_word_pair("PAGE", "HEADING") || self.consume_word("PH") {
            Some(ReportGroupType::PageHeading)
        } else if self.consume_word_pair("CONTROL", "HEADING") || self.consume_word("CH") {
            let _ignored = self.consume_word("FOR");
            let _ignored = self.consume_word("OR");
            Some(ReportGroupType::ControlHeading)
        } else if self.consume_word("DETAIL") || self.consume_word("DE") {
            Some(ReportGroupType::Detail)
        } else if self.consume_word_pair("CONTROL", "FOOTING") || self.consume_word("CF") {
            let _ignored = self.consume_word("FOR");
            let _ignored = self.consume_word("OR");
            Some(ReportGroupType::ControlFooting)
        } else if self.consume_word_pair("PAGE", "FOOTING") || self.consume_word("PF") {
            Some(ReportGroupType::PageFooting)
        } else if self.consume_word_pair("REPORT", "FOOTING") || self.consume_word("RF") {
            Some(ReportGroupType::ReportFooting)
        } else {
            None
        }
    }

    /// Parses optional `{FINAL | qualified-control-name}` following `CH`, `CF`, or `RESET ON`.
    pub(super) fn try_parse_report_control_ref(&mut self) -> Option<ReportControlAst> {
        let sp = self.current_span();
        if self.consume_word("FINAL") {
            return Some(ReportControlAst::Final(sp));
        }
        if !self.at_end_or_period() && !is_report_clause_starter(self.current_word()) {
            let path = self.parse_simple_qualified_syms();
            if !path.is_empty() {
                return Some(ReportControlAst::Field(path, sp));
            }
        }
        None
    }

    /// Parses `LINE [NUMBER IS] ...` (supporting `[n] [ON] NEXT PAGE`, `PLUS/+ n`, or `n`).
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Span of `LINE`.
    /// * `out` - Destination clause vector.
    pub(super) fn parse_report_line_clauses_m18(
        &mut self,
        cl_sp: SourceSpan,
        out: &mut Vec<ReportLineClauseAst>,
    ) {
        let _ignored = self.consume_word("ON");
        if self.consume_word_pair("NEXT", "PAGE") {
            out.push(ReportLineClauseAst::OnNextPage {
                line: 1,
                span: cl_sp,
            });
            return;
        }
        if self.consume_word("PLUS") || self.peek().kind == TokenKind::Plus {
            if self.peek().kind == TokenKind::Plus {
                self.advance();
            }
            let off = if self.consume_any_word(&["ZERO", "ZEROS", "ZEROES"]) {
                0
            } else if let Some((v, _)) = self.eat_u32_with_span() {
                v
            } else {
                if self.peek().kind == TokenKind::Minus
                    || matches!(
                        self.peek().kind,
                        TokenKind::IntegerLit(_) | TokenKind::DecimalLit { .. }
                    )
                {
                    let bad_sp = self.current_span();
                    if self.peek().kind == TokenKind::Minus {
                        self.advance();
                    }
                    if matches!(
                        self.peek().kind,
                        TokenKind::IntegerLit(_) | TokenKind::DecimalLit { .. }
                    ) {
                        self.advance();
                    }
                    self.emit_syntax_error(bad_sp, "unsigned integer value expected");
                }
                1
            };
            out.push(ReportLineClauseAst::Relative {
                offset: off,
                span: cl_sp,
            });
            return;
        }
        if let TokenKind::IntegerLit(sym) = self.peek().kind
            && let Some(rest) = self.sym_str(sym).strip_prefix('+')
            && let Ok(off) = rest.parse::<u32>()
        {
            let sp = self.current_span();
            self.advance();
            if self.dialect.base_dialect == Dialect::MicroFocus {
                self.emit_syntax_error(sp, "unsigned integer value expected");
            }
            out.push(ReportLineClauseAst::Relative {
                offset: off,
                span: cl_sp,
            });
            return;
        }
        let mut any_num = false;
        while let Some((ln, ln_sp)) = self.eat_u32_with_span() {
            any_num = true;
            let _ignored = self.consume_word("ON");
            if self.consume_word_pair("NEXT", "PAGE") {
                out.push(ReportLineClauseAst::OnNextPage {
                    line: ln,
                    span: cl_sp.merge(ln_sp),
                });
            } else {
                out.push(ReportLineClauseAst::Absolute {
                    line: ln,
                    span: cl_sp.merge(ln_sp),
                });
            }
        }
        if !any_num && (self.at_end_or_period() || is_report_clause_starter(self.current_word())) {
            out.push(ReportLineClauseAst::OnNextPage {
                line: 1,
                span: cl_sp,
            });
        }
    }

    /// Parses `NEXT GROUP IS {NEXT PAGE | PLUS/+ n | n}`.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Span of `NEXT GROUP`.
    pub(super) fn parse_report_next_group_m18(
        &mut self,
        cl_sp: SourceSpan,
    ) -> Option<ReportNextGroupAst> {
        let _ignored = self.consume_word("ON");
        if self.consume_word_pair("NEXT", "PAGE") {
            return Some(ReportNextGroupAst::NextPage { span: cl_sp });
        }
        if self.consume_word("PLUS") || self.peek().kind == TokenKind::Plus {
            if self.peek().kind == TokenKind::Plus {
                self.advance();
            }
            let off = self.eat_signed_or_u32_abs().unwrap_or(1);
            return Some(ReportNextGroupAst::Relative {
                offset: off,
                span: cl_sp,
            });
        }
        if let TokenKind::IntegerLit(sym) = self.peek().kind
            && let Some(rest) = self.sym_str(sym).strip_prefix('+')
            && let Ok(off) = rest.parse::<u32>()
        {
            self.advance();
            return Some(ReportNextGroupAst::Relative {
                offset: off,
                span: cl_sp,
            });
        }
        let (ln, ln_sp) = self.eat_u32_with_span()?;
        Some(ReportNextGroupAst::Absolute {
            line: ln,
            span: cl_sp.merge(ln_sp),
        })
    }

    /// Parses one or more `COLUMN [LEFT|CENTER|RIGHT] [PLUS/+] n` coordinates.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Span of `COLUMN`.
    /// * `out` - Destination column coordinate list.
    pub(super) fn parse_report_column_coords_m18(
        &mut self,
        cl_sp: SourceSpan,
        out: &mut Vec<ReportColCoordAst>,
    ) {
        let mut first = true;
        loop {
            let item_sp = if first { cl_sp } else { self.current_span() };
            let mut align = self.eat_report_col_align();
            let is_rel = if self.consume_word("PLUS") {
                true
            } else if self.peek().kind == TokenKind::Plus {
                self.advance();
                true
            } else {
                false
            };
            if align == ReportColAlignAst::LeftDefault {
                align = self.eat_report_col_align();
            }
            if is_rel {
                let off = if self.consume_any_word(&["ZERO", "ZEROS", "ZEROES"]) {
                    0
                } else if let Some((v, _)) = self.eat_u32_with_span() {
                    v
                } else {
                    let bad_sp = self.current_span();
                    if self.peek().kind == TokenKind::Minus {
                        self.advance();
                    }
                    if matches!(
                        self.peek().kind,
                        TokenKind::IntegerLit(_) | TokenKind::DecimalLit { .. }
                    ) {
                        self.advance();
                    }
                    self.emit_syntax_error(bad_sp, "unsigned integer value expected");
                    1
                };
                if align == ReportColAlignAst::LeftDefault {
                    align = self.eat_report_col_align();
                }
                out.push(ReportColCoordAst::Relative {
                    offset: off,
                    align,
                    span: item_sp,
                });
            } else if let TokenKind::IntegerLit(sym) = self.peek().kind
                && let Some(rest) = self.sym_str(sym).strip_prefix('+')
                && let Ok(off) = rest.parse::<u32>()
            {
                let sp = self.current_span();
                self.advance();
                if self.dialect.base_dialect == Dialect::MicroFocus {
                    self.emit_syntax_error(sp, "unsigned integer value expected");
                }
                out.push(ReportColCoordAst::Relative {
                    offset: off,
                    align,
                    span: item_sp,
                });
            } else if let Some((col, col_sp)) = self.eat_u32_with_span() {
                if align == ReportColAlignAst::LeftDefault {
                    align = self.eat_report_col_align();
                }
                out.push(ReportColCoordAst::Absolute {
                    col,
                    align,
                    span: item_sp.merge(col_sp),
                });
            } else if self.peek().kind == TokenKind::Minus
                || matches!(
                    self.peek().kind,
                    TokenKind::IntegerLit(_) | TokenKind::DecimalLit { .. }
                )
            {
                let bad_sp = self.current_span();
                if self.peek().kind == TokenKind::Minus {
                    self.advance();
                }
                if matches!(
                    self.peek().kind,
                    TokenKind::IntegerLit(_) | TokenKind::DecimalLit { .. }
                ) {
                    self.advance();
                }
                self.emit_syntax_error(bad_sp, "unsigned integer value expected");
                out.push(ReportColCoordAst::Absolute {
                    col: 1,
                    align,
                    span: item_sp.merge(bad_sp),
                });
            } else {
                if first && align != ReportColAlignAst::LeftDefault {
                    out.push(ReportColCoordAst::Absolute {
                        col: 1,
                        align,
                        span: item_sp,
                    });
                }
                break;
            }
            first = false;
        }
    }

    /// Consumes optional `LEFT`, `CENTER`, or `RIGHT` alignment keyword.
    pub(super) fn eat_report_col_align(&mut self) -> ReportColAlignAst {
        if self.consume_word("LEFT") {
            ReportColAlignAst::ExplicitLeft
        } else if self.consume_word("CENTER") || self.consume_word("CENTRE") {
            ReportColAlignAst::Center
        } else if self.consume_word("RIGHT") {
            ReportColAlignAst::Right
        } else {
            ReportColAlignAst::LeftDefault
        }
    }
}
