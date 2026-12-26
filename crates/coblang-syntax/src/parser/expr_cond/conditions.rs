//! Cohesive `conditions` submodule for `expr_cond`.

use super::BitShiftWordOp;
use crate::ast::data_div::ValueAtom;
use crate::ast::proc_div::{
    AbbrevRhs, BinaryOp, ClassCheckKind, Expr, NegationMode, RelOp, SignCheckKind, UnaryOp,
};
use crate::parser::Parser;
use crate::token::{StringPrefix, TokenKind};
use coblang_common::{Result, SourceSpan};

impl Parser<'_> {
    /// Returns `true` when unary `+` or `-` has no valid numeric operand at the cursor.
    #[must_use]
    pub(super) fn at_missing_unary_operand(&self) -> bool {
        self.at_eof()
            || self.at_period()
            || self.peek().kind == TokenKind::RParen
            || matches!(
                self.current_word(),
                Some(
                    "CONTINUE"
                        | "THEN"
                        | "ELSE"
                        | "WHEN"
                        | "DISPLAY"
                        | "MOVE"
                        | "STOP"
                        | "GOBACK"
                        | "EXIT"
                )
            )
            || self.current_word().is_some_and(|w| w.starts_with("END-"))
    }

    /// Emits `invalid expression` for a dangling unary `+` or `-` without consuming the next statement.
    ///
    /// # Arguments
    ///
    /// * `op` - Unary `+` or `-` operator.
    /// * `start` - Span of the unary sign token.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn recover_missing_unary_operand(
        &mut self,
        op: UnaryOp,
        start: SourceSpan,
    ) -> Result<Expr> {
        let diag_sp = self.current_span();
        self.emit_syntax_error(diag_sp, "invalid expression");
        let zero_sym = self.interner.intern("0")?;
        Ok(Expr::Unary {
            op,
            operand: Box::new(Expr::Literal {
                atom: ValueAtom::Integer(zero_sym),
                span: start,
            }),
            span: start,
        })
    }

    /// Parses one abbreviated right-hand atom (`[NOT] [rel_op] expr`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_abbrev_atom(&mut self) -> Result<AbbrevRhs> {
        let start = self.current_span();
        let _ignored = self.consume_word("IS");
        let raw_not = self.consume_word("NOT");
        let raw_op = self.try_eat_rel_op_without_not();
        let (negated, op) = match (raw_not, raw_op) {
            (true, Some(explicit_op)) => (NegationMode::Positive, Some(negate_rel_op(explicit_op))),
            (true, None) => (NegationMode::Negated, None),
            (false, other) => (NegationMode::Positive, other),
        };
        let object = self.parse_expr()?;
        let span = start.merge(object.span());
        Ok(AbbrevRhs::Leaf {
            negated,
            op,
            object,
            span,
        })
    }

    /// Looks ahead past `AND`/`OR` to determine whether the following clause is an abbreviated relation.
    #[must_use]
    pub(super) fn next_after_logic_is_abbreviated(&self) -> bool {
        let mut idx = self.pos + 1;
        while self
            .tokens
            .get(idx)
            .is_some_and(|t| matches!(t.kind, TokenKind::Comma | TokenKind::Semicolon))
        {
            idx += 1;
        }
        if self.word_at_raw(idx) == Some("IS") {
            idx += 1;
        }
        if self.word_at_raw(idx) == Some("NOT") {
            idx += 1;
        }
        // Case 1: Explicit relational operator immediately after `AND`/`OR [NOT]` (`OR > D`, `AND NOT = E`).
        if self.starts_rel_op_at_raw(idx) {
            return true;
        }
        // If `(` follows `AND`/`OR [NOT]`, treat as full parenthesized condition unless followed by nothing relational.
        if self
            .tokens
            .get(idx)
            .is_some_and(|t| t.kind == TokenKind::LParen)
        {
            return false;
        }
        if matches!(self.word_at_raw(idx), Some("TRUE" | "FALSE")) {
            return false;
        }
        // Scan past one simple expression candidate and check if a full condition operator follows it!
        let Some(after_expr) = self.scan_past_expr_at_raw(idx) else {
            return false;
        };
        !self.starts_condition_predicate_at_raw(after_expr)
    }

    /// Scans past a primary/arithmetic expression starting at `start_idx` for lookahead only.
    ///
    /// # Arguments
    ///
    /// * `start_idx` - Starting token index.
    #[must_use]
    pub(super) fn scan_past_expr_at_raw(&self, start_idx: usize) -> Option<usize> {
        let tok = self
            .tokens
            .get(start_idx)
            .unwrap_or(&crate::parser::SENTINEL_EOF);
        if let TokenKind::Word { sym, .. } = tok.kind
            && is_condition_terminator(Some(self.sym_str(sym)))
        {
            return None;
        }
        let mut idx = start_idx;
        if matches!(tok.kind, TokenKind::Plus | TokenKind::Minus) {
            idx += 1;
        }
        let mut depth = 0_u32;
        let mut consumed = false;
        while let Some(t) = self.tokens.get(idx) {
            match t.kind {
                TokenKind::LParen => {
                    depth += 1;
                    consumed = true;
                    idx += 1;
                }
                TokenKind::RParen => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    idx += 1;
                }
                TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::StarStar
                | TokenKind::Ampersand
                | TokenKind::Colon
                | TokenKind::DoubleColon => {
                    if !consumed {
                        break;
                    }
                    idx += 1;
                }
                TokenKind::StringLit { .. }
                | TokenKind::IntegerLit(_)
                | TokenKind::DecimalLit { .. }
                | TokenKind::FloatLit(_) => {
                    consumed = true;
                    idx += 1;
                }
                TokenKind::Word { sym, .. } => {
                    let w = self.sym_str(sym);
                    if depth == 0
                        && consumed
                        && !matches!(w, "IN" | "OF")
                        && !matches!(
                            self.word_at_raw(idx.saturating_sub(1)),
                            Some("IN" | "OF" | "FUNCTION" | "ALL" | "LENGTH" | "ADDRESS")
                        )
                    {
                        break;
                    }
                    consumed = true;
                    idx += 1;
                }
                TokenKind::Comma | TokenKind::Semicolon => {
                    if depth == 0 {
                        break;
                    }
                    idx += 1;
                }
                _ => break,
            }
        }
        consumed.then_some(idx)
    }

    /// Checks whether `tokens[idx..]` begins a relational, `IS`, `NOT`, class, sign, or `OMITTED` predicate.
    ///
    /// # Arguments
    ///
    /// * `idx` - Token index immediately after a candidate subject expression.
    #[must_use]
    pub(super) fn starts_condition_predicate_at_raw(&self, idx: usize) -> bool {
        if self.starts_rel_op_at_raw(idx) {
            return true;
        }
        matches!(
            self.word_at_raw(idx),
            Some(
                "IS" | "NOT"
                    | "NUMERIC"
                    | "ALPHABETIC"
                    | "ALPHABETIC-LOWER"
                    | "ALPHABETIC-UPPER"
                    | "POSITIVE"
                    | "NEGATIVE"
                    | "ZERO"
                    | "ZEROS"
                    | "ZEROES"
                    | "OMITTED"
                    | "SPECIFIED"
            )
        )
    }

    /// Checks whether `tokens[idx]` starts a relational operator (`=`, `<`, `>`, `EQUAL`, `GREATER`, `LESS`).
    ///
    /// # Arguments
    ///
    /// * `idx` - Raw token index.
    #[must_use]
    pub(super) fn starts_rel_op_at_raw(&self, idx: usize) -> bool {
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
                matches!(w, "EQUAL" | "EQUALS" | "GREATER" | "LESS")
                    || (self.dialect.base_dialect.is_pre_cobol85()
                        && matches!(w, "EXCEEDS" | "UNEQUAL"))
            }
            _ => false,
        }
    }

    /// Returns the uppercase word at raw token index `idx`, if it is a `Word`.
    ///
    /// # Arguments
    ///
    /// * `idx` - Raw token index.
    #[must_use]
    pub(super) fn word_at_raw(&self, idx: usize) -> Option<&str> {
        let tok = self.tokens.get(idx)?;
        if let TokenKind::Word { sym, .. } = tok.kind {
            Some(self.sym_str(sym))
        } else {
            None
        }
    }

    /// Checks if the current `(` ... `)` group is a parenthesized `Condition` rather than an arithmetic `(expr)`.
    #[must_use]
    pub(super) fn paren_contains_condition_syntax(&self) -> bool {
        let mut idx = self.pos + 1;
        let mut depth = 1_u32;
        let mut has_cond_op = false;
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
                TokenKind::Eq
                | TokenKind::Ne
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge => {
                    if depth == 1 {
                        has_cond_op = true;
                    }
                }
                TokenKind::Word { sym, .. } => {
                    if depth == 1
                        && matches!(
                            self.sym_str(sym),
                            "AND"
                                | "XOR"
                                | "OR"
                                | "NOT"
                                | "IS"
                                | "EQUAL"
                                | "EQUALS"
                                | "GREATER"
                                | "LESS"
                                | "NUMERIC"
                                | "ALPHABETIC"
                                | "ALPHABETIC-LOWER"
                                | "ALPHABETIC-UPPER"
                                | "POSITIVE"
                                | "NEGATIVE"
                                | "OMITTED"
                                | "SPECIFIED"
                                | "TRUE"
                                | "FALSE"
                        )
                    {
                        has_cond_op = true;
                    }
                }
                TokenKind::Eof | TokenKind::Period => break,
                _ => {}
            }
            idx += 1;
        }
        if has_cond_op {
            return true;
        }
        // `(COND-88)` is a condition ONLY if nothing arithmetic or relational follows `)`.
        let next_after = self.tokens.get(idx);
        !next_after.is_some_and(|t| {
            matches!(
                t.kind,
                TokenKind::Plus
                    | TokenKind::Minus
                    | TokenKind::Star
                    | TokenKind::Slash
                    | TokenKind::StarStar
                    | TokenKind::Ampersand
                    | TokenKind::Eq
                    | TokenKind::Ne
                    | TokenKind::Lt
                    | TokenKind::Le
                    | TokenKind::Gt
                    | TokenKind::Ge
            )
        }) && !self.starts_condition_predicate_at_raw(idx)
    }

    /// Consumes `POSITIVE`, `NEGATIVE`, or `ZERO`/`ZEROS`/`ZEROES` if present.
    pub(super) fn try_eat_sign_keyword(&mut self) -> Option<SignCheckKind> {
        if self.consume_word("POSITIVE") {
            Some(SignCheckKind::Positive)
        } else if self.consume_word("NEGATIVE") {
            Some(SignCheckKind::Negative)
        } else if self.consume_word("ZERO")
            || self.consume_word("ZEROS")
            || self.consume_word("ZEROES")
        {
            Some(SignCheckKind::Zero)
        } else {
            None
        }
    }

    /// Checks if a binary arithmetic operator immediately follows (`IF X IS ZERO + 1` impossible, `IF X = ZERO + 1` handled).
    #[must_use]
    pub(super) fn looks_like_rel_op_continuation(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Plus | TokenKind::Minus | TokenKind::Star | TokenKind::Slash
        )
    }

    /// Consumes built-in character-class keywords (`NUMERIC`, `ALPHABETIC*`, `KANJI`).
    pub(super) fn try_eat_builtin_class_keyword(&mut self) -> Option<ClassCheckKind> {
        let sp = self.current_span();
        if self.consume_word("NUMERIC") {
            Some(ClassCheckKind::Numeric)
        } else if self.consume_word("ALPHABETIC-LOWER") {
            self.reject_in_pre_cobol85("ALPHABETIC-LOWER class condition", sp);
            Some(ClassCheckKind::AlphabeticLower)
        } else if self.consume_word("ALPHABETIC-UPPER") {
            self.reject_in_pre_cobol85("ALPHABETIC-UPPER class condition", sp);
            Some(ClassCheckKind::AlphabeticUpper)
        } else if self.consume_word("ALPHABETIC") {
            Some(ClassCheckKind::Alphabetic)
        } else if self.consume_word("KANJI") || self.consume_word("DBCS") {
            Some(ClassCheckKind::Kanji)
        } else {
            None
        }
    }

    /// Consumes a relational operator (`=`, `<>`, `<`, `<=`, `>`, `>=`, `EQUAL [TO]`, `GREATER [THAN] [OR EQUAL [TO]]`, `LESS [THAN] [OR EQUAL [TO]]`).
    pub(crate) fn try_eat_rel_op_without_not(&mut self) -> Option<RelOp> {
        self.skip_separators();
        match self.peek().kind {
            TokenKind::Eq => {
                self.advance();
                return Some(RelOp::Eq);
            }
            TokenKind::Ne => {
                self.advance();
                return Some(RelOp::Ne);
            }
            TokenKind::Lt => {
                self.advance();
                return Some(RelOp::Lt);
            }
            TokenKind::Le => {
                self.advance();
                return Some(RelOp::Le);
            }
            TokenKind::Gt => {
                self.advance();
                return Some(RelOp::Gt);
            }
            TokenKind::Ge => {
                self.advance();
                return Some(RelOp::Ge);
            }
            _ => {}
        }

        if self.consume_word("EQUAL") || self.consume_word("EQUALS") {
            let _ignored = self.consume_word("TO");
            Some(RelOp::Eq)
        } else if self.dialect.base_dialect.is_pre_cobol85() && self.consume_word("EXCEEDS") {
            Some(RelOp::Gt)
        } else if self.dialect.base_dialect.is_pre_cobol85() && self.consume_word("UNEQUAL") {
            let _ignored = self.consume_word("TO");
            Some(RelOp::Ne)
        } else if self.consume_word("GREATER") {
            let _ignored = self.consume_word("THAN");
            if self.consume_word("OR") {
                let _ignored = self.consume_any_word(&["EQUAL", "EQUALS"]);
                let _ignored = self.consume_word("TO");
                Some(RelOp::Ge)
            } else {
                Some(RelOp::Gt)
            }
        } else if self.consume_word("LESS") {
            let _ignored = self.consume_word("THAN");
            if self.consume_word("OR") {
                let _ignored = self.consume_any_word(&["EQUAL", "EQUALS"]);
                let _ignored = self.consume_word("TO");
                Some(RelOp::Le)
            } else {
                Some(RelOp::Lt)
            }
        } else {
            None
        }
    }
}

