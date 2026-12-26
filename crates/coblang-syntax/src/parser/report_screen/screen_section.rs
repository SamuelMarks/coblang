//! Cohesive `screen_section` submodule for `report_screen`.

use super::extended_display_accept::{
    is_graphical_control_keyword, is_report_clause_starter, is_screen_clause_starter,
    is_valid_reserved_expr_starter, named_screen_color_digit,
};
use super::{DataItemPositionPresence, GraphicalEntryKind, ScreenClauseSite, ScreenCoordAxis};
use crate::ast::data_div::{DataEntryName, SignClause, SignPlacement, SignSeparation, ValueAtom};
use crate::ast::proc_div::{DataRef, Expr};
use crate::ast::report_screen::{
    ReportAfterNewAtomAst, ReportPresentGateAst, ReportPresentPolarity, ReportSumClauseAst,
    ScreenClauseAst, ScreenCoordAst, ScreenCoordDirAst, ScreenEntry,
};
use crate::parser::Parser;
use crate::parser::data::{is_bare_usage_keyword, match_figurative_word};
use crate::token::{TokenKind, WordRole};
use coblang_common::{LevelNumber, Result, SourceSpan, SymbolId};

impl Parser<'_> {
    /// Parses a `SOURCE IS <expr>` operand (typically a `DataRef` or arithmetic expression).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_report_source_expr(&mut self) -> Result<Expr> {
        self.parse_expr()
    }

    /// Parses `SUM operand ... [UPON detail ...] [RESET [ON] {FINAL | control}]`.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Span of `SUM`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_report_sum_clause_m18(
        &mut self,
        cl_sp: SourceSpan,
    ) -> Result<ReportSumClauseAst> {
        let mut operands = Vec::new();
        let mut upon_details = Vec::new();
        let mut reset_on = None;

        while !self.at_end_or_period()
            && !is_report_clause_starter(self.current_word())
            && !self.at_word("UPON")
            && !self.at_word("RESET")
        {
            operands.push(self.parse_expr()?);
        }
        if self.consume_word("UPON") {
            while !self.at_end_or_period()
                && !is_report_clause_starter(self.current_word())
                && !self.at_word("RESET")
            {
                let Some((d_sym, d_sp, _)) = self.eat_word() else {
                    break;
                };
                upon_details.push((d_sym, d_sp));
            }
        }
        if self.consume_word("RESET") {
            let _ignored = self.consume_word("ON");
            reset_on = self.try_parse_report_control_ref();
        }
        Ok(ReportSumClauseAst {
            operands,
            upon_details,
            reset_on,
            span: cl_sp.merge(self.current_span()),
        })
    }

    /// Parses `[NOT] PRESENT {WHEN cond | AFTER [NEW] ...}` or `ABSENT {WHEN cond | AFTER [NEW] ...}`.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Starting clause span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_report_present_gate_m18(
        &mut self,
        cl_sp: SourceSpan,
    ) -> Result<Option<ReportPresentGateAst>> {
        let polarity = if self.consume_word("NOT") {
            let _ignored = self.consume_word("PRESENT");
            ReportPresentPolarity::Absent
        } else if self.consume_word("ABSENT") {
            ReportPresentPolarity::Absent
        } else {
            let _ignored = self.consume_word("PRESENT");
            ReportPresentPolarity::Present
        };
        let _ignored = self.consume_word("JUST");
        if self.consume_word("AFTER") {
            let _ignored = self.consume_word("NEW");
            let mut triggers = Vec::new();
            loop {
                let _ignored = self.consume_word("NEW");
                let a_sp = self.current_span();
                if self.consume_word("PAGE") {
                    triggers.push(ReportAfterNewAtomAst::Page(a_sp));
                } else if self.consume_word("FINAL") {
                    triggers.push(ReportAfterNewAtomAst::Final(a_sp));
                } else if !self.at_end_or_period() && !is_report_clause_starter(self.current_word())
                {
                    let path = self.parse_simple_qualified_syms();
                    if path.is_empty() {
                        break;
                    }
                    triggers.push(ReportAfterNewAtomAst::Control(path, a_sp));
                } else {
                    break;
                }
                if !self.consume_word("OR") {
                    break;
                }
            }
            Ok(Some(ReportPresentGateAst::AfterNew {
                polarity,
                triggers,
                span: cl_sp.merge(self.current_span()),
            }))
        } else {
            let _ignored = self.consume_word("WHEN");
            let cond = self.parse_condition()?;
            Ok(Some(ReportPresentGateAst::WhenCondition {
                polarity,
                condition: Box::new(cond),
                span: cl_sp.merge(self.current_span()),
            }))
        }
    }

    /// Parses `VARYING idx [FROM start] [BY step]` on a report `OCCURS` item.
    pub(super) fn parse_report_varying_clause(
        &mut self,
    ) -> Option<(SymbolId, i64, i64, SourceSpan)> {
        let sp = self.current_span();
        self.advance();
        let (sym, _, _) = self.eat_word()?;
        self.declared_data_names.insert(sym);
        let from_val = if self.consume_word("FROM") {
            self.eat_i64_lit().unwrap_or(1)
        } else {
            1
        };
        let by_val = if self.consume_word("BY") {
            self.eat_i64_lit().unwrap_or(1)
        } else {
            1
        };
        Some((sym, from_val, by_val, sp))
    }

    /// Parses `SIGN [IS] {LEADING | TRAILING} [SEPARATE [CHARACTER]]`.
    pub(super) fn parse_report_or_screen_sign_clause(&mut self) -> SignClause {
        let _ignored = self.consume_word("SIGN");
        let _ignored = self.consume_word("IS");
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

    /// Consumes `PIC`/`PICTURE` `[IS] <picture-string>`.
    pub(super) fn eat_picture_clause_m18_m19(&mut self) -> Option<(SymbolId, SourceSpan)> {
        self.advance();
        let _ignored = self.consume_word("IS");
        if let TokenKind::PictureString(sym) = self.peek().kind {
            let sp = self.current_span();
            self.advance();
            Some((sym, sp))
        } else {
            self.emit_syntax_error(self.current_span(), "expected PICTURE string after `PIC`");
            None
        }
    }

    /// Parses `SCREEN SECTION` entries (`01`..`49`, `77`, plus `88` captured for semantic rejection).
    ///
    /// # Arguments
    ///
    /// * `out` - Output screen entry vector.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_screen_section_m19(&mut self, out: &mut Vec<ScreenEntry>) -> Result<()> {
        loop {
            self.tick()?;
            self.skip_separators();
            if self.at_eof()
                || self.starts_after_data_division()
                || self.starts_other_data_section()
            {
                break;
            }
            let Some((level, start)) = self.try_eat_screen_level_number() else {
                self.emit_syntax_error(
                    self.current_span(),
                    "expected level-number in SCREEN SECTION",
                );
                self.consume_to_period();
                continue;
            };
            let name = if self.consume_word("FILLER") {
                DataEntryName::Filler
            } else if !self.at_end_or_period()
                && !is_screen_clause_starter(self.current_word(), self.peek())
            {
                if let Some((sym, _, _)) = self.eat_word() {
                    self.declared_data_names.insert(sym);
                    DataEntryName::Named(sym)
                } else {
                    DataEntryName::Filler
                }
            } else {
                DataEntryName::Filler
            };

            let mut clauses = Vec::new();
            let mut gui_kind = GraphicalEntryKind::Standard;
            let mut data_pos = DataItemPositionPresence::LiteralOnly;
            while !self.at_end_or_period() {
                self.tick()?;
                if self.try_parse_graphical_screen_clause(&mut gui_kind, &mut data_pos)? {
                    continue;
                }
                if let Some(cl) = self.try_parse_screen_section_clause()? {
                    if gui_kind == GraphicalEntryKind::GraphicalControl {
                        match &cl {
                            ScreenClauseAst::Color { .. } => {
                                self.sink.emit(coblang_diag::Diagnostic::warning(
                                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                                    coblang_diag::WarningGroup::Unfinished,
                                    Some(self.current_span()),
                                    String::from("COLOR clause (SCREEN) is not implemented"),
                                ));
                            }
                            ScreenClauseAst::Size {
                                expr: Expr::Data(_),
                                ..
                            } => {
                                data_pos = DataItemPositionPresence::FromDataItem;
                            }
                            _ => {}
                        }
                    }
                    clauses.push(cl);
                } else {
                    self.emit_syntax_error(
                        self.current_span(),
                        "unrecognized clause in SCREEN SECTION entry",
                    );
                    self.advance();
                }
            }
            let end_sp = self.current_span();
            self.finalize_graphical_screen_entry(gui_kind, data_pos, start, end_sp, &mut clauses);
            let _ignored = self.consume_period();
            out.push(ScreenEntry {
                level,
                name,
                clauses,
                span: start.merge(end_sp),
            });
        }
        Ok(())
    }

    /// Emits trailing graphical screen diagnostics and synthesizes a benign `VALUE` clause when needed.
    ///
    /// # Arguments
    ///
    /// * `gui_kind` - Whether the entry declared an ACUCOBOL graphical control type.
    /// * `data_pos` - Whether geometry clauses referenced a runtime data item.
    /// * `start` - Entry start span.
    /// * `end_sp` - Entry closing period span.
    /// * `clauses` - Mutable clause list for the entry.
    pub(super) fn finalize_graphical_screen_entry(
        &mut self,
        gui_kind: GraphicalEntryKind,
        data_pos: DataItemPositionPresence,
        start: SourceSpan,
        end_sp: SourceSpan,
        clauses: &mut Vec<ScreenClauseAst>,
    ) {
        if data_pos == DataItemPositionPresence::FromDataItem {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(end_sp),
                String::from("screen positions from data-item is not implemented"),
            ));
        }
        if gui_kind == GraphicalEntryKind::GraphicalControl
            && !clauses.iter().any(|c| {
                matches!(
                    c,
                    ScreenClauseAst::Picture { .. }
                        | ScreenClauseAst::Value { .. }
                        | ScreenClauseAst::From { .. }
                        | ScreenClauseAst::To { .. }
                        | ScreenClauseAst::Using { .. }
                )
            })
        {
            clauses.push(ScreenClauseAst::Value {
                atom: ValueAtom::String {
                    prefix: crate::StringPrefix::Plain,
                    bytes: vec![b' '],
                },
                implicit_keyword: false,
                span: start,
            });
        }
    }

    /// Consumes ACUCOBOL graphical control type/modifier clauses in `SCREEN SECTION`.
    ///
    /// # Arguments
    ///
    /// * `gui_kind` - Updated to [`GraphicalEntryKind::GraphicalControl`] when a control type is seen.
    /// * `data_pos` - Updated when `LINES` references a runtime data item.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn try_parse_graphical_screen_clause(
        &mut self,
        gui_kind: &mut GraphicalEntryKind,
        data_pos: &mut DataItemPositionPresence,
    ) -> Result<bool> {
        self.skip_separators();
        if is_graphical_control_keyword(self.current_word()) {
            let sp = self.current_span();
            self.advance();
            *gui_kind = GraphicalEntryKind::GraphicalControl;
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(sp),
                String::from("GRAPHICAL CONTROL is not implemented"),
            ));
            return Ok(true);
        }
        if self.consume_any_word(&[
            "3-D", "UNSORTED", "BOXED", "ENGRAVED", "LOWERED", "RAISED", "RIMMED",
        ]) {
            return Ok(true);
        }
        if self.consume_any_word(&[
            "EXCEPTION-VALUE",
            "TERMINATION-VALUE",
            "CLINE",
            "CCOL",
            "CSIZE",
            "CLINES",
            "EVENT",
        ]) {
            let _ignored = self.consume_word("IS");
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            }
            let _ignored = self.parse_screen_bounded_expr()?;
            return Ok(true);
        }
        if self.consume_word("LINES") {
            let _ignored = self.consume_word("IS");
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            }
            let expr = self.parse_screen_bounded_expr()?;
            if matches!(expr, Expr::Data(_)) {
                *data_pos = DataItemPositionPresence::FromDataItem;
            }
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(self.current_span()),
                String::from("LINES clause is not implemented"),
            ));
            return Ok(true);
        }
        Ok(false)
    }

    /// Consumes a level number in `SCREEN SECTION` (allowing `88` without a parser error so sema reports it).
    pub(super) fn try_eat_screen_level_number(&mut self) -> Option<(LevelNumber, SourceSpan)> {
        self.skip_separators();
        let tok = self.peek().clone();
        let raw_num = match tok.kind {
            TokenKind::IntegerLit(sym) | TokenKind::Word { sym, .. } => {
                let s = self.sym_str(sym);
                if s.len() > 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                s.parse::<u8>().unwrap_or(0)
            }
            _ => return None,
        };
        let lvl = LevelNumber::parse(raw_num).ok()?;
        let sp = tok.span;
        self.advance();
        Some((lvl, sp))
    }

    /// Parses a single clause inside a `SCREEN SECTION` entry.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn try_parse_screen_section_clause(&mut self) -> Result<Option<ScreenClauseAst>> {
        self.skip_separators();
        let cl_sp = self.current_span();
        if let TokenKind::StringLit { prefix, ref bytes } = self.peek().kind {
            let atom = ValueAtom::String {
                prefix,
                bytes: bytes.clone(),
            };
            self.advance();
            return Ok(Some(ScreenClauseAst::Value {
                atom,
                implicit_keyword: true,
                span: cl_sp,
            }));
        }
        if self.at_word("PIC") || self.at_word("PICTURE") {
            if let Some((raw, sp)) = self.eat_picture_clause_m18_m19() {
                return Ok(Some(ScreenClauseAst::Picture { raw, span: sp }));
            }
            return Ok(None);
        }
        if self.consume_word("VALUE") || self.consume_word("VALUES") {
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("ARE");
            if let Some(atom) = self.parse_value_atom()? {
                return Ok(Some(ScreenClauseAst::Value {
                    atom,
                    implicit_keyword: false,
                    span: cl_sp.merge(self.current_span()),
                }));
            }
            return Ok(None);
        }
        if self.consume_word("FROM") {
            let expr = self.parse_screen_from_expr()?;
            return Ok(Some(ScreenClauseAst::From {
                span: cl_sp.merge(expr.span()),
                expr,
            }));
        }
        if self.consume_word("TO") {
            let target = self.parse_screen_target_ref()?;
            return Ok(Some(ScreenClauseAst::To {
                span: cl_sp.merge(target.span),
                target,
            }));
        }
        if self.consume_word("USING") {
            let target = self.parse_screen_target_ref()?;
            return Ok(Some(ScreenClauseAst::Using {
                span: cl_sp.merge(target.span),
                target,
            }));
        }
        if self.consume_word("USAGE") || is_bare_usage_keyword(self.current_word()) {
            let _ignored = self.consume_word("IS");
            if let Some(usage) = self.parse_usage_kind() {
                return Ok(Some(ScreenClauseAst::Usage { usage, span: cl_sp }));
            }
            return Ok(None);
        }
        if self.at_word("SIGN") || self.at_word("LEADING") || self.at_word("TRAILING") {
            let sign = self.parse_report_or_screen_sign_clause();
            return Ok(Some(ScreenClauseAst::Sign {
                span: cl_sp.merge(self.current_span()),
                sign,
            }));
        }
        if self.consume_any_word(&["JUSTIFIED", "JUST"]) {
            let _ignored = self.consume_word("RIGHT");
            return Ok(Some(ScreenClauseAst::Justified(cl_sp)));
        }
        if self.consume_word("OCCURS") {
            let occ = self.parse_occurs_clause();
            return Ok(Some(ScreenClauseAst::Occurs(occ)));
        }
        self.try_parse_common_screen_attr_clause(cl_sp, ScreenClauseSite::ScreenSection)
    }

    /// Parses `FROM <expr>` in `SCREEN SECTION`, rejecting dialect-reserved words used as data names.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_screen_from_expr(&mut self) -> Result<Expr> {
        self.skip_separators();
        if let TokenKind::Word {
            sym,
            role: WordRole::ReservedKeyword,
            ..
        } = self.peek().kind
        {
            let w = self.sym_str(sym);
            if !is_valid_reserved_expr_starter(w) {
                let sp = self.current_span();
                self.emit_syntax_error(
                    sp,
                    &format!("unexpected reserved word `{w}` in `FROM` clause"),
                );
                self.advance();
                let dummy = self.interner.intern("__INVALID_RESERVED_FROM")?;
                return Ok(Expr::Data(DataRef {
                    modifier: crate::ast::proc_div::DataRefModifier::Plain,
                    name: crate::ast::proc_div::QualifiedName {
                        base: dummy,
                        qualifiers: Vec::new(),
                        span: sp,
                    },
                    subscripts: Vec::new(),
                    refmod: None,
                    span: sp,
                }));
            }
        }
        self.parse_screen_bounded_expr()
    }

    /// Parses `TO <data-ref>` or `USING <data-ref>` in `SCREEN SECTION`, rejecting reserved words.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_screen_target_ref(&mut self) -> Result<DataRef> {
        self.skip_separators();
        if let TokenKind::Word {
            sym,
            role: WordRole::ReservedKeyword,
            ..
        } = self.peek().kind
        {
            let w = self.sym_str(sym);
            if !is_valid_reserved_expr_starter(w) {
                let sp = self.current_span();
                self.emit_syntax_error(sp, &format!("unexpected reserved word `{w}`"));
                self.advance();
                let dummy = self.interner.intern("__INVALID_RESERVED_TARGET")?;
                return Ok(DataRef {
                    modifier: crate::ast::proc_div::DataRefModifier::Plain,
                    name: crate::ast::proc_div::QualifiedName {
                        base: dummy,
                        qualifiers: Vec::new(),
                        span: sp,
                    },
                    subscripts: Vec::new(),
                    refmod: None,
                    span: sp,
                });
            }
        }
        self.parse_data_ref()
    }

    /// Parses screen positioning, visual, and input behavior clauses shared by `SCREEN SECTION`, `DISPLAY`, and `ACCEPT`.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Starting span of the clause.
    /// * `site` - Enclosing [`ScreenClauseSite`] (`ScreenSection` vs `AcceptOrDisplay`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn try_parse_common_screen_attr_clause(
        &mut self,
        cl_sp: SourceSpan,
        site: ScreenClauseSite,
    ) -> Result<Option<ScreenClauseAst>> {
        let had_with = self.consume_word("WITH");
        let cl_sp = if had_with { cl_sp } else { self.current_span() };

        if self.consume_word("AT") {
            if self.at_word("LINE") || self.at_word("COLUMN") || self.at_word("COL") {
                // `AT LINE ...` / `AT COLUMN ...`: fall through to `LINE` / `COLUMN`.
            } else {
                let expr = self.parse_screen_bounded_expr()?;
                let post_span = self.current_span();
                return Ok(Some(ScreenClauseAst::At {
                    span: cl_sp.merge(expr.span()),
                    expr,
                    post_span,
                }));
            }
        }
        if self.consume_word("LINE") {
            let _ignored = self.consume_word("NUMBER");
            let _ignored = self.consume_word("IS");
            let coord = self.parse_screen_coord_ast(cl_sp, site, ScreenCoordAxis::Line)?;
            return Ok(Some(ScreenClauseAst::Line(coord)));
        }
        if !self.col_is_custom_register() && self.consume_any_word(&["COLUMN", "COL", "POS"]) {
            let _ignored = self.consume_word("NUMBER");
            let _ignored = self.consume_word("IS");
            let coord = self.parse_screen_coord_ast(cl_sp, site, ScreenCoordAxis::Column)?;
            return Ok(Some(ScreenClauseAst::Column(coord)));
        }
        if self.consume_word("COLUMN") {
            let _ignored = self.consume_word("NUMBER");
            let _ignored = self.consume_word("IS");
            let coord = self.parse_screen_coord_ast(cl_sp, site, ScreenCoordAxis::Column)?;
            return Ok(Some(ScreenClauseAst::Column(coord)));
        }
        if self.consume_word("BLANK") {
            if self.consume_word("SCREEN") {
                return Ok(Some(ScreenClauseAst::BlankScreen(cl_sp)));
            }
            if self.consume_word("LINE") {
                return Ok(Some(ScreenClauseAst::BlankLine(cl_sp)));
            }
            if site == ScreenClauseSite::ScreenSection {
                let _ignored = self.consume_word("WHEN");
                let _ignored = self.consume_any_word(&["ZERO", "ZEROS", "ZEROES"]);
                return Ok(Some(ScreenClauseAst::BlankWhenZero(cl_sp)));
            }
            return Ok(Some(ScreenClauseAst::BlankScreen(cl_sp)));
        }
        if self.consume_word("ERASE") {
            let _ignored = self.consume_word("TO");
            let _ignored = self.consume_word("END");
            let _ignored = self.consume_word("OF");
            if self.consume_any_word(&["EOL", "LINE"]) {
                return Ok(Some(ScreenClauseAst::EraseEol(cl_sp)));
            }
            let _ignored = self.consume_any_word(&["EOS", "SCREEN"]);
            return Ok(Some(ScreenClauseAst::EraseEos(cl_sp)));
        }
        if let Some(flag_cl) = self.try_parse_simple_screen_flag(cl_sp) {
            return Ok(Some(flag_cl));
        }
        self.try_parse_parameterized_screen_clause(cl_sp, site)
    }

    /// Parses zero-operand visual/editing screen attribute flags (`BELL`, `HIGHLIGHT`, `AUTO`, etc.).
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Starting span of the attribute keyword.
    pub(super) fn try_parse_simple_screen_flag(
        &mut self,
        cl_sp: SourceSpan,
    ) -> Option<ScreenClauseAst> {
        if self.consume_any_word(&["BELL", "BEEP"]) {
            Some(ScreenClauseAst::Bell(cl_sp))
        } else if self.consume_any_word(&["HIGHLIGHT", "BRI", "BRIGHT"]) {
            Some(ScreenClauseAst::Highlight(cl_sp))
        } else if self.consume_word("LOWLIGHT") {
            Some(ScreenClauseAst::Lowlight(cl_sp))
        } else if self.consume_word("BLINK") {
            Some(ScreenClauseAst::Blink(cl_sp))
        } else if self.consume_any_word(&["REVERSE-VIDEO", "REVERSED", "REVERSE"]) {
            Some(ScreenClauseAst::ReverseVideo(cl_sp))
        } else if self.consume_word("UNDERLINE") {
            Some(ScreenClauseAst::Underline(cl_sp))
        } else if self.consume_word("OVERLINE") {
            Some(ScreenClauseAst::Overline(cl_sp))
        } else if self.consume_word("LEFTLINE") {
            Some(ScreenClauseAst::Leftline(cl_sp))
        } else if self.consume_word("RIGHTLINE") {
            Some(ScreenClauseAst::Rightline(cl_sp))
        } else if self.consume_word("GRID") {
            Some(ScreenClauseAst::Grid(cl_sp))
        } else if self.consume_any_word(&["AUTO", "AUTO-SKIP", "AUTOTERMINATE"]) {
            Some(ScreenClauseAst::Auto(cl_sp))
        } else if self.consume_word("TAB") {
            Some(ScreenClauseAst::Tab(cl_sp))
        } else if self.consume_word("SECURE") {
            Some(ScreenClauseAst::Secure(cl_sp))
        } else if self.consume_any_word(&["NO-ECHO", "OFF"]) {
            if self.dialect.screen_section_rules == coblang_diag::ScreenSectionRules::Std
                && self.dialect.is_strict_standard_cobol()
                && !self.dialect.is_cobc_flavor()
                && !self.is_explicitly_relaxed()
            {
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                    Some(cl_sp),
                    format!(
                        "`NO-ECHO` screen clause does not conform to {}",
                        self.dialect.base_dialect.display_label()
                    ),
                ));
            }
            Some(ScreenClauseAst::Secure(cl_sp))
        } else if self.consume_any_word(&["REQUIRED", "EMPTY-CHECK"]) {
            Some(ScreenClauseAst::Required(cl_sp))
        } else if self.consume_any_word(&["FULL", "LENGTH-CHECK"]) {
            Some(ScreenClauseAst::Full(cl_sp))
        } else if self.consume_word("ZERO-FILL") {
            Some(ScreenClauseAst::ZeroFill(cl_sp))
        } else if self.consume_word("INITIAL") {
            Some(ScreenClauseAst::Initial(cl_sp))
        } else {
            None
        }
    }

    /// Parses parameterized screen clauses (`PROMPT`, `UPDATE`, `SIZE`, colors, `SCROLL`, `TIMEOUT`, `CURSOR`).
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Starting span of the screen clause.
    /// * `site` - Enclosing [`ScreenClauseSite`] (`ScreenSection` vs `AcceptOrDisplay`).
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if expression parsing fails.
    pub(super) fn try_parse_parameterized_screen_clause(
        &mut self,
        cl_sp: SourceSpan,
        site: ScreenClauseSite,
    ) -> Result<Option<ScreenClauseAst>> {
        if self.consume_word("PROMPT") {
            let _ignored = self.consume_word("CHARACTER");
            let _ignored = self.consume_word("IS");
            let char_expr = if matches!(self.peek().kind, TokenKind::StringLit { .. })
                || match_figurative_word(self.current_word().unwrap_or("")).is_some()
                || (!self.at_end_or_period()
                    && !is_screen_clause_starter(self.current_word(), self.peek())
                    && !self.at_screen_io_boundary())
            {
                Some(self.parse_screen_bounded_expr()?)
            } else {
                None
            };
            return Ok(Some(ScreenClauseAst::Prompt {
                char_expr,
                span: cl_sp,
            }));
        }
        if self.consume_word_pair("NO", "UPDATE") || self.consume_word_pair("NO", "DEFAULT") {
            return Ok(Some(ScreenClauseAst::Update {
                enabled: false,
                span: cl_sp,
            }));
        }
        if self.consume_any_word(&["UPDATE", "DEFAULT"]) {
            return Ok(Some(ScreenClauseAst::Update {
                enabled: true,
                span: cl_sp,
            }));
        }
        if self.consume_word("PROTECTED") {
            if self.consume_word("SIZE") {
                let _ignored = self.consume_word("IS");
                let expr = self.parse_screen_bounded_expr()?;
                return Ok(Some(ScreenClauseAst::Size {
                    span: cl_sp.merge(expr.span()),
                    expr,
                }));
            }
            return Ok(Some(ScreenClauseAst::Auto(cl_sp)));
        }
        if self.consume_any_word(&["LOWER", "UPPER"]) {
            return Ok(Some(ScreenClauseAst::Conversion(cl_sp)));
        }
        if self.consume_word("SIZE") {
            let _ignored = self.consume_word("IS");
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            }
            let expr = self.parse_screen_bounded_expr()?;
            return Ok(Some(ScreenClauseAst::Size {
                span: cl_sp.merge(expr.span()),
                expr,
            }));
        }
        if self.consume_any_word(&["FOREGROUND-COLOR", "FOREGROUND-COLOUR", " FOREGROUND"]) {
            let _ignored = self.consume_word("IS");
            let expr = self.parse_screen_color_expr()?;
            return Ok(Some(ScreenClauseAst::ForegroundColor {
                span: cl_sp.merge(expr.span()),
                expr,
            }));
        }
        if self.consume_any_word(&["BACKGROUND-COLOR", "BACKGROUND-COLOUR", "BACKGROUND"]) {
            let _ignored = self.consume_word("IS");
            let expr = self.parse_screen_color_expr()?;
            return Ok(Some(ScreenClauseAst::BackgroundColor {
                span: cl_sp.merge(expr.span()),
                expr,
            }));
        }
        if self.consume_any_word(&["COLOR", "COLOUR"]) {
            let _ignored = self.consume_word("IS");
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            }
            let expr = self.parse_screen_bounded_expr()?;
            return Ok(Some(ScreenClauseAst::Color {
                span: cl_sp.merge(expr.span()),
                expr,
            }));
        }
        if self.consume_word("CONTROL") {
            let _ignored = self.consume_word("IS");
            let expr = self.parse_screen_bounded_expr()?;
            return Ok(Some(ScreenClauseAst::Control {
                span: cl_sp.merge(expr.span()),
                expr,
            }));
        }
        if self.consume_word("MODE") {
            let _ignored = self.consume_word("IS");
            let _ignored = self.consume_word("BLOCK");
            return Ok(Some(ScreenClauseAst::ModeIsBlock(cl_sp)));
        }
        if self.is_screen_conversion_reserved() && self.consume_word("CONVERSION") {
            return Ok(Some(ScreenClauseAst::Conversion(cl_sp)));
        }
        self.try_parse_scroll_timeout_cursor_clause(cl_sp, site)
    }

    /// Parses `SCROLL`, `TIME-OUT` / `BEFORE TIME`, and `CURSOR IS` screen clauses.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Starting span of the screen clause.
    /// * `site` - Enclosing [`ScreenClauseSite`] (`ScreenSection` vs `AcceptOrDisplay`).
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if expression or data-ref parsing fails.
    pub(super) fn try_parse_scroll_timeout_cursor_clause(
        &mut self,
        cl_sp: SourceSpan,
        site: ScreenClauseSite,
    ) -> Result<Option<ScreenClauseAst>> {
        if self.consume_word("SCROLL") {
            let down = if self.consume_word("DOWN") {
                true
            } else {
                let _ignored = self.consume_word("UP");
                false
            };
            let _ignored = self.consume_word("BY");
            self.skip_separators();
            let lines = if !self.at_end_or_period()
                && !is_screen_clause_starter(self.current_word(), self.peek())
                && !self.at_screen_io_boundary()
            {
                let e = self.parse_screen_bounded_expr()?;
                let _ignored = self.consume_any_word(&["LINE", "LINES"]);
                Some(e)
            } else {
                None
            };
            let scroll_sp = lines.as_ref().map_or_else(
                || {
                    self.skip_separators();
                    self.current_span()
                },
                Expr::span,
            );
            return Ok(Some(ScreenClauseAst::Scroll {
                down,
                lines,
                span: scroll_sp,
            }));
        }
        if self.consume_any_word(&["TIME-OUT", "TIMEOUT"]) {
            let _ignored = self.consume_word("AFTER");
            let expr = self.parse_screen_bounded_expr()?;
            let _ignored = self.consume_any_word(&["SECOND", "SECONDS"]);
            return Ok(Some(ScreenClauseAst::Timeout {
                span: cl_sp.merge(expr.span()),
                expr,
                unit_ms: 1000,
            }));
        }
        if self.consume_word_pair("BEFORE", "TIME") {
            let expr = self.parse_screen_bounded_expr()?;
            return Ok(Some(ScreenClauseAst::Timeout {
                span: cl_sp.merge(expr.span()),
                expr,
                unit_ms: 10,
            }));
        }
        if site == ScreenClauseSite::AcceptOrDisplay && self.consume_word("CURSOR") {
            let _ignored = self.consume_word("IS");
            let expr = self.parse_screen_bounded_expr()?;
            return Ok(Some(ScreenClauseAst::CursorOffset {
                span: cl_sp.merge(expr.span()),
                expr,
            }));
        }
        Ok(None)
    }

    /// Parses a `LINE` or `COLUMN` coordinate, detecting malformed inline signed or decimal literals.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Span of `LINE` / `COLUMN`.
    /// * `site` - Enclosing [`ScreenClauseSite`] (`ScreenSection` vs `AcceptOrDisplay`).
    /// * `axis` - Whether `LINE` or `COLUMN` is being parsed.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_screen_coord_ast(
        &mut self,
        cl_sp: SourceSpan,
        site: ScreenClauseSite,
        axis: ScreenCoordAxis,
    ) -> Result<ScreenCoordAst> {
        self.skip_separators();
        let dir = if self.consume_word("PLUS") {
            ScreenCoordDirAst::Plus
        } else if self.consume_word("MINUS") {
            ScreenCoordDirAst::Minus
        } else if self.peek().kind == TokenKind::Plus {
            self.advance();
            ScreenCoordDirAst::Plus
        } else if self.peek().kind == TokenKind::Minus {
            self.advance();
            ScreenCoordDirAst::Minus
        } else {
            ScreenCoordDirAst::Absolute
        };
        self.skip_separators();
        if self.at_end_or_period()
            || (site == ScreenClauseSite::ScreenSection
                && is_screen_clause_starter(self.current_word(), self.peek()))
            || (site == ScreenClauseSite::AcceptOrDisplay && self.at_screen_io_coord_end(axis))
        {
            let default_expr = if dir == ScreenCoordDirAst::Absolute {
                None
            } else {
                let one_sym = self.interner.intern("1")?;
                Some(Expr::Literal {
                    atom: ValueAtom::Integer(one_sym),
                    span: cl_sp,
                })
            };
            return Ok(ScreenCoordAst {
                dir,
                expr: default_expr,
                malformed_literal: None,
                span: cl_sp,
            });
        }
        let tok_sp = self.current_span();
        let malformed_literal = match self.peek().kind {
            TokenKind::IntegerLit(sym) if self.sym_str(sym).starts_with(['+', '-']) => Some(tok_sp),
            TokenKind::DecimalLit { .. } => Some(tok_sp),
            _ => None,
        };
        let expr = self.parse_screen_bounded_expr()?;
        let end_sp = expr.span();
        Ok(ScreenCoordAst {
            dir,
            expr: Some(expr),
            malformed_literal,
            span: cl_sp.merge(end_sp),
        })
    }

    /// Parses a color value (`BLACK`..`WHITE` named constant or numeric expression).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_screen_color_expr(&mut self) -> Result<Expr> {
        self.skip_separators();
        if let TokenKind::Word { sym, .. } = self.peek().kind
            && !self.declared_data_names.contains(&sym)
            && let Some(code_str) = named_screen_color_digit(self.kw_str(sym))
        {
            let sp = self.current_span();
            self.advance();
            let raw = self.interner.intern(code_str)?;
            return Ok(Expr::Literal {
                atom: ValueAtom::Integer(raw),
                span: sp,
            });
        }
        self.parse_screen_bounded_expr()
    }

    /// Parses a scalar operand inside a screen clause without greedily consuming binary `+`/`-` across clauses.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_screen_bounded_expr(&mut self) -> Result<Expr> {
        if self.peek().kind == TokenKind::LParen {
            return self.parse_expr();
        }
        self.parse_prefix_expr_for_screen()
    }

    /// Parses a single primary/atom expression (`IntLit`, `StringLit`, `Figurative`, `FunctionCall`, or `DataRef`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_prefix_expr_for_screen(&mut self) -> Result<Expr> {
        self.in_fn_arg_list = self.in_fn_arg_list.saturating_add(1);
        let res = self.parse_prefix_expr();
        self.in_fn_arg_list = self.in_fn_arg_list.saturating_sub(1);
        res
    }

    /// Checks whether `(` starts an MS-COBOL `( [line] , [col] )` position spec and parses it.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn try_parse_ms_position_clause(&mut self) -> Result<Option<ScreenClauseAst>> {
        self.skip_separators();
        if self.peek().kind != TokenKind::LParen || !self.lparen_has_top_level_comma() {
            return Ok(None);
        }
        let start = self.current_span();
        self.enter_paren();
        self.in_fn_arg_list = self.in_fn_arg_list.saturating_add(1);
        let line = if self.preceded_by_separator() {
            None
        } else {
            Some(self.parse_expr()?)
        };
        let col = if self.tokens.get(self.pos).is_some_and(|t| {
            !matches!(
                t.kind,
                TokenKind::RParen | TokenKind::Period | TokenKind::Eof
            )
        }) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.in_fn_arg_list = self.in_fn_arg_list.saturating_sub(1);
        let end = self.exit_paren();
        Ok(Some(ScreenClauseAst::MsPosition {
            line,
            col,
            span: start.merge(end),
        }))
    }
}
