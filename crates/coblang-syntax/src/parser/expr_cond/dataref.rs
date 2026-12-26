//! Cohesive `dataref` submodule for `expr_cond`.

use super::conditions::{is_known_intrinsic_name, lhs_dummy_sym};
use crate::ast::data_div::ValueAtom;
use crate::ast::proc_div::{
    BinaryOp, DataRef, DataRefModifier, Expr, FunctionCallSyntax, PassingMode, QualifiedName,
    RefModSpec, SubscriptItem, UnaryOp,
};
use crate::parser::Parser;
use crate::parser::data::match_figurative_word;
use crate::token::{StringPrefix, TokenKind};
use coblang_common::{Result, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode};

impl Parser<'_> {
    /// Parses a qualified name (`base [{IN | OF} qual ...]`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_qualified_name(&mut self) -> Result<QualifiedName> {
        self.tick()?;
        let start = self.current_span();
        let (base, mut end_span) = if let Some(pair) = self.eat_any_word_or_string_sym() {
            pair
        } else {
            self.emit_syntax_error(start, "expected identifier");
            let stop_for_rparen = self.paren_depth > 0 && self.peek().kind == TokenKind::RParen;
            if !self.at_eof() && !self.at_period() && !stop_for_rparen {
                self.advance();
            }
            (self.interner.intern("__MISSING_IDENT")?, start)
        };
        let mut qualifiers = Vec::new();
        while self.consume_word("IN") || self.consume_word("OF") {
            if let Some((q, q_span, _)) = self.eat_word() {
                qualifiers.push(q);
                end_span = q_span;
            } else {
                self.emit_syntax_error(self.current_span(), "expected qualifier after `IN`/`OF`");
                break;
            }
        }
        Ok(QualifiedName {
            base,
            qualifiers,
            span: start.merge(end_span),
        })
    }

    /// Parses a [`DataRef`] (`[ADDRESS OF | LENGTH OF] base [IN/OF ...] [(subs...)] [(off:len)]`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_data_ref(&mut self) -> Result<DataRef> {
        let start = self.current_span();
        let modifier = if self.at_word("ADDRESS") && self.peek_word_at(1, "OF") {
            self.advance();
            self.advance();
            DataRefModifier::AddressOf
        } else if (self.at_word("LENGTH") || self.at_word("BYTE-LENGTH") || self.at_word("SIZE"))
            && self.peek_word_at(1, "OF")
        {
            self.advance();
            self.advance();
            DataRefModifier::LengthOf
        } else {
            DataRefModifier::Plain
        };

        self.skip_separators();
        if let TokenKind::Word { sym, .. } = self.peek().kind
            && !self.declared_data_names.contains(&sym)
        {
            let up = self.kw_str(sym);
            if up == "COL" && !self.col_is_custom_register() {
                let sp = self.current_span();
                self.emit_syntax_error(sp, "syntax error, unexpected COL");
                self.advance();
                let dummy = self.interner.intern("__INVALID_RESERVED_TARGET")?;
                return Ok(DataRef {
                    modifier,
                    name: QualifiedName {
                        base: dummy,
                        qualifiers: Vec::new(),
                        span: sp,
                    },
                    subscripts: Vec::new(),
                    refmod: None,
                    span: start.merge(sp),
                });
            }
            if matches!(
                up,
                "DEBUG-NAME"
                    | "DEBUG-LINE"
                    | "DEBUG-CONTENTS"
                    | "DEBUG-SUB-1"
                    | "DEBUG-SUB-2"
                    | "DEBUG-SUB-3"
            ) && self.dialect.explicit_reserved_words.contains(up)
            {
                let sp = self.current_span();
                let up_owned = up.to_owned();
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(sp),
                    format!("'{up_owned}' is a reserved word, but isn't supported"),
                ));
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(sp),
                    format!("'{up_owned}' cannot be used here"),
                ));
                self.advance();
                let dummy = self.interner.intern("__INVALID_RESERVED_TARGET")?;
                return Ok(DataRef {
                    modifier,
                    name: QualifiedName {
                        base: dummy,
                        qualifiers: Vec::new(),
                        span: sp,
                    },
                    subscripts: Vec::new(),
                    refmod: None,
                    span: start.merge(sp),
                });
            }
        }
        let name = self.parse_qualified_name()?;
        let mut subscripts = Vec::new();
        let mut refmod = None;
        let mut end_span = if !self.preceded_by_separator() && self.peek().kind == TokenKind::LParen
        {
            self.parse_data_ref_parens(&mut subscripts, &mut refmod)?
        } else {
            name.span
        };

        if refmod.is_none()
            && !self.preceded_by_separator()
            && self.peek().kind == TokenKind::LParen
        {
            let rm = self.parse_explicit_refmod()?;
            end_span = rm.span;
            refmod = Some(rm);
        }

        Ok(DataRef {
            modifier,
            name,
            subscripts,
            refmod,
            span: start.merge(end_span),
        })
    }

    /// Parses the first `(...)` group after a data-name (subscripts, `ALL`, or `(offset:length)`).
    ///
    /// # Arguments
    ///
    /// * `subscripts` - Output accumulator for parsed subscript items.
    /// * `refmod` - Output slot populated when the parentheses encode `(offset:length)`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_data_ref_parens(
        &mut self,
        subscripts: &mut Vec<SubscriptItem>,
        refmod: &mut Option<RefModSpec>,
    ) -> Result<SourceSpan> {
        let paren_start = self.current_span();
        self.enter_paren();
        if self.at_word("ALL") {
            let all_sp = self.current_span();
            self.advance();
            subscripts.push(SubscriptItem::AllWildcard(all_sp));
            while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                if self.at_word("ALL") {
                    let sp = self.current_span();
                    self.advance();
                    subscripts.push(SubscriptItem::AllWildcard(sp));
                } else {
                    match self.parse_expr() {
                        Ok(e) => subscripts.push(SubscriptItem::Expr(e)),
                        Err(err) => {
                            self.paren_depth = self.paren_depth.saturating_sub(1);
                            return Err(err);
                        }
                    }
                }
            }
            Ok(self.exit_paren())
        } else if self.peek().kind == TokenKind::RParen {
            self.emit_syntax_error(paren_start, "empty subscript `()` is not permitted");
            Ok(self.exit_paren())
        } else {
            let saved_sub = self.in_subscript_parens;
            self.in_subscript_parens += 1;
            let first_expr = match self.parse_expr() {
                Ok(e) => e,
                Err(err) => {
                    self.in_subscript_parens = saved_sub;
                    self.paren_depth = self.paren_depth.saturating_sub(1);
                    return Err(err);
                }
            };
            if self.peek().kind == TokenKind::Colon {
                self.in_subscript_parens = saved_sub;
                self.advance();
                let length =
                    if self.peek().kind != TokenKind::RParen && !self.at_period() && !self.at_eof()
                    {
                        match self.parse_expr() {
                            Ok(e) => Some(Box::new(e)),
                            Err(err) => {
                                self.paren_depth = self.paren_depth.saturating_sub(1);
                                return Err(err);
                            }
                        }
                    } else {
                        None
                    };
                let end_sp = self.exit_paren();
                *refmod = Some(RefModSpec {
                    offset: Box::new(first_expr),
                    length,
                    span: paren_start.merge(end_sp),
                });
                Ok(end_sp)
            } else {
                subscripts.push(SubscriptItem::Expr(first_expr));
                while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                    if self.consume_word("ALL") {
                        subscripts.push(SubscriptItem::AllWildcard(self.current_span()));
                    } else {
                        match self.parse_expr() {
                            Ok(e) => subscripts.push(SubscriptItem::Expr(e)),
                            Err(err) => {
                                self.in_subscript_parens = saved_sub;
                                self.paren_depth = self.paren_depth.saturating_sub(1);
                                return Err(err);
                            }
                        }
                    }
                }
                self.in_subscript_parens = saved_sub;
                Ok(self.exit_paren())
            }
        }
    }

    /// Parses a trailing `(offset : [length])` reference modification slice.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_explicit_refmod(&mut self) -> Result<RefModSpec> {
        let start = self.current_span();
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReferenceModification,
            "reference modification",
            start,
        );
        self.enter_paren();
        let offset = match self.parse_expr() {
            Ok(e) => e,
            Err(err) => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
                return Err(err);
            }
        };
        if self.peek().kind == TokenKind::Colon {
            self.advance();
        } else {
            self.emit_syntax_error(
                self.current_span(),
                "expected `:` in reference modification `(offset : [length])`",
            );
        }
        let length = if self.peek().kind != TokenKind::RParen && !self.at_period() && !self.at_eof()
        {
            match self.parse_expr() {
                Ok(e) => Some(Box::new(e)),
                Err(err) => {
                    self.paren_depth = self.paren_depth.saturating_sub(1);
                    return Err(err);
                }
            }
        } else {
            None
        };
        let end = self.exit_paren();
        Ok(RefModSpec {
            offset: Box::new(offset),
            length,
            span: start.merge(end),
        })
    }

    /// Consumes `)` if present or emits a syntax error.
    pub(crate) fn consume_rparen(&mut self) -> SourceSpan {
        let sp = self.current_span();
        if self.peek().kind == TokenKind::RParen {
            self.advance();
        } else {
            self.emit_syntax_error(sp, "expected closing `)`");
        }
        sp
    }

    /// Parses an arithmetic/string/intrinsic COBOL [`Expr`] using Pratt operator precedence.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_expr(&mut self) -> Result<Expr> {
        self.parse_expr_bp(0)
    }

    /// Pratt expression loop with minimum binding power `min_bp`.
    ///
    /// # Arguments
    ///
    /// * `min_bp` - Minimum infix binding power.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_expr_bp(&mut self, min_bp: u8) -> Result<Expr> {
        self.tick()?;
        self.enter_depth()?;
        let res = self.parse_expr_bp_inner(min_bp);
        self.exit_depth();
        res
    }

    /// Inner Pratt expression loop called inside [`Self::parse_expr_bp`]'s recursion guard.
    ///
    /// # Arguments
    ///
    /// * `min_bp` - Minimum infix binding power.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_expr_bp_inner(&mut self, min_bp: u8) -> Result<Expr> {
        let mut lhs = self.parse_prefix_expr()?;

        loop {
            self.skip_separators();
            if self.in_fn_arg_list > 0 && self.preceded_by_separator() {
                break;
            }
            if self.peek().kind == TokenKind::DoubleColon {
                self.advance();
                let (method, m_span) = self
                    .eat_any_word_or_string_sym()
                    .unwrap_or((lhs_dummy_sym(self)?, self.current_span()));
                let mut args = Vec::new();
                let end_sp = if self.peek().kind == TokenKind::LParen {
                    self.enter_paren();
                    while !self.at_eof()
                        && !self.at_period()
                        && self.peek().kind != TokenKind::RParen
                    {
                        match self.parse_single_call_arg(PassingMode::ByReference) {
                            Ok(arg) => args.push(arg),
                            Err(err) => {
                                self.paren_depth = self.paren_depth.saturating_sub(1);
                                return Err(err);
                            }
                        }
                    }
                    self.exit_paren()
                } else {
                    m_span
                };
                let span = lhs.span().merge(end_sp);
                lhs = Expr::InlineInvoke {
                    receiver: Box::new(lhs),
                    method,
                    args,
                    span,
                };
                continue;
            }

            if let Some((op, l_bp, r_bp)) = self.peek_infix_op() {
                if l_bp < min_bp {
                    break;
                }
                let op_span = self.current_span();
                self.advance();
                self.skip_separators();
                if self.at_eof()
                    || self.at_period()
                    || self.peek().kind == TokenKind::RParen
                    || self.current_word().is_some_and(|w| w.starts_with("END-"))
                {
                    self.emit_syntax_error(op_span, "missing right-hand operand after operator");
                    break;
                }
                let rhs = self.parse_expr_bp(r_bp)?;
                let span = lhs.span().merge(rhs.span());
                lhs = Expr::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                    span,
                };
                continue;
            }

            if 3 >= min_bp
                && let Some(shift_op) = self.peek_bit_shift_word()
            {
                self.advance();
                let rhs = self.parse_expr_bp(4)?;
                lhs = Self::build_bit_shift_expr(shift_op, lhs, rhs);
                continue;
            }

            // Handle Tight-signed numeric tokens immediately following an operand (`Y +1` / `Y -1`),
            // except at the top level of `data-name(...)` subscripts where `+10 +10` / `IN1 +3` are separate subscripts.
            if self.in_subscript_parens == 0
                && 4 >= min_bp
                && let Some(rhs) = self.try_eat_tight_signed_literal()
            {
                let span = lhs.span().merge(rhs.span());
                lhs = Expr::Binary {
                    op: BinaryOp::Add,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                    span,
                };
                continue;
            }

            break;
        }

        Ok(lhs)
    }

    /// Parses a prefix/primary [`Expr`] (`+e`, `-e`, `(e)`, `FUNCTION f(...)`, literal, or `DataRef`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_prefix_expr(&mut self) -> Result<Expr> {
        self.skip_separators();
        let start = self.current_span();
        match self.peek().kind.clone() {
            TokenKind::Plus => self.parse_unary_sign_expr(UnaryOp::Plus, start),
            TokenKind::Minus => self.parse_unary_sign_expr(UnaryOp::Minus, start),
            TokenKind::LParen => {
                let saved_fn_arg = self.in_fn_arg_list;
                self.in_fn_arg_list = 0;
                self.enter_paren();
                let inner = match self.parse_expr() {
                    Ok(e) => e,
                    Err(err) => {
                        self.in_fn_arg_list = saved_fn_arg;
                        self.paren_depth = self.paren_depth.saturating_sub(1);
                        return Err(err);
                    }
                };
                while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                    if let Err(err) = self.parse_expr() {
                        self.in_fn_arg_list = saved_fn_arg;
                        self.paren_depth = self.paren_depth.saturating_sub(1);
                        return Err(err);
                    }
                }
                self.in_fn_arg_list = saved_fn_arg;
                let _ignored = self.exit_paren();
                Ok(inner)
            }
            TokenKind::StringLit { bytes, prefix } => {
                Ok(self.parse_string_lit_expr(bytes, prefix, start))
            }
            TokenKind::IntegerLit(sym) => {
                self.advance();
                Ok(Expr::Literal {
                    atom: ValueAtom::Integer(sym),
                    span: start,
                })
            }
            TokenKind::DecimalLit {
                digits,
                scale,
                sign,
            } => {
                self.advance();
                Ok(Expr::Literal {
                    atom: ValueAtom::Decimal {
                        digits,
                        scale,
                        sign,
                    },
                    span: start,
                })
            }
            TokenKind::FloatLit(sym) => {
                self.advance();
                Ok(Expr::Literal {
                    atom: ValueAtom::Float(sym),
                    span: start,
                })
            }
            TokenKind::Word { sym, .. } => self.parse_word_expr(sym, start),
            _ => {
                self.emit_syntax_error(start, "expected expression");
                let dummy = self.interner.intern("0")?;
                let stop_for_rparen = self.paren_depth > 0 && self.peek().kind == TokenKind::RParen;
                if !self.at_eof() && !self.at_period() && !stop_for_rparen {
                    self.advance();
                }
                Ok(Expr::Literal {
                    atom: ValueAtom::Integer(dummy),
                    span: start,
                })
            }
        }
    }

    /// Parses a unary `+expr` or `-expr` prefix expression.
    ///
    /// # Arguments
    ///
    /// * `op` - Unary `+` or `-` operator.
    /// * `start` - Span of the unary sign token.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_unary_sign_expr(&mut self, op: UnaryOp, start: SourceSpan) -> Result<Expr> {
        self.advance();
        if self.at_missing_unary_operand() {
            return self.recover_missing_unary_operand(op, start);
        }
        if op != UnaryOp::BitNot && self.peek_starts_with_sign() {
            self.emit_syntax_error(start, "consecutive unary signs require parentheses");
        }
        let operand = self.parse_expr_bp(16)?;
        let span = start.merge(operand.span());
        Ok(Expr::Unary {
            op,
            operand: Box::new(operand),
            span,
        })
    }

    /// Parses a string literal expression including any `'-` continuation segments.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Initial decoded byte payload of the opening string token.
    /// * `prefix` - String literal prefix kind (`None`, `X`, `N`, `Z`, `NX`, etc.).
    /// * `start` - Opening source span of the string literal.
    pub(super) fn parse_string_lit_expr(
        &mut self,
        mut bytes: Vec<u8>,
        prefix: StringPrefix,
        start: SourceSpan,
    ) -> Expr {
        self.advance();
        while self.peek().kind == TokenKind::Minus {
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
        Expr::Literal {
            atom: ValueAtom::String { bytes, prefix },
            span: start,
        }
    }

    /// Parses an expression starting with a `Word` token (`FUNCTION`, `ALL`, figurative constant, bare UDF/intrinsic, or `DataRef`).
    ///
    /// # Arguments
    ///
    /// * `sym` - Interned symbol ID of the word.
    /// * `start` - Opening span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_word_expr(
        &mut self,
        sym: coblang_common::SymbolId,
        start: SourceSpan,
    ) -> Result<Expr> {
        let w = if self.declared_data_names.contains(&sym) {
            self.sym_str(sym)
        } else {
            self.kw_str(sym)
        };
        if w == "FUNCTION" && !self.declared_data_names.contains(&sym) {
            return self.parse_explicit_function_call(start);
        }
        if w == "B-NOT" && !self.declared_data_names.contains(&sym) {
            return self.parse_unary_sign_expr(UnaryOp::BitNot, start);
        }
        if w == "ALL" {
            let atom = self.parse_all_figurative_atom();
            return Ok(Expr::Literal {
                atom,
                span: start.merge(self.current_span()),
            });
        }
        if let Some(fig) = match_figurative_word(w) {
            self.advance();
            return Ok(Expr::Literal {
                atom: ValueAtom::Figurative(fig),
                span: start,
            });
        }
        if !self.declared_data_names.contains(&sym)
            && matches!(w, "LENGTH" | "BYTE-LENGTH" | "SIZE")
            && self.starts_length_of_expr(w)
        {
            return self.parse_length_of_expr(w == "BYTE-LENGTH", start);
        }
        if self.is_active_bare_function(sym)
            && !self.peek_word_at(1, "IN")
            && !self.peek_word_at(1, "OF")
        {
            return self.parse_bare_function_call(sym, start);
        }
        Ok(Expr::Data(self.parse_data_ref()?))
    }

    /// Returns `true` when the current `LENGTH` / `BYTE-LENGTH` / `SIZE` word introduces a length-of expression.
    ///
    /// # Arguments
    ///
    /// * `kw` - Uppercase keyword (`"LENGTH"`, `"BYTE-LENGTH"`, or `"SIZE"`).
    #[must_use]
    pub(super) fn starts_length_of_expr(&self, kw: &str) -> bool {
        if self.peek_word_at(1, "OF") {
            return true;
        }
        if kw == "SIZE" {
            return false;
        }
        match self.peek_non_sep_at(1).map(|t| &t.kind) {
            Some(TokenKind::StringLit { .. }) => true,
            Some(TokenKind::Word {
                sym: next_sym,
                role,
                ..
            }) => {
                self.declared_data_names.contains(next_sym)
                    || *role == crate::token::WordRole::ContextSoftWord
            }
            _ => false,
        }
    }

    /// Parses `LENGTH [OF] {literal | data-ref}` / `BYTE-LENGTH [OF] ...` / `SIZE OF ...`.
    ///
    /// # Arguments
    ///
    /// * `is_byte_len` - `true` for `BYTE-LENGTH`, `false` for `LENGTH` / `SIZE`.
    /// * `start` - Opening span of the `LENGTH` / `BYTE-LENGTH` / `SIZE` keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_length_of_expr(
        &mut self,
        is_byte_len: bool,
        start: SourceSpan,
    ) -> Result<Expr> {
        self.advance();
        let _ignored = self.consume_word("OF");
        if let TokenKind::StringLit { bytes, prefix } = &self.peek().kind {
            let lit_span = self.current_span();
            let byte_count = bytes.len();
            let unit_len = if !is_byte_len
                && matches!(
                    prefix,
                    StringPrefix::NationalN | StringPrefix::NationalHexNX
                ) {
                byte_count / 2
            } else {
                byte_count
            };
            self.advance();
            let sz_sym = self.interner.intern(&unit_len.to_string())?;
            return Ok(Expr::Literal {
                atom: ValueAtom::Integer(sz_sym),
                span: start.merge(lit_span),
            });
        }
        let mut dref = self.parse_data_ref()?;
        dref.modifier = DataRefModifier::LengthOf;
        dref.span = start.merge(dref.span);
        Ok(Expr::Data(dref))
    }

    /// Returns `true` when `sym` is an imported bare UDF/intrinsic not shadowed by a `DATA DIVISION` entry.
    ///
    /// # Arguments
    ///
    /// * `sym` - Candidate word symbol.
    #[must_use]
    pub(in super::super::super) fn is_active_bare_function(
        &self,
        sym: coblang_common::SymbolId,
    ) -> bool {
        if self.declared_data_names.contains(&sym) {
            return false;
        }
        if self.bare_functions.contains(&sym) {
            return true;
        }
        let w = self.sym_str(sym);
        (self.bare_all_intrinsics == crate::parser::BareAllIntrinsics::Enabled
            || self.dialect.is_bare_intrinsic_imported(w))
            && is_known_intrinsic_name(w)
            && self.dialect.is_intrinsic_enabled(w)
    }

    /// Parses a bare `REPOSITORY` / `-fintrinsics=` function invocation (`name [(args...)] [(off:len)]`).
    ///
    /// # Arguments
    ///
    /// * `name` - Resolved function symbol.
    /// * `start` - Opening span of `name`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_bare_function_call(
        &mut self,
        name: coblang_common::SymbolId,
        start: SourceSpan,
    ) -> Result<Expr> {
        self.advance();
        self.finish_function_call_tail(name, FunctionCallSyntax::BareRepository, start, start)
    }

    /// Parses `FUNCTION name [( [arg ...] )] [(off:len)]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Span of the `FUNCTION` keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_explicit_function_call(&mut self, start: SourceSpan) -> Result<Expr> {
        self.advance();
        let (name, end_span, _) = if let Some(triple) = self.eat_word() {
            triple
        } else {
            self.emit_syntax_error(start, "expected function name after `FUNCTION`");
            (
                self.interner.intern("__MISSING_FN")?,
                start,
                coblang_pp::MarginZone::AreaB,
            )
        };
        self.finish_function_call_tail(name, FunctionCallSyntax::ExplicitKeyword, start, end_span)
    }

    /// Parses optional `(args...)` and optional `(off:len)` suffix for a function call.
    ///
    /// # Arguments
    ///
    /// * `name` - Function symbol.
    /// * `syntax` - `ExplicitKeyword` vs `BareRepository`.
    /// * `start` - Opening span of the call expression.
    /// * `name_end` - Ending span of the function identifier.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn finish_function_call_tail(
        &mut self,
        name: coblang_common::SymbolId,
        syntax: FunctionCallSyntax,
        start: SourceSpan,
        mut name_end: SourceSpan,
    ) -> Result<Expr> {
        let mut args = Vec::new();
        if !self.preceded_by_separator()
            && self.peek().kind == TokenKind::LParen
            && !self.lparen_has_top_level_colon()
        {
            self.enter_paren();
            self.in_fn_arg_list = self.in_fn_arg_list.saturating_add(1);
            while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                if self.sym_str(name).eq_ignore_ascii_case("FIND-STRING")
                    && self.at_word_pair("START", "AFTER")
                {
                    self.advance();
                }
                if self.at_word("ALL") {
                    let sp = self.current_span();
                    self.advance();
                    args.push(SubscriptItem::AllWildcard(sp));
                } else {
                    match self.parse_expr() {
                        Ok(e) => args.push(SubscriptItem::Expr(e)),
                        Err(err) => {
                            self.in_fn_arg_list = self.in_fn_arg_list.saturating_sub(1);
                            self.paren_depth = self.paren_depth.saturating_sub(1);
                            return Err(err);
                        }
                    }
                }
            }
            self.in_fn_arg_list = self.in_fn_arg_list.saturating_sub(1);
            name_end = self.exit_paren();
        }
        let refmod = if !self.preceded_by_separator() && self.peek().kind == TokenKind::LParen {
            let rm = self.parse_explicit_refmod()?;
            name_end = rm.span;
            Some(rm)
        } else {
            None
        };
        Ok(Expr::FunctionCall {
            name,
            syntax,
            args,
            refmod,
            span: start.merge(name_end),
        })
    }
}