/// Fallback interned symbol when a method name is missing after `::`.
///
/// # Arguments
///
/// * `parser` - Active parser.
///
/// # Errors
///
/// Propagates parser step/recursion budget and symbol interning errors.
pub(super) fn lhs_dummy_sym(parser: &mut Parser<'_>) -> Result<coblang_common::SymbolId> {
    parser.interner.intern("__MISSING_METHOD")
}

/// Flips the [`NegationMode`] of the leftmost [`AbbrevRhs::Leaf`] in `rhs` so a leading
/// logical `NOT` before an unparenthesized relation binds tighter than abbreviated `AND`/`OR`.
///
/// # Arguments
///
/// * `rhs` - Abbreviated relation right-hand tree to negate on its initial leaf.
pub(super) fn flip_leftmost_abbrev_leaf(rhs: &mut AbbrevRhs) {
    match rhs {
        AbbrevRhs::Leaf { negated, .. } => {
            *negated = match *negated {
                NegationMode::Positive => NegationMode::Negated,
                NegationMode::Negated => NegationMode::Positive,
            };
        }
        AbbrevRhs::Binary { lhs, .. } => flip_leftmost_abbrev_leaf(lhs),
    }
}

/// Negates a [`RelOp`] under `NOT <rel_op>`.
///
/// # Arguments
///
/// * `op` - Unnegated relational operator.
#[must_use]
pub(super) const fn negate_rel_op(op: RelOp) -> RelOp {
    match op {
        RelOp::Eq => RelOp::Ne,
        RelOp::Ne => RelOp::Eq,
        RelOp::Lt => RelOp::Ge,
        RelOp::Ge => RelOp::Lt,
        RelOp::Gt => RelOp::Le,
        RelOp::Le => RelOp::Gt,
    }
}

