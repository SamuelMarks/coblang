//! Cohesive `typedef_and_value` submodule for `data`.

use super::validate_clauses::{
    build_const_value_clause, compute_const_string_unit_len, is_data_clause_starter,
    is_non_value_clause_starter, push_const_value_atom, push_unsigned_const_decimal,
};
use super::{ConstExprScanState, match_figurative_word};
use crate::ast::{
    FigurativeValue, KeyOrder, OccursClause, OccursKeySpec, OccursSyntaxMeta, OccursUpperBound,
    ValueAtom, ValueClause, ValueRange,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};

impl Parser<'_> {
    /// Parses `OCCURS ...` anchored at `span`, optionally consuming ISO `VARYING` subclauses.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of the `OCCURS` keyword.
    /// * `allow_iso_varying` - `true` in `DATA DIVISION` tables, `false` in `REPORT SECTION` entries.
    pub(super) fn parse_occurs_clause_with_mode(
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
    pub(super) fn parse_occurs_key_clause(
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
    pub(super) fn parse_dynamic_occurs_spec(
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
    pub(super) fn parse_occurs_varying_list(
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
    pub(super) fn parse_occurs_indexed_by_list(&mut self, indexed_by: &mut Vec<SymbolId>) {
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
    pub(super) fn parse_value_clause_with_mode(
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
    pub(super) fn parse_const_expr_value_clause(
        &mut self,
        span: SourceSpan,
    ) -> Result<ValueClause> {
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
    pub(super) fn try_consume_const_expr_op(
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
    pub(super) fn try_consume_infallible_const_literal(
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
    pub(super) fn consume_concatenated_const_string_lit(&mut self, mut bytes: Vec<u8>) -> Vec<u8> {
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
    pub(super) fn try_consume_simple_const_word_atom(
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
    pub(super) fn eval_const_int_slice(
        &self,
        ranges: &[ValueRange],
        left_to_right: bool,
    ) -> Option<i64> {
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
    pub(super) fn eval_const_slice_expr(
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
    pub(super) fn eval_const_slice_term(
        &self,
        ranges: &[ValueRange],
        idx: &mut usize,
    ) -> Option<i64> {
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
    pub(super) fn eval_const_slice_primary(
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
    pub(super) fn peek_const_op_str(&self, ranges: &[ValueRange], idx: usize) -> Option<&str> {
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
    pub(super) fn eval_const_int_atom(&self, atom: &ValueAtom) -> Option<i64> {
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
}
