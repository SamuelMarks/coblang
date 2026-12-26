//! Cohesive `literals` submodule for `lexer`.

use super::scanner_core::{
    emit_feature_disposition, is_word_start_byte, match_operator_at, scan_cobol_word_end,
    scan_signed_numeric_end, scan_unsigned_numeric_end, should_exit_id_comment,
    should_exit_note_paragraph, slice_span,
};
use super::{IdentDivisionState, Lexer, ProcNoteState};
use crate::token::{DecimalCommaMode, LexerMode, Token, TokenKind};
use coblang_common::{Dialect, Result, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_pp::{MarginZone, PpToken, PpTokenKind, SpacingHint};

/// Lexes a preprocessed [`PpToken`] slice into a `TokenKind::Eof`-terminated [`Token`] vector.
///
/// # Arguments
///
/// * `pp_tokens` - Preprocessed token stream from `coblang-pp`.
/// * `eof_span` - Sentinel [`SourceSpan`] attached to the trailing `TokenKind::Eof`.
/// * `dialect` - Active [`DialectConfig`] governing reserved words and literal limits.
/// * `interner` - Mutable [`SymbolInterner`] for interning words, literals, and `PICTURE` strings.
/// * `sink` - Mutable [`DiagnosticSink`] receiving lexical warnings and errors.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning exceeds capacity.
pub fn lex_tokens(
    pp_tokens: &[PpToken],
    eof_span: SourceSpan,
    dialect: &DialectConfig,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<Vec<Token>> {
    let mut lexer = Lexer {
        pp_tokens,
        cursor: 0,
        mode: LexerMode::Normal,
        decimal_mode: DecimalCommaMode::PeriodIsDecimal,
        ident_state: IdentDivisionState::Active,
        proc_note_state: ProcNoteState::OutsideProcedure,
        prev_word: None,
        dialect,
        interner,
        sink,
    };
    lexer.run(eof_span)
}

impl Lexer<'_> {
    /// Drives the main scanner loop until all `pp_tokens` are consumed.
    ///
    /// # Arguments
    ///
    /// * `eof_span` - Sentinel [`SourceSpan`] for the final `TokenKind::Eof` token.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors from [`SymbolInterner`].
    pub(super) fn run(&mut self, eof_span: SourceSpan) -> Result<Vec<Token>> {
        let mut out = Vec::with_capacity(self.pp_tokens.len() + 1);
        while let Some(pp) = self.pp_tokens.get(self.cursor).cloned() {
            match self.mode {
                LexerMode::IdCommentParagraph => {
                    if should_exit_id_comment(&pp) {
                        self.mode = LexerMode::Normal;
                    } else {
                        self.cursor += 1;
                    }
                }
                LexerMode::NoteSentence => {
                    if pp.kind == PpTokenKind::Period {
                        self.mode = LexerMode::Normal;
                    } else {
                        self.cursor += 1;
                    }
                }
                LexerMode::NoteParagraph => {
                    if should_exit_note_paragraph(&pp, self.pp_tokens.get(self.cursor + 1)) {
                        self.mode = LexerMode::Normal;
                    } else {
                        self.cursor += 1;
                    }
                }
                LexerMode::Picture => {
                    self.lex_picture_step(&pp, &mut out)?;
                }
                LexerMode::Normal => {
                    self.lex_normal_step(&pp, &mut out)?;
                }
            }
        }
        if self.mode == LexerMode::Picture {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(eof_span),
                String::from("missing PICTURE character-string before end of file"),
            ));
        }
        out.push(Token::new(TokenKind::Eof, eof_span));
        Ok(out)
    }

    /// Scans one step in [`LexerMode::Picture`], handling optional `IS` and assembling `PictureString`.
    ///
    /// # Arguments
    ///
    /// * `first` - Current [`PpToken`] at `self.cursor`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning `IS` or the `PICTURE` string.
    pub(super) fn lex_picture_step(&mut self, first: &PpToken, out: &mut Vec<Token>) -> Result<()> {
        if first.kind == PpTokenKind::SeparatorPunct && matches!(first.text.as_str(), "," | ";") {
            self.cursor += 1;
            return Ok(());
        }
        if first.kind == PpTokenKind::Word && first.text.eq_ignore_ascii_case("IS") {
            let tok = self.make_word_token(&first.text, first.zone, first.span)?;
            out.push(tok);
            self.cursor += 1;
            return Ok(());
        }
        if first.kind == PpTokenKind::Period {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(first.span),
                String::from("missing PICTURE character-string before `.`"),
            ));
            self.mode = LexerMode::Normal;
            return Ok(());
        }

        let mut pic_buf = first.text.clone();
        let start_span = first.span;
        let mut last_span = first.span;
        self.cursor += 1;

        while let Some(next) = self.pp_tokens.get(self.cursor) {
            if next.spacing != SpacingHint::Tight {
                break;
            }
            if next.kind == PpTokenKind::Period {
                let keep_dot = self
                    .pp_tokens
                    .get(self.cursor + 1)
                    .is_some_and(|after| after.spacing == SpacingHint::Tight);
                if !keep_dot {
                    break;
                }
            }
            if next.kind == PpTokenKind::SeparatorPunct {
                let keep_sep = self.pp_tokens.get(self.cursor + 1).is_some_and(|after| {
                    after.spacing == SpacingHint::Tight
                        && (after.kind != PpTokenKind::Period || next.text == ",")
                });
                if !keep_sep {
                    break;
                }
            }
            pic_buf.push_str(&next.text);
            last_span = next.span;
            self.cursor += 1;
        }

        for b in pic_buf.bytes() {
            if b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r') {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(start_span),
                    format!("invalid PICTURE character '\\x{b:02x}'"),
                ));
            }
        }
        let sym = self.interner.intern(&pic_buf)?;
        out.push(Token {
            kind: TokenKind::PictureString(sym),
            span: start_span.merge(last_span),
        });
        self.mode = LexerMode::Normal;
        Ok(())
    }

    /// Scans one [`PpToken`] (and any fused Tight neighbors) in [`LexerMode::Normal`].
    ///
    /// # Arguments
    ///
    /// * `pp` - Current [`PpToken`] at `self.cursor`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning decoded literals or words.
    pub(super) fn lex_normal_step(&mut self, pp: &PpToken, out: &mut Vec<Token>) -> Result<()> {
        let span = pp.span;
        match pp.kind {
            PpTokenKind::LParen => {
                out.push(Token {
                    kind: TokenKind::LParen,
                    span,
                });
                self.cursor += 1;
            }
            PpTokenKind::RParen => {
                out.push(Token {
                    kind: TokenKind::RParen,
                    span,
                });
                self.cursor += 1;
            }
            PpTokenKind::Period => {
                if self.proc_note_state != ProcNoteState::OutsideProcedure {
                    self.proc_note_state = if self.preceding_tokens_form_paragraph_header() {
                        ProcNoteState::AfterParagraphHeader
                    } else {
                        ProcNoteState::InProcedureBody
                    };
                }
                self.prev_word = None;
                out.push(Token {
                    kind: TokenKind::Period,
                    span,
                });
                self.cursor += 1;
            }
            PpTokenKind::Colon => {
                if let Some(next) = self.pp_tokens.get(self.cursor + 1)
                    && next.kind == PpTokenKind::Colon
                    && next.spacing == SpacingHint::Tight
                {
                    out.push(Token {
                        kind: TokenKind::DoubleColon,
                        span: span.merge(next.span),
                    });
                    self.cursor += 2;
                } else {
                    out.push(Token {
                        kind: TokenKind::Colon,
                        span,
                    });
                    self.cursor += 1;
                }
            }
            PpTokenKind::SeparatorPunct => {
                self.lex_separator_punct(pp, out)?;
            }
            PpTokenKind::PseudoDelimiter => {
                let msg = String::from("invalid expression: unfinished expression");
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0002Lexical,
                    Some(span),
                    msg,
                ));
                out.push(Token {
                    kind: TokenKind::Eq,
                    span,
                });
                self.cursor += 1;
            }
            PpTokenKind::StringLiteral => {
                self.prev_word = None;
                if self
                    .dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::EbcdicSymbolicCharacters)
                    == Some(&FeatureDisposition::Ok)
                    && matches!(pp.text.as_bytes().first(), Some(b'"' | b'\''))
                    && self.pp_tokens.get(self.cursor + 1).is_some_and(|nxt| {
                        nxt.spacing == SpacingHint::Tight && nxt.kind == PpTokenKind::Word
                    })
                {
                    let tok = self.lex_gcos_ebcdic_literal(&pp.text, span);
                    out.push(tok);
                    return Ok(());
                }
                self.cursor += 1;
                let tok = self.decode_string_literal(&pp.text, span)?;
                out.push(tok);
            }
            PpTokenKind::Word => {
                self.lex_word_or_operators(pp, out)?;
            }
        }
        Ok(())
    }

    /// Scans `,` or `;` separator punctuation, fusing leading `,digits` under `DECIMAL-POINT IS COMMA`.
    ///
    /// # Arguments
    ///
    /// * `pp` - Current `PpTokenKind::SeparatorPunct` token at `self.cursor`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when fusing a comma-radix numeric literal.
    pub(super) fn lex_separator_punct(&mut self, pp: &PpToken, out: &mut Vec<Token>) -> Result<()> {
        let span = pp.span;
        if pp.text == ","
            && self.decimal_mode == DecimalCommaMode::CommaIsDecimal
            && let Some(right) = self.pp_tokens.get(self.cursor + 1).cloned()
            && right.kind == PpTokenKind::Word
            && right.spacing == SpacingHint::Tight
            && right
                .text
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_digit() || b == b'+' || b == b'-')
        {
            self.cursor += 2;
            return self.emit_comma_fused_tokens("", span, &right, out);
        }
        let kind = if pp.text == "," {
            TokenKind::Comma
        } else {
            TokenKind::Semicolon
        };
        out.push(Token { kind, span });
        self.cursor += 1;
        Ok(())
    }

    /// Scans a `PpTokenKind::Word` (handling `CommaIsDecimal` fusion, operators, literals, and mode switches).
    ///
    /// # Arguments
    ///
    /// * `pp` - Current `PpTokenKind::Word` token at `self.cursor`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning words or numeric literals.
    pub(super) fn lex_word_or_operators(
        &mut self,
        pp: &PpToken,
        out: &mut Vec<Token>,
    ) -> Result<()> {
        if self.decimal_mode == DecimalCommaMode::CommaIsDecimal
            && self.try_lex_comma_fused(pp, out)?
        {
            return Ok(());
        }

        self.cursor += 1;
        self.update_state_on_raw_word(&pp.text, pp.zone, pp.spacing, pp.span, out)
    }

    /// Updates division/comment/picture/decimal state or splits embedded operators inside `raw_text`.
    ///
    /// # Arguments
    ///
    /// * `raw_text` - Raw `PpTokenKind::Word` text.
    /// * `area` - Margin zone of the `PpToken`.
    /// * `spacing` - Preceding spacing hint.
    /// * `base_span` - Span of `raw_text`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning sub-tokens.
    pub(super) fn update_state_on_raw_word(
        &mut self,
        raw_text: &str,
        area: MarginZone,
        spacing: SpacingHint,
        base_span: SourceSpan,
        out: &mut Vec<Token>,
    ) -> Result<()> {
        if raw_text.starts_with('%') && raw_text.len() > 1 {
            out.push(self.lex_octal_literal(raw_text, base_span));
            return Ok(());
        }

        if self.scan_word_segments(raw_text, area, spacing, base_span, out)? {
            self.inspect_emitted_keyword(raw_text, area, spacing, base_span, out);
        }
        Ok(())
    }

    /// Checks a newly emitted single `Word` token for mode transitions (`PIC`, `DECIMAL-POINT`, `AUTHOR.`, divisions).
    ///
    /// # Arguments
    ///
    /// * `word` - Raw word text.
    /// * `area` - Margin zone of `word`.
    /// * `spacing` - Preceding spacing hint of `word`.
    /// * `span` - Source span of `word`.
    /// * `out` - Output token accumulator (used to emit trailing `.` on comment paragraphs).
    pub(super) fn inspect_emitted_keyword(
        &mut self,
        word: &str,
        area: MarginZone,
        spacing: SpacingHint,
        span: SourceSpan,
        out: &mut Vec<Token>,
    ) {
        let upper = word.to_ascii_uppercase();
        let was_after_para = self.proc_note_state == ProcNoteState::AfterParagraphHeader;
        if self.proc_note_state == ProcNoteState::AfterParagraphHeader {
            self.proc_note_state = ProcNoteState::InProcedureBody;
        }
        match upper.as_str() {
            "IDENTIFICATION" | "ID" => {
                self.ident_state = IdentDivisionState::Active;
                self.proc_note_state = ProcNoteState::OutsideProcedure;
            }
            "ENVIRONMENT" | "DATA" => {
                if self.next_word_eq("DIVISION") {
                    self.ident_state = IdentDivisionState::Exited;
                    self.proc_note_state = ProcNoteState::OutsideProcedure;
                }
            }
            "PROCEDURE" => {
                if self.next_word_eq("DIVISION") {
                    self.ident_state = IdentDivisionState::Exited;
                    self.proc_note_state = ProcNoteState::InProcedureBody;
                }
            }
            "END" => {
                if self.next_word_is_unit_kind() {
                    self.ident_state = IdentDivisionState::Active;
                    self.proc_note_state = ProcNoteState::OutsideProcedure;
                    self.decimal_mode = DecimalCommaMode::PeriodIsDecimal;
                }
            }
            "NOTE" => {
                if self.proc_note_state != ProcNoteState::OutsideProcedure
                    && self.is_note_commentary_mode_enabled()
                {
                    self.mode = if was_after_para {
                        LexerMode::NoteParagraph
                    } else {
                        LexerMode::NoteSentence
                    };
                }
            }
            "DECIMAL-POINT" => {
                if self.matches_decimal_point_is_comma() {
                    self.decimal_mode = DecimalCommaMode::CommaIsDecimal;
                }
            }
            "PIC" | "PICTURE" => {
                if !self.next_word_eq("SYMBOL") {
                    self.mode = LexerMode::Picture;
                }
            }
            "AUTHOR" | "INSTALLATION" | "DATE-WRITTEN" | "DATE-COMPILED" | "SECURITY"
            | "REMARKS" => {
                let at_header = area == MarginZone::AreaA || spacing == SpacingHint::Newline;
                if self.ident_state == IdentDivisionState::Active && at_header {
                    let mut probe_idx = self.cursor;
                    while self
                        .pp_tokens
                        .get(probe_idx)
                        .is_some_and(|t| t.kind == PpTokenKind::SeparatorPunct)
                    {
                        probe_idx += 1;
                    }
                    if let Some(dot) = self.pp_tokens.get(probe_idx)
                        && dot.kind == PpTokenKind::Period
                    {
                        let diag_span = if area == MarginZone::FreeFlow {
                            out.iter()
                                .rev()
                                .nth(1)
                                .map_or(span, |prev_tok| prev_tok.span)
                        } else {
                            span
                        };
                        let dot_span = dot.span;
                        self.cursor = probe_idx + 1;
                        out.push(Token {
                            kind: TokenKind::Period,
                            span: dot_span,
                        });
                        self.diagnose_comment_paragraph(&upper, diag_span);
                        self.mode = LexerMode::IdCommentParagraph;
                    }
                }
            }
            _ => {}
        }
    }

    /// Emits dialect-appropriate obsolete warning or unconformable error on `AUTHOR.`..`REMARKS.`.
    ///
    /// # Arguments
    ///
    /// * `name` - Uppercase paragraph header name.
    /// * `span` - Source span of the paragraph header.
    pub(super) fn diagnose_comment_paragraph(&mut self, name: &str, span: SourceSpan) {
        let mut disp = if name == "REMARKS"
            && matches!(
                self.dialect.base_dialect,
                Dialect::Cobol74
                    | Dialect::Cobol85
                    | Dialect::Cobol2002
                    | Dialect::Cobol2014
                    | Dialect::Cobol2023
            )
            && !self.dialect.is_gcobol_flavor()
            && !self.dialect.is_cobc_flavor()
        {
            FeatureDisposition::Unconformable
        } else {
            self.dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::CommentParagraphs)
                .or_else(|| {
                    self.dialect
                        .feature_rules
                        .get(&coblang_diag::FeatureRuleKey::AuthorParagraph)
                })
                .copied()
                .unwrap_or_else(|| match self.dialect.base_dialect {
                    Dialect::Cobol85
                    | Dialect::Default
                    | Dialect::Gnu
                    | Dialect::Ibm
                    | Dialect::MicroFocus
                    | Dialect::Acu
                    | Dialect::XOpen => FeatureDisposition::Obsolete,
                    Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023 => {
                        if self.dialect.is_gcobol_flavor() {
                            FeatureDisposition::Ok
                        } else {
                            FeatureDisposition::Unconformable
                        }
                    }
                    Dialect::Cobol60
                    | Dialect::Cobol61
                    | Dialect::Cobol61Extended
                    | Dialect::Cobol65
                    | Dialect::Cobol68
                    | Dialect::Cobol74
                    | Dialect::Bs2000 => FeatureDisposition::Ok,
                })
        };
        if disp == FeatureDisposition::Unconformable
            && self.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed
        {
            disp = FeatureDisposition::Warning;
        }
        if disp == FeatureDisposition::Obsolete
            && matches!(self.dialect.base_dialect, Dialect::Gnu | Dialect::Default)
        {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                format!("{name} is obsolete in GnuCOBOL"),
            ));
        } else {
            emit_feature_disposition(
                self.sink,
                disp,
                span,
                &format!("`{name}` paragraph in IDENTIFICATION DIVISION"),
            );
        }
    }

    /// Checks whether the next `PpToken` is a `Word` matching `expected` case-insensitively.
    ///
    /// # Arguments
    ///
    /// * `expected` - Uppercase word to compare against.
    #[must_use]
    pub(super) fn next_word_eq(&self, expected: &str) -> bool {
        self.pp_tokens
            .get(self.cursor)
            .is_some_and(|t| t.kind == PpTokenKind::Word && t.text.eq_ignore_ascii_case(expected))
    }

    /// Checks whether the next `PpToken` starts `END PROGRAM|FUNCTION|CLASS|INTERFACE`.
    #[must_use]
    pub(super) fn next_word_is_unit_kind(&self) -> bool {
        self.pp_tokens.get(self.cursor).is_some_and(|t| {
            t.kind == PpTokenKind::Word
                && (t.text.eq_ignore_ascii_case("PROGRAM")
                    || t.text.eq_ignore_ascii_case("FUNCTION")
                    || t.text.eq_ignore_ascii_case("CLASS")
                    || t.text.eq_ignore_ascii_case("INTERFACE"))
        })
    }

    /// Returns `true` when CODASYL `NOTE` commentary lexing is enabled in `self.dialect`.
    #[must_use]
    pub(super) fn is_note_commentary_mode_enabled(&self) -> bool {
        self.dialect.reserved_words.contains("NOTE")
            && self
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::NoteStatement)
                .copied()
                .is_some_and(|d| {
                    !matches!(
                        d,
                        FeatureDisposition::Ignore | FeatureDisposition::Unconformable
                    )
                })
    }

    /// Checks whether the token immediately preceding `self.pp_tokens[self.cursor]` (a `.`)
    /// forms a `PROCEDURE DIVISION` paragraph header (`<name> .`).
    #[must_use]
    pub(super) fn preceding_tokens_form_paragraph_header(&self) -> bool {
        let is_valid_prev1 = self
            .cursor
            .checked_sub(1)
            .and_then(|i| self.pp_tokens.get(i))
            .is_some_and(|prev1| {
                prev1.kind == PpTokenKind::Word
                    && (prev1.zone == MarginZone::AreaA || prev1.spacing == SpacingHint::Newline)
                    && !prev1.text.eq_ignore_ascii_case("DIVISION")
                    && !prev1.text.eq_ignore_ascii_case("SECTION")
                    && !prev1.text.eq_ignore_ascii_case("DECLARATIVES")
            });
        if !is_valid_prev1 {
            return false;
        }
        let prev2 = self
            .cursor
            .checked_sub(2)
            .and_then(|i| self.pp_tokens.get(i));
        prev2.is_none_or(|p2| p2.kind == PpTokenKind::Period)
    }

    /// Checks whether upcoming tokens form `[IS] COMMA` right after `DECIMAL-POINT`.
    #[must_use]
    pub(super) fn matches_decimal_point_is_comma(&self) -> bool {
        let Some(first) = self.pp_tokens.get(self.cursor) else {
            return false;
        };
        if first.kind != PpTokenKind::Word {
            return false;
        }
        if first.text.eq_ignore_ascii_case("COMMA") {
            return true;
        }
        first.text.eq_ignore_ascii_case("IS")
            && self.pp_tokens.get(self.cursor + 1).is_some_and(|second| {
                second.kind == PpTokenKind::Word && second.text.eq_ignore_ascii_case("COMMA")
            })
    }

    /// Attempts to fuse `<int>,<frac>` or `+,<frac>` when `DECIMAL-POINT IS COMMA` is active.
    ///
    /// # Arguments
    ///
    /// * `left` - Current `PpTokenKind::Word` token at `self.cursor`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when emitting the fused numeric token.
    pub(super) fn try_lex_comma_fused(
        &mut self,
        left: &PpToken,
        out: &mut Vec<Token>,
    ) -> Result<bool> {
        let (Some(mid), Some(right)) = (
            self.pp_tokens.get(self.cursor + 1).cloned(),
            self.pp_tokens.get(self.cursor + 2).cloned(),
        ) else {
            return Ok(false);
        };
        if mid.kind != PpTokenKind::SeparatorPunct
            || mid.text != ","
            || mid.spacing != SpacingHint::Tight
            || right.kind != PpTokenKind::Word
            || right.spacing != SpacingHint::Tight
        {
            return Ok(false);
        }
        let left_clean = left
            .text
            .strip_prefix('+')
            .or_else(|| left.text.strip_prefix('-'))
            .unwrap_or(&left.text);
        let left_is_sign_only = left.text == "+" || left.text == "-";
        if (!left_is_sign_only && !left_clean.bytes().all(|b| b.is_ascii_digit()))
            || !right
                .text
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_digit() || b == b'+' || b == b'-')
        {
            return Ok(false);
        }
        self.cursor += 3;
        self.emit_comma_fused_tokens(&left.text, left.span, &right, out)?;
        Ok(true)
    }

    /// Emits tokens for a comma-radix numeric segment `<left_text>,<right>` (and any chained `,more` or trailing word).
    ///
    /// # Arguments
    ///
    /// * `left_text` - Optional integer/sign prefix before `,`.
    /// * `left_span` - Span of `left_text` or leading `,`.
    /// * `right` - Token immediately following `,`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning the resulting numeric segments.
    pub(super) fn emit_comma_fused_tokens(
        &mut self,
        left_text: &str,
        left_span: SourceSpan,
        right: &PpToken,
        out: &mut Vec<Token>,
    ) -> Result<()> {
        let mut combined = format!("{left_text}.{}", right.text);
        let mut merged_span = left_span.merge(right.span);
        while combined.contains(['E', 'e'])
            && let (Some(c_tok), Some(r_tok)) = (
                self.pp_tokens.get(self.cursor).cloned(),
                self.pp_tokens.get(self.cursor + 1).cloned(),
            )
        {
            if c_tok.kind == PpTokenKind::SeparatorPunct
                && c_tok.text == ","
                && c_tok.spacing == SpacingHint::Tight
                && r_tok.kind == PpTokenKind::Word
                && r_tok.spacing == SpacingHint::Tight
                && r_tok
                    .text
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_digit())
            {
                combined.push('.');
                combined.push_str(&r_tok.text);
                merged_span = merged_span.merge(r_tok.span);
                self.cursor += 2;
            } else {
                break;
            }
        }
        self.scan_word_segments(
            &combined,
            MarginZone::AreaB,
            SpacingHint::Space,
            merged_span,
            out,
        )?;
        Ok(())
    }

    /// Splits `raw` into operators, numeric literals, and COBOL words.
    ///
    /// Tokenizes a `PpTokenKind::Word` text segment into one or more lexical tokens.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw word slice from `PpTokenKind::Word`.
    /// * `area` - Margin zone for the first sub-token on the slice.
    /// * `spacing` - Spacing hint preceding `raw`.
    /// * `base_span` - Enclosing [`SourceSpan`] of `raw`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning words, literals, or `PICTURE` strings.
    pub(super) fn scan_word_segments(
        &mut self,
        raw: &str,
        area: MarginZone,
        spacing: SpacingHint,
        base_span: SourceSpan,
        out: &mut Vec<Token>,
    ) -> Result<bool> {
        let start_out_len = out.len();
        let mut word_count = 0_usize;
        let bytes = raw.as_bytes();
        let mut idx = 0;
        while let Some(&b) = bytes.get(idx) {
            let sub_area = if idx == 0 { area } else { MarginZone::AreaB };
            let sub_spacing = if idx == 0 {
                spacing
            } else {
                SpacingHint::Tight
            };
            if let Some((op_kind, op_len)) = match_operator_at(bytes, idx, b) {
                if (b == b'+' || b == b'-')
                    && let Some(num_end) = scan_signed_numeric_end(bytes, idx)
                {
                    let seg = raw.get(idx..num_end).unwrap_or("");
                    let span = slice_span(base_span, idx, num_end - idx);
                    let tok = self.classify_numeric_segment(seg, sub_area, sub_spacing, span)?;
                    out.push(tok);
                    idx = num_end;
                    continue;
                }
                self.prev_word = None;
                out.push(Token {
                    kind: op_kind,
                    span: slice_span(base_span, idx, op_len),
                });
                idx += op_len;
                continue;
            }

            if (b == b'.' || b.is_ascii_digit())
                && let Some(num_end) = scan_unsigned_numeric_end(bytes, idx)
            {
                let seg = raw.get(idx..num_end).unwrap_or("");
                let span = slice_span(base_span, idx, num_end - idx);
                let tok = self.classify_numeric_segment(seg, sub_area, sub_spacing, span)?;
                out.push(tok);
                idx = num_end;
                continue;
            }

            if b == b'.' {
                self.prev_word = None;
                out.push(Token {
                    kind: TokenKind::Period,
                    span: slice_span(base_span, idx, 1),
                });
                idx += 1;
                continue;
            }

            if let Some(next_idx) =
                self.try_scan_directive_or_radix(raw, idx, b, sub_area, base_span, out)?
            {
                idx = next_idx;
                continue;
            }

            if is_word_start_byte(b) {
                let end = scan_cobol_word_end(bytes, idx);
                let seg = raw.get(idx..end).unwrap_or("");
                let span = slice_span(base_span, idx, end - idx);
                if seg.ends_with('-') {
                    self.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0002Lexical,
                        Some(span),
                        format!("identifier `{seg}` cannot end with a hyphen"),
                    ));
                }
                let tok = self.make_word_token(seg, sub_area, span)?;
                out.push(tok);
                word_count += 1;
                if (seg.eq_ignore_ascii_case("PIC") || seg.eq_ignore_ascii_case("PICTURE"))
                    && end < raw.len()
                {
                    let (pic_buf, pic_span) =
                        self.collect_attached_picture_text(raw, end, base_span);
                    let psym = self.interner.intern(&pic_buf)?;
                    out.push(Token {
                        kind: TokenKind::PictureString(psym),
                        span: pic_span,
                    });
                    return Ok(false);
                }
                idx = end;
                continue;
            }

            idx = self.skip_invalid_word_byte(raw, idx, b, base_span);
        }
        Ok(out.len() == start_out_len + 1 && word_count == 1)
    }
}