impl Parser<'_> {
    /// Inspects the current token for an infix vendor bit-shift operator keyword.
    #[must_use]
    pub(super) fn peek_bit_shift_word(&self) -> Option<BitShiftWordOp> {
        match self.current_word()? {
            "B-LEFT" | "B-SHIFT-L" => Some(BitShiftWordOp::Left),
            "B-RIGHT" | "B-SHIFT-R" => Some(BitShiftWordOp::Right),
            "B-SHIFT-LC" => Some(BitShiftWordOp::RotateLeft),
            "B-SHIFT-RC" => Some(BitShiftWordOp::RotateRight),
            _ => None,
        }
    }

    /// Synthesizes a bitwise shift or circular rotate [`Expr::Binary`] for `lhs <shift_op> rhs`.
    ///
    /// # Arguments
    ///
    /// * `shift_op` - Parsed [`BitShiftWordOp`].
    /// * `lhs` - Left-hand integer operand.
    /// * `rhs` - Right-hand bit count operand.
    #[must_use]
    pub(super) fn build_bit_shift_expr(shift_op: BitShiftWordOp, lhs: Expr, rhs: Expr) -> Expr {
        let span = lhs.span().merge(rhs.span());
        let op = match shift_op {
            BitShiftWordOp::Left => BinaryOp::BitShiftLeft,
            BitShiftWordOp::Right => BinaryOp::BitShiftRight,
            BitShiftWordOp::RotateLeft => BinaryOp::BitRotateLeft,
            BitShiftWordOp::RotateRight => BinaryOp::BitRotateRight,
        };
        Expr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
            span,
        }
    }
}

