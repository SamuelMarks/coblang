//! Cohesive `group_driver` submodule for `parser`.

use super::{Parser, SENTINEL_EOF};
use crate::ast::{CompilationUnit, InterfaceUnit, MethodUnit};
use crate::token::{Token, TokenKind};
use coblang_common::{Dialect, Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, ExplicitSyntaxRelaxation, WarningGroup};
use coblang_pp::MarginZone;

impl Parser<'_> {
    /// Parses an OO `INTERFACE-ID` unit.
    ///
    /// # Arguments
    ///
    /// * `start_span` - Opening span of the unit.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_interface_unit(&mut self, start_span: SourceSpan) -> Result<InterfaceUnit> {
        let interface_id = self.parse_interface_id_clause()?;
        let environment = self.parse_optional_environment_division()?;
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
        let end_span = if self.at_word("END") && self.peek_word_at(1, "INTERFACE") {
            self.consume_end_unit_marker("INTERFACE", Some(interface_id.name))
        } else {
            interface_id.span
        };
        Ok(InterfaceUnit {
            interface_id,
            environment,
            methods,
            span: start_span.merge(end_span),
        })
    }

    /// Parses a single `METHOD-ID` unit.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_method_unit(&mut self) -> Result<MethodUnit> {
        let start = self.current_span();
        let method_id = self.parse_method_id_clause()?;
        let environment = self.parse_optional_environment_division()?;
        let data = self.parse_optional_data_division()?;
        let procedure = self.parse_optional_procedure_division()?;
        let mut end_span = procedure.span.unwrap_or(method_id.span);
        let expected = match method_id.property_role {
            crate::ast::MethodPropertyRole::StandardMethod => Some(method_id.name),
            crate::ast::MethodPropertyRole::GetProperty
            | crate::ast::MethodPropertyRole::SetProperty => None,
        };
        if self.at_word("END") && self.peek_word_at(1, "METHOD") {
            end_span = self.consume_end_unit_marker("METHOD", expected);
        }
        Ok(MethodUnit {
            method_id,
            environment,
            data,
            procedure,
            span: start.merge(end_span),
        })
    }

    /// Checks whether the current cursor starts a nested `IDENTIFICATION DIVISION`, `PROGRAM-ID`, or `FUNCTION-ID`.
    #[must_use]
    pub(crate) fn starts_nested_program(&self) -> bool {
        self.at_word("PROGRAM-ID")
            || self.at_word("FUNCTION-ID")
            || ((self.at_word("IDENTIFICATION") || self.at_word("ID"))
                && self.peek_word_at(1, "DIVISION"))
    }

    /// Consumes `END <unit_kw> [name].`, validating matching unit identifier if both are present.
    ///
    /// # Arguments
    ///
    /// * `unit_kw` - Expected keyword (`"PROGRAM"`, `"FUNCTION"`, `"CLASS"`, `"INTERFACE"`, `"FACTORY"`, `"OBJECT"`, `"METHOD"`).
    /// * `expected_name` - Optional expected `SymbolId` declared in `<UNIT>-ID`.
    pub(super) fn consume_end_unit_marker(
        &mut self,
        unit_kw: &str,
        expected_name: Option<SymbolId>,
    ) -> SourceSpan {
        self.advance();
        self.advance();
        let eaten = if unit_kw == "PROGRAM" {
            self.eat_program_id_or_end_sym()
        } else {
            self.eat_any_word_or_string_sym()
        };
        if let Some((end_sym, name_span)) = eaten {
            if let Some(exp) = expected_name
                && end_sym != exp
            {
                let end_str = self.interner.resolve_original(end_sym).unwrap_or("?");
                let exp_str = self.interner.resolve_original(exp).unwrap_or("?");
                self.emit_syntax_error(
                    name_span,
                    &format!(
                        "END {unit_kw} '{end_str}' is different from {unit_kw}-ID '{exp_str}'"
                    ),
                );
            }
        } else if matches!(unit_kw, "CLASS" | "INTERFACE") {
            let kind_lower = unit_kw.to_ascii_lowercase();
            self.emit_syntax_error(
                self.current_span(),
                &format!("syntax error, unexpected ., expecting {kind_lower}-name"),
            );
        }
        let end_span = self.current_span();
        let _ignored = self.consume_period();
        end_span
    }

    /// Returns a reference to the current [`Token`] (or synthesized EOF).
    #[must_use]
    pub(crate) fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&SENTINEL_EOF)
    }

    /// Returns a reference to the token at relative lookahead `offset`, if within bounds.
    ///
    /// # Arguments
    ///
    /// * `offset` - Non-negative token offset from `self.pos`.
    #[must_use]
    pub(crate) fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    /// Returns the [`SourceSpan`] at `self.pos`.
    #[must_use]
    pub(crate) fn current_span(&self) -> SourceSpan {
        self.tokens.get(self.pos).map_or(self.eof_span, |t| t.span)
    }

    /// Returns `true` when at `TokenKind::Eof` or past the end of `self.tokens`.
    #[must_use]
    pub(crate) fn at_eof(&self) -> bool {
        self.tokens
            .get(self.pos)
            .is_none_or(|t| t.kind == TokenKind::Eof)
    }

    /// Returns `true` when the next non-separator token is `TokenKind::Eof` (or slice end) or `TokenKind::Period`.
    #[must_use]
    pub(crate) fn at_end_or_period(&self) -> bool {
        matches!(
            self.peek_non_sep_at(0).unwrap_or(&SENTINEL_EOF).kind,
            TokenKind::Eof | TokenKind::Period
        )
    }

    /// Checks whether the next two non-separator tokens are words matching `(first, second)`.
    ///
    /// # Arguments
    ///
    /// * `first` - Expected first canonical uppercase keyword.
    /// * `second` - Expected second canonical uppercase keyword.
    #[must_use]
    pub(crate) fn at_word_pair(&self, first: &str, second: &str) -> bool {
        (self.peek_word_str_at(0), self.peek_word_str_at(1)) == (Some(first), Some(second))
    }

    /// Consumes two consecutive keywords `first` and `second` if both match, returning `true`.
    ///
    /// # Arguments
    ///
    /// * `first` - Expected first canonical uppercase keyword.
    /// * `second` - Expected second canonical uppercase keyword.
    pub(crate) fn consume_word_pair(&mut self, first: &str, second: &str) -> bool {
        self.skip_separators();
        if self.at_word_pair(first, second) {
            self.advance();
            self.advance();
            true
        } else {
            false
        }
    }

    /// Consumes the current token if it is a `Word` matching any entry in `words`.
    ///
    /// # Arguments
    ///
    /// * `words` - Slice of canonical uppercase keywords to match.
    pub(crate) fn consume_any_word(&mut self, words: &[&str]) -> bool {
        self.skip_separators();
        if self.current_word().is_some_and(|w| words.contains(&w)) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// Returns `true` when positioned at `END {PROGRAM | FUNCTION | CLASS | INTERFACE | FACTORY | OBJECT | METHOD}`.
    #[must_use]
    pub(crate) fn at_end_unit_header(&self) -> bool {
        matches!(
            (self.peek_word_str_at(0), self.peek_word_str_at(1)),
            (
                Some("END"),
                Some(
                    "PROGRAM"
                        | "FUNCTION"
                        | "CLASS"
                        | "INTERFACE"
                        | "FACTORY"
                        | "OBJECT"
                        | "METHOD"
                )
            )
        )
    }

    /// Advances past one token (if not at `Eof`) and skips separator commas/semicolons.
    pub(crate) fn advance(&mut self) {
        if !self.at_eof() {
            self.pos += 1;
        }
        self.skip_separators();
    }

    /// Skips optional COBOL noise separators (`,` and `;`).
    pub(crate) fn skip_separators(&mut self) {
        while let Some(tok) = self.tokens.get(self.pos) {
            if matches!(tok.kind, TokenKind::Comma | TokenKind::Semicolon) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Returns `true` when at least one `,` or `;` separator immediately preceded `tokens[self.pos]`.
    #[must_use]
    pub(crate) fn preceded_by_separator(&self) -> bool {
        self.pos
            .checked_sub(1)
            .and_then(|prev| self.tokens.get(prev))
            .is_some_and(|tok| matches!(tok.kind, TokenKind::Comma | TokenKind::Semicolon))
    }

    /// Skips separator commas, semicolons, stray empty periods, and listing control directives.
    pub(crate) fn skip_noise(&mut self) {
        while let Some(tok) = self.tokens.get(self.pos) {
            if matches!(
                tok.kind,
                TokenKind::Comma | TokenKind::Semicolon | TokenKind::Period
            ) {
                self.pos += 1;
            } else if !self.try_skip_listing_directive() {
                break;
            }
        }
    }

    /// Consumes a single `EJECT`, `SKIP1`, `SKIP2`, `SKIP3`, or `TITLE [<string>]` listing directive if not shadowed by a declared data item.
    pub(crate) fn try_skip_listing_directive(&mut self) -> bool {
        let TokenKind::Word { sym, .. } = self.peek().kind else {
            return false;
        };
        if self.declared_data_names.contains(&sym) {
            return false;
        }
        match self.sym_str(sym) {
            "EJECT" | "SKIP1" | "SKIP2" | "SKIP3" => {
                self.pos += 1;
                true
            }
            "TITLE" => {
                self.pos += 1;
                if self
                    .tokens
                    .get(self.pos)
                    .is_some_and(|t| matches!(t.kind, TokenKind::StringLit { .. }))
                {
                    self.pos += 1;
                }
                true
            }
            _ => false,
        }
    }

    /// Consumes leading `PROCESS`, `CBL`, and `@OPTIONS` compiler cards before `IDENTIFICATION DIVISION`.
    pub(crate) fn skip_top_level_directive_cards(&mut self) {
        while let TokenKind::Word { sym, .. } = self.peek().kind {
            let kw = self.kw_str(sym);
            if !matches!(kw, "PROCESS" | "CBL" | "@OPTIONS") {
                break;
            }
            let card_span = self.peek().span;
            let card_line = if self.root_line_map.is_empty() {
                None
            } else {
                Some(self.line_no_for_span(card_span))
            };
            let orig_kw = String::from(self.interner.resolve_original(sym).unwrap_or(kw));
            self.advance();
            let mut arg_count = 0_usize;
            while !self.at_eof() {
                let next_span = self.current_span();
                if let Some(ln) = card_line {
                    if self.line_no_for_span(next_span) != ln {
                        break;
                    }
                } else if matches!(
                    self.current_word(),
                    Some(
                        "IDENTIFICATION"
                            | "ID"
                            | "PROGRAM-ID"
                            | "FUNCTION-ID"
                            | "CLASS-ID"
                            | "INTERFACE-ID"
                            | "ENVIRONMENT"
                            | "DATA"
                            | "PROCEDURE"
                    )
                ) || self.peek().kind == TokenKind::Period
                {
                    let _ignored = self.consume_period();
                    break;
                }
                self.pos += 1;
                arg_count += 1;
            }
            if arg_count > 0 && self.dialect.base_dialect != Dialect::Ibm {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::IbmCdf,
                    Some(card_span),
                    format!("ignoring unknown directive: '{orig_kw}'"),
                ));
            }
            self.skip_noise();
        }
    }

    /// Resolves the canonical uppercase string of `sym` (`""` if unknown).
    ///
    /// # Arguments
    ///
    /// * `sym` - Interned symbol ID.
    #[must_use]
    pub(crate) fn sym_str(&self, sym: SymbolId) -> &str {
        self.interner.resolve_canonical(sym).unwrap_or("")
    }

    /// Resolves `sym` through active `>>COBOL-WORDS` / `$SET` / `-freserved=` aliases and `REMOVE` rules.
    ///
    /// # Arguments
    ///
    /// * `sym` - Interned symbol ID.
    #[must_use]
    pub(crate) fn kw_str(&self, sym: SymbolId) -> &str {
        if let Some(&target) = self.word_directives.word_aliases.get(&sym) {
            return self.sym_str(target);
        }
        if self.word_directives.unreserved_syms.contains(&sym) {
            return "";
        }
        self.sym_str(sym)
    }

    /// Returns `true` when `-frelax-syntax-checks` (or vendor-relaxed default) is active.
    #[must_use]
    pub(crate) const fn is_explicitly_relaxed(&self) -> bool {
        matches!(
            self.dialect.explicit_relax_syntax,
            ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        )
    }

    /// Emits `<header> header missing` (or `<header> header missing - assumed` under `-frelax-syntax-checks`).
    ///
    /// # Arguments
    ///
    /// * `span` - Source span where the omitted header was expected.
    /// * `header` - Canonical header name (e.g. `"PROGRAM-ID"`).
    pub(crate) fn emit_missing_header(&mut self, span: SourceSpan, header: &str) {
        if self.is_explicitly_relaxed() {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(span),
                format!("{header} header missing - assumed"),
            ));
        } else {
            self.emit_syntax_error(span, &format!("{header} header missing"));
        }
    }

    /// Emits `optional period used` according to `-fmissing-period` / [`WarningGroup::MissingPeriod`].
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of the token immediately following the omitted period.
    pub(crate) fn emit_optional_period_warning(&mut self, span: SourceSpan) {
        let default_disp =
            if self.dialect.base_dialect == Dialect::Cobol85 && !self.is_explicitly_relaxed() {
                coblang_diag::FeatureDisposition::Error
            } else {
                coblang_diag::FeatureDisposition::Warning
            };
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::MissingPeriod)
            .copied()
            .unwrap_or(default_disp);
        match disp {
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable
            | coblang_diag::FeatureDisposition::Archaic => {
                self.emit_syntax_error(span, "optional period used");
            }
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Obsolete => {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::MissingPeriod,
                    Some(span),
                    String::from("optional period used"),
                ));
            }
        }
    }

    /// Consumes `.` after a division header or emits [`Self::emit_optional_period_warning`] at the next token.
    pub(crate) fn consume_header_period(&mut self) {
        if !self.consume_period() {
            self.emit_optional_period_warning(self.current_span());
        }
    }

    /// Checks whether the current token is a `TokenKind::Word` matching `kw` (uppercase).
    ///
    /// # Arguments
    ///
    /// * `kw` - Canonical uppercase keyword to match.
    #[must_use]
    pub(crate) fn at_word(&self, kw: &str) -> bool {
        self.peek_word_at(0, kw)
    }

    /// Checks whether the token at `self.pos + offset` (ignoring `,`/`;` only at 0) matches `kw`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Token lookahead offset.
    /// * `kw` - Canonical uppercase keyword to match.
    #[must_use]
    pub(crate) fn peek_word_at(&self, offset: usize, kw: &str) -> bool {
        let Some(tok) = self.peek_non_sep_at(offset) else {
            return false;
        };
        match tok.kind {
            TokenKind::Word { sym, .. } => self.kw_str(sym) == kw,
            _ => false,
        }
    }

    /// Peeks the `offset`-th non-comma/semicolon token starting from `self.pos`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Logical non-separator token index.
    #[must_use]
    pub(crate) fn peek_non_sep_at(&self, offset: usize) -> Option<&Token> {
        let mut idx = self.pos;
        let mut remaining = offset;
        while let Some(tok) = self.tokens.get(idx) {
            if matches!(tok.kind, TokenKind::Comma | TokenKind::Semicolon) {
                idx += 1;
                continue;
            }
            if remaining == 0 {
                return Some(tok);
            }
            remaining -= 1;
            idx += 1;
        }
        None
    }

    /// Consumes the current token if it is `kw`, returning `true`.
    ///
    /// # Arguments
    ///
    /// * `kw` - Canonical uppercase keyword.
    pub(crate) fn consume_word(&mut self, kw: &str) -> bool {
        self.skip_separators();
        if self.at_word(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// Consumes a single `TokenKind::Period` if present (emitting `ignoring redundant .` on consecutive periods), returning `true`.
    pub(crate) fn consume_period(&mut self) -> bool {
        self.skip_separators();
        if let Some(first_span) = self
            .tokens
            .get(self.pos)
            .filter(|t| t.kind == TokenKind::Period)
            .map(|t| t.span)
        {
            self.pos += 1;
            let mut saw_redundant_dot = false;
            while let Some(t) = self.tokens.get(self.pos) {
                if t.kind == TokenKind::Period {
                    saw_redundant_dot = true;
                    self.pos += 1;
                } else if matches!(t.kind, TokenKind::Comma | TokenKind::Semicolon) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if saw_redundant_dot {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(first_span),
                    String::from("ignoring redundant ."),
                ));
            }
            true
        } else {
            false
        }
    }

    /// Synchronizes forward to and consumes the next `TokenKind::Period` (stopping before `EOF`).
    pub(crate) fn consume_to_period(&mut self) {
        while !self.at_eof() {
            if self.consume_period() {
                return;
            }
            self.pos += 1;
        }
    }

    /// Consumes any `Word` token and returns `(SymbolId, SourceSpan, MarginZone)`.
    #[must_use]
    pub(crate) fn eat_word(&mut self) -> Option<(SymbolId, SourceSpan, MarginZone)> {
        self.skip_separators();
        let tok = self.tokens.get(self.pos)?;
        if let TokenKind::Word { sym, area, .. } = tok.kind {
            let span = tok.span;
            self.advance();
            Some((sym, span, area))
        } else {
            None
        }
    }

    /// Consumes a `Word` or `StringLit` or `IntegerLit` as a `SymbolId` (used for program/entry names).
    pub(crate) fn eat_any_word_or_string_sym(&mut self) -> Option<(SymbolId, SourceSpan)> {
        self.skip_separators();
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Word { sym, .. } | TokenKind::IntegerLit(sym) => {
                self.advance();
                Some((sym, tok.span))
            }
            TokenKind::StringLit { bytes, .. } => {
                self.advance();
                let s = String::from_utf8_lossy(&bytes);
                let sym = self.interner.intern(s.trim_end_matches('\0')).ok()?;
                Some((sym, tok.span))
            }
            _ => None,
        }
    }

    /// Consumes a `PROGRAM-ID` or `END PROGRAM` identifier (`Word`, `IntegerLit`, or space-trimmed `StringLit`).
    pub(crate) fn eat_program_id_or_end_sym(&mut self) -> Option<(SymbolId, SourceSpan)> {
        self.skip_separators();
        let tok = self.tokens.get(self.pos)?.clone();
        match tok.kind {
            TokenKind::Word { sym, .. } | TokenKind::IntegerLit(sym) => {
                self.advance();
                Some((sym, tok.span))
            }
            TokenKind::StringLit { bytes, .. } => {
                self.advance();
                let raw_s = String::from_utf8_lossy(&bytes);
                let clean = raw_s.trim_end_matches('\0');
                let trimmed = clean.trim_matches(' ');
                let norm = if clean.is_empty() || trimmed.is_empty() {
                    if clean.is_empty() { " " } else { clean }
                } else {
                    if matches!(self.dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
                        if clean.starts_with(' ') {
                            self.sink.emit(Diagnostic::warning(
                                DiagnosticCode::W0006GeneralWarning,
                                WarningGroup::Others,
                                Some(tok.span),
                                format!(
                                    "'{clean}' literal includes leading spaces which are omitted"
                                ),
                            ));
                        }
                        if clean.ends_with(' ') {
                            self.sink.emit(Diagnostic::warning(
                                DiagnosticCode::W0006GeneralWarning,
                                WarningGroup::Others,
                                Some(tok.span),
                                format!(
                                    "'{clean}' literal includes trailing spaces which are omitted"
                                ),
                            ));
                        }
                    }
                    trimmed
                };
                let sym = self.interner.intern(norm).ok()?;
                Some((sym, tok.span))
            }
            _ => None,
        }
    }

    /// Consumes a `Word`, `IntegerLit`, or `StringLit` into a strongly-typed [`crate::ast::SpecialNamesAtom`].
    pub(crate) fn eat_special_names_atom(&mut self) -> Option<crate::ast::SpecialNamesAtom> {
        self.skip_separators();
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Word { sym, .. } => {
                self.advance();
                Some(crate::ast::SpecialNamesAtom::Word(sym))
            }
            TokenKind::IntegerLit(sym) => {
                self.advance();
                Some(crate::ast::SpecialNamesAtom::OrdinalOneBased(sym))
            }
            TokenKind::StringLit { bytes, prefix } => {
                self.advance();
                if prefix == crate::StringPrefix::HexX {
                    Some(crate::ast::SpecialNamesAtom::RawHexBytes(bytes))
                } else {
                    Some(crate::ast::SpecialNamesAtom::StringBytes(bytes))
                }
            }
            _ => None,
        }
    }

    /// Emits a syntax error [`Diagnostic`] into `self.sink`.
    ///
    /// # Arguments
    ///
    /// * `span` - Error location span.
    /// * `msg` - Diagnostic message.
    pub(crate) fn emit_syntax_error(&mut self, span: SourceSpan, msg: &str) {
        self.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(span),
            String::from(msg),
        ));
    }

    /// Returns `true` when enforcing strict standard COBOL prior to `COBOL-74` (`Cobol60`..=`Cobol68`).
    #[must_use]
    pub(crate) const fn is_pre_cobol74_strict(&self) -> bool {
        self.dialect.is_strict_standard_cobol()
            && matches!(
                self.dialect.base_dialect,
                Dialect::Cobol60
                    | Dialect::Cobol61
                    | Dialect::Cobol61Extended
                    | Dialect::Cobol65
                    | Dialect::Cobol68
            )
    }

    /// Emits `E0009DialectUnconformable` for `construct` when `self.is_pre_cobol74_strict()` holds.
    ///
    /// # Arguments
    ///
    /// * `construct` - Human-readable COBOL-74+ feature or verb name.
    /// * `span` - Offending token span.
    pub(crate) fn reject_in_pre_cobol74(&mut self, construct: &str, span: SourceSpan) {
        if self.is_pre_cobol74_strict() {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "{construct} does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
    }

    /// Returns `true` when enforcing strict standard COBOL prior to `COBOL-85` (`Cobol60`..=`Cobol74`).
    #[must_use]
    pub(crate) const fn is_pre_cobol85_strict(&self) -> bool {
        self.dialect.is_strict_standard_cobol()
            && !self.dialect.is_cobc_flavor()
            && self.dialect.base_dialect.is_pre_cobol85()
    }

    /// Emits `E0009DialectUnconformable` for `construct` when `self.is_pre_cobol85_strict()` holds.
    ///
    /// # Arguments
    ///
    /// * `construct` - Human-readable COBOL-85+ feature, clause, or verb name.
    /// * `span` - Offending token span.
    pub(crate) fn reject_in_pre_cobol85(&mut self, construct: &str, span: SourceSpan) {
        if self.is_pre_cobol85_strict() {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "{construct} does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
    }

    /// Returns `true` when enforcing strict standard COBOL prior to `COBOL-2002` (`Cobol60`..=`Cobol85`).
    #[must_use]
    pub(crate) const fn is_pre_cobol2002_strict(&self) -> bool {
        self.dialect.is_strict_standard_cobol()
            && !self.dialect.is_cobc_flavor()
            && self.dialect.base_dialect.is_cobol85_or_earlier()
    }

    /// Emits `E0009DialectUnconformable` for `construct` when `self.is_pre_cobol2002_strict()` holds.
    ///
    /// # Arguments
    ///
    /// * `construct` - Human-readable COBOL-2002+ feature, clause, or verb name.
    /// * `span` - Offending token span.
    pub(crate) fn reject_in_pre_cobol2002(&mut self, construct: &str, span: SourceSpan) {
        if self.is_pre_cobol2002_strict() {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "{construct} does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
    }
}

/// Extracts the [`SourceSpan`] of a [`CompilationUnit`].
///
/// # Arguments
///
/// * `unit` - Compilation unit reference.
#[must_use]
pub(super) const fn unit_span(unit: &CompilationUnit) -> SourceSpan {
    match unit {
        CompilationUnit::Program(p) => p.span,
        CompilationUnit::Function(f) => f.span,
        CompilationUnit::Class(c) => c.span,
        CompilationUnit::Interface(i) => i.span,
    }
}