/// Checks whether `w` terminates a COBOL condition.
///
/// # Arguments
///
/// * `w` - Candidate uppercase word.
#[must_use]
pub(super) fn is_condition_terminator(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "THEN"
                | "ELSE"
                | "END-IF"
                | "END-PERFORM"
                | "END-EVALUATE"
                | "END-SEARCH"
                | "WHEN"
                | "ALSO"
                | "MOVE"
                | "DISPLAY"
                | "COMPUTE"
                | "ADD"
                | "SUBTRACT"
                | "MULTIPLY"
                | "DIVIDE"
                | "PERFORM"
                | "GO"
                | "GOBACK"
                | "STOP"
                | "EXIT"
                | "SET"
                | "CALL"
                | "CONTINUE"
                | "NEXT"
        )
    )
}

/// Returns `true` when `name` is a known ISO 2023 or `GnuCOBOL` intrinsic function name.
///
/// # Arguments
///
/// * `name` - Canonical uppercase identifier.
#[must_use]
pub(super) fn is_known_intrinsic_name(name: &str) -> bool {
    is_known_intrinsic_a_to_l(name) || is_known_intrinsic_m_to_z(name)
}

/// Checks ISO/dialect intrinsic names beginning with `A`..`L`.
///
/// # Arguments
///
/// * `name` - Canonical uppercase identifier.
#[must_use]
pub(super) fn is_known_intrinsic_a_to_l(name: &str) -> bool {
    matches!(
        name,
        "ABS"
            | "ACOS"
            | "ANNUITY"
            | "ASIN"
            | "ATAN"
            | "BASECONVERT"
            | "BIT-OF"
            | "BIT-TO-CHAR"
            | "BOOLEAN-OF-INTEGER"
            | "BYTE-LENGTH"
            | "CHAR"
            | "CHAR-NATIONAL"
            | "COMBINED-DATETIME"
            | "CONCAT"
            | "CONCATENATE"
            | "CONTENT-LENGTH"
            | "CONTENT-OF"
            | "CONVERT"
            | "COS"
            | "CURRENCY-SYMBOL"
            | "CURRENT-DATE"
            | "DATE-OF-INTEGER"
            | "DATE-TO-YYYYMMDD"
            | "DAY-OF-INTEGER"
            | "DAY-TO-YYYYDDD"
            | "DISPLAY-OF"
            | "E"
            | "EXCEPTION-FILE"
            | "EXCEPTION-FILE-N"
            | "EXCEPTION-LOCATION"
            | "EXCEPTION-LOCATION-N"
            | "EXCEPTION-STATEMENT"
            | "EXCEPTION-STATUS"
            | "EXP"
            | "EXP10"
            | "FACTORIAL"
            | "FIND-STRING"
            | "FORMATTED-CURRENT-DATE"
            | "FORMATTED-DATE"
            | "FORMATTED-DATETIME"
            | "FORMATTED-TIME"
            | "FRACTION-PART"
            | "HEX-OF"
            | "HEX-TO-CHAR"
            | "HIGHEST-ALGEBRAIC"
            | "INTEGER"
            | "INTEGER-OF-BOOLEAN"
            | "INTEGER-OF-DATE"
            | "INTEGER-OF-DAY"
            | "INTEGER-OF-FORMATTED-DATE"
            | "INTEGER-PART"
            | "LENGTH"
            | "LENGTH-AN"
            | "LOCALE-COMPARE"
            | "LOCALE-DATE"
            | "LOCALE-TIME"
            | "LOCALE-TIME-FROM-SECONDS"
            | "LOG"
            | "LOG10"
            | "LOWER-CASE"
            | "LOWEST-ALGEBRAIC"
    )
}

/// Checks ISO/dialect intrinsic names beginning with `M`..`Z`.
///
/// # Arguments
///
/// * `name` - Canonical uppercase identifier.
#[must_use]
pub(super) fn is_known_intrinsic_m_to_z(name: &str) -> bool {
    matches!(
        name,
        "MAX"
            | "MEAN"
            | "MEDIAN"
            | "MIDRANGE"
            | "MIN"
            | "MOD"
            | "MODULE-CALLER-ID"
            | "MODULE-DATE"
            | "MODULE-FORMATTED-DATE"
            | "MODULE-ID"
            | "MODULE-NAME"
            | "MODULE-PATH"
            | "MODULE-SOURCE"
            | "MODULE-TIME"
            | "MONETARY-DECIMAL-POINT"
            | "MONETARY-THOUSANDS-SEPARATOR"
            | "NATIONAL-OF"
            | "NUMERIC-DECIMAL-POINT"
            | "NUMERIC-THOUSANDS-SEPARATOR"
            | "NUMVAL"
            | "NUMVAL-C"
            | "NUMVAL-F"
            | "ORD"
            | "ORD-MAX"
            | "ORD-MIN"
            | "PI"
            | "PRESENT-VALUE"
            | "RANDOM"
            | "RANGE"
            | "REM"
            | "REVERSE"
            | "SECONDS-FROM-FORMATTED-TIME"
            | "SECONDS-PAST-MIDNIGHT"
            | "SIGN"
            | "SIN"
            | "SMALLEST-ALGEBRAIC"
            | "SQRT"
            | "STANDARD-COMPARE"
            | "STANDARD-DEVIATION"
            | "STORED-CHAR-LENGTH"
            | "SUBSTITUTE"
            | "SUBSTITUTE-CASE"
            | "SUM"
            | "TAN"
            | "TEST-DATE-YYYYMMDD"
            | "TEST-DAY-YYYYDDD"
            | "TEST-FORMATTED-DATETIME"
            | "TEST-NUMVAL"
            | "TEST-NUMVAL-C"
            | "TEST-NUMVAL-F"
            | "TRIM"
            | "ULENGTH"
            | "UPOS"
            | "UPPER-CASE"
            | "USUBSTR"
            | "USUPPLEMENTARY"
            | "UUID4"
            | "UVALID"
            | "UWIDTH"
            | "VARIANCE"
            | "WHEN-COMPILED"
            | "YEAR-TO-YYYY"
    )
}

/// Returns `true` when the trailing leaf of `rhs` omits an explicit relational operator (`op.is_none()`).
///
/// # Arguments
///
/// * `rhs` - Abbreviated relation right-hand subtree.
#[must_use]
pub(super) fn abbrev_has_omitted_op(rhs: &AbbrevRhs) -> bool {
    match rhs {
        AbbrevRhs::Leaf { op, .. } => op.is_none(),
        AbbrevRhs::Binary { rhs: inner, .. } => abbrev_has_omitted_op(inner),
    }
}

/// Returns `true` when `expr` syntactically forms an ISO-2002 boolean bit-string expression
/// (`B"..."` / `BX"..."` literal, `B-NOT`, or `B-AND` / `B-OR` / `B-XOR`).
///
/// # Arguments
///
/// * `expr` - Candidate AST [`Expr`].
#[must_use]
pub(super) const fn is_boolean_bit_ast_expr(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Literal {
            atom: ValueAtom::String {
                prefix: StringPrefix::BitB | StringPrefix::BitHexBX,
                ..
            },
            ..
        } | Expr::Unary {
            op: UnaryOp::BitNot,
            ..
        } | Expr::Binary {
            op: BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor,
            ..
        }
    )
}
