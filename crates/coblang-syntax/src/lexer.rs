//! Context-sensitive COBOL lexical analyzer over preprocessed [`coblang_pp::PpToken`] streams.

use coblang_common::{ByteLength, ByteOffset, Dialect, Result, ScaleFactor, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_pp::{MarginZone, PpToken, PpTokenKind, SpacingHint};

use crate::token::{
    DecimalCommaMode, LexerMode, LiteralSign, StringPrefix, Token, TokenKind, WordRole,
};

/// Double-quote character (`0x22`).
const DQ: char = '\u{0022}';

/// Tracks whether scanning is currently within `IDENTIFICATION DIVISION` header paragraphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdentDivisionState {
    /// Inside `IDENTIFICATION DIVISION` (comment-entry paragraphs like `AUTHOR.` may appear).
    Active,
    /// Inside `ENVIRONMENT`, `DATA`, or `PROCEDURE` division.
    Exited,
}

/// Tracks whether scanning is currently within `PROCEDURE DIVISION` and at the opening of a paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcNoteState {
    /// Outside `PROCEDURE DIVISION`.
    OutsideProcedure,
    /// Inside `PROCEDURE DIVISION`, not immediately after a paragraph header period.
    InProcedureBody,
    /// Immediately after `<paragraph-name> .` (a leading `NOTE` skips the entire paragraph).
    AfterParagraphHeader,
}

/// Classifies syntactic context of an unsigned all-digit token (`00001.` vs `PERFORM 00001` vs literal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumericLabelKind {
    /// Ordinary numeric literal subject to `max_pic_digits`.
    NotLabel,
    /// Level-number or `PERFORM`/`GO TO`/`ALTER` procedure target reference.
    ReferenceOrLevel,
    /// Paragraph or `SECTION` header definition carrying its diagnostic span.
    HeaderDefinition(SourceSpan),
}

/// Stateful context-sensitive COBOL lexer converting [`PpToken`]s into typed [`Token`]s.
#[derive(Debug)]
pub struct Lexer<'a> {
    /// Input preprocessed token slice.
    pp_tokens: &'a [PpToken],
    /// Current read cursor into `pp_tokens`.
    cursor: usize,
    /// Active scanner mode (`Normal`, `Picture`, or `IdCommentParagraph`).
    mode: LexerMode,
    /// Active decimal-point character convention (`PeriodIsDecimal` vs `CommaIsDecimal`).
    decimal_mode: DecimalCommaMode,
    /// Tracks whether `IDENTIFICATION DIVISION` comment paragraphs are active.
    ident_state: IdentDivisionState,
    /// Tracks `PROCEDURE DIVISION` paragraph headers for CODASYL `NOTE` commentary scanning.
    proc_note_state: ProcNoteState,
    /// Uppercase spelling of the most recently emitted `Word` token (for procedure label disambiguation).
    prev_word: Option<String>,
    /// Active dialect configuration profile.
    dialect: &'a DialectConfig,
    /// Shared identifier/symbol interner.
    interner: &'a mut SymbolInterner,
    /// Compiler diagnostic sink.
    sink: &'a mut DiagnosticSink,
}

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
    fn run(&mut self, eof_span: SourceSpan) -> Result<Vec<Token>> {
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
    fn lex_picture_step(&mut self, first: &PpToken, out: &mut Vec<Token>) -> Result<()> {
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
    fn lex_normal_step(&mut self, pp: &PpToken, out: &mut Vec<Token>) -> Result<()> {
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
    fn lex_separator_punct(&mut self, pp: &PpToken, out: &mut Vec<Token>) -> Result<()> {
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
    fn lex_word_or_operators(&mut self, pp: &PpToken, out: &mut Vec<Token>) -> Result<()> {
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
    fn update_state_on_raw_word(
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
    fn inspect_emitted_keyword(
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
    fn diagnose_comment_paragraph(&mut self, name: &str, span: SourceSpan) {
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
    fn next_word_eq(&self, expected: &str) -> bool {
        self.pp_tokens
            .get(self.cursor)
            .is_some_and(|t| t.kind == PpTokenKind::Word && t.text.eq_ignore_ascii_case(expected))
    }

    /// Checks whether the next `PpToken` starts `END PROGRAM|FUNCTION|CLASS|INTERFACE`.
    #[must_use]
    fn next_word_is_unit_kind(&self) -> bool {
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
    fn is_note_commentary_mode_enabled(&self) -> bool {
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
    fn preceding_tokens_form_paragraph_header(&self) -> bool {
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
    fn matches_decimal_point_is_comma(&self) -> bool {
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
    fn try_lex_comma_fused(&mut self, left: &PpToken, out: &mut Vec<Token>) -> Result<bool> {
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
    fn emit_comma_fused_tokens(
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
    fn scan_word_segments(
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

    /// Collects the raw text and merged [`SourceSpan`] of a `PICTURE` string attached directly to `PIC`/`PICTURE`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Enclosing preprocessor word text.
    /// * `pic_start` - Byte offset within `raw` immediately following `PIC` or `PICTURE`.
    /// * `base_span` - Base [`SourceSpan`] of `raw`.
    fn collect_attached_picture_text(
        &mut self,
        raw: &str,
        pic_start: usize,
        base_span: SourceSpan,
    ) -> (String, SourceSpan) {
        let mut pic_buf = String::from(raw.get(pic_start..).unwrap_or(""));
        let start_pic_sp = slice_span(base_span, pic_start, raw.len() - pic_start);
        let mut last_pic_sp = start_pic_sp;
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
            pic_buf.push_str(&next.text);
            last_pic_sp = next.span;
            self.cursor += 1;
        }
        (pic_buf, start_pic_sp.merge(last_pic_sp))
    }

    /// Emits a lexical error for an invalid leading byte (`'_'`, `'|'`, or unexpected character) and returns the next byte offset.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw word slice from `PpTokenKind::Word`.
    /// * `idx` - Byte offset of `b` within `raw`.
    /// * `b` - Invalid byte encountered at `idx`.
    /// * `base_span` - Base [`SourceSpan`] of `raw`.
    fn skip_invalid_word_byte(
        &mut self,
        raw: &str,
        idx: usize,
        b: u8,
        base_span: SourceSpan,
    ) -> usize {
        let bytes = raw.as_bytes();
        if b == b'_' {
            let end = scan_cobol_word_end(bytes, idx);
            let span = slice_span(base_span, idx, end - idx);
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                String::from("invalid symbol '_' - skipping word"),
            ));
            return end;
        }
        if b == b'|' {
            let end = scan_cobol_word_end(bytes, idx + 1).max(idx + 1);
            let span = slice_span(base_span, idx, end - idx);
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                String::from("invalid symbol '|' - skipping word"),
            ));
            return end;
        }
        let ch_len = raw
            .get(idx..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        let bad = raw.get(idx..idx + ch_len).unwrap_or("?");
        let span = slice_span(base_span, idx, ch_len);
        self.sink.emit(Diagnostic::error(
            DiagnosticCode::E0002Lexical,
            Some(span),
            format!("invalid character `{bad}` in COBOL source"),
        ));
        idx + ch_len
    }

    /// Scans `@OPTIONS` or ACUCOBOL `B#`/`O#`/`X#`/`H#` radix prefixes at `idx`, returning the updated byte offset.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw word segment text.
    /// * `idx` - Current byte offset inside `raw`.
    /// * `b` - Leading byte at `raw[idx]`.
    /// * `sub_area` - Margin zone of the sub-token.
    /// * `base_span` - Base span of `raw`.
    /// * `out` - Output token accumulator.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning directive or radix tokens.
    fn try_scan_directive_or_radix(
        &mut self,
        raw: &str,
        idx: usize,
        b: u8,
        sub_area: MarginZone,
        base_span: SourceSpan,
        out: &mut Vec<Token>,
    ) -> Result<Option<usize>> {
        let bytes = raw.as_bytes();
        if b == b'@'
            && raw
                .get(idx..idx.saturating_add(8))
                .is_some_and(|s| s.eq_ignore_ascii_case("@OPTIONS"))
            && !bytes
                .get(idx + 8)
                .copied()
                .is_some_and(|next| is_word_start_byte(next) || next == b'-')
        {
            let seg = raw.get(idx..idx + 8).unwrap_or("@OPTIONS");
            let span = slice_span(base_span, idx, 8);
            let sym = self.interner.intern(seg)?;
            self.prev_word = None;
            out.push(Token {
                kind: TokenKind::Word {
                    sym,
                    area: sub_area,
                    role: WordRole::ContextSoftWord,
                },
                span,
            });
            return Ok(Some(idx + 8));
        }
        if matches!(b, b'B' | b'b' | b'O' | b'o' | b'X' | b'x' | b'H' | b'h')
            && bytes.get(idx + 1) == Some(&b'#')
        {
            let end = scan_cobol_word_end(bytes, idx + 2);
            let digits = raw.get(idx + 2..end).unwrap_or("");
            let span = slice_span(base_span, idx, end - idx);
            let tok = self.lex_acu_radix_literal(b, digits, span)?;
            out.push(tok);
            return Ok(Some(end));
        }
        Ok(None)
    }

    /// Classifies whether an unsigned all-digit token at `(area, spacing)` is a header definition, jump/level label, or numeric literal.
    ///
    /// # Arguments
    ///
    /// * `seg` - Candidate digit string.
    /// * `area` - Token margin zone.
    /// * `spacing` - Preceding spacing hint.
    /// * `span` - Source span of `seg`.
    #[must_use]
    fn classify_proc_label_context(
        &self,
        seg: &str,
        area: MarginZone,
        spacing: SpacingHint,
        span: SourceSpan,
    ) -> NumericLabelKind {
        let next_tok = self.pp_tokens.get(self.cursor);
        if (area == MarginZone::AreaA || spacing == SpacingHint::Newline)
            && let Some(nt) = next_tok
        {
            if nt.kind == PpTokenKind::Period {
                return NumericLabelKind::HeaderDefinition(span);
            }
            if nt.kind == PpTokenKind::Word && nt.text.eq_ignore_ascii_case("SECTION") {
                return NumericLabelKind::HeaderDefinition(nt.span);
            }
        }
        let at_level_number = spacing == SpacingHint::Newline
            && seg.len() <= 2
            && seg
                .parse::<u8>()
                .is_ok_and(|lv| (1..=49).contains(&lv) || matches!(lv, 66 | 77 | 78 | 88))
            && next_tok.is_some_and(|nt| matches!(nt.kind, PpTokenKind::Word));
        let after_jump_kw = matches!(
            self.prev_word.as_deref(),
            Some("PERFORM" | "THRU" | "THROUGH" | "GO" | "TO" | "SECTION" | "PROCEED" | "ALTER")
        ) && !next_tok.is_some_and(|nt| {
            nt.kind == PpTokenKind::Word && nt.text.eq_ignore_ascii_case("TIMES")
        });
        if at_level_number || after_jump_kw {
            NumericLabelKind::ReferenceOrLevel
        } else {
            NumericLabelKind::NotLabel
        }
    }

    /// Classifies a validated numeric candidate (`123`, `-45.67`, `1.5E+2`, `1.2.3`) and checks digit limits.
    ///
    /// # Arguments
    ///
    /// * `seg` - Candidate numeric substring (using `.` for radix point).
    /// * `area` - Token margin zone.
    /// * `spacing` - Preceding spacing hint.
    /// * `span` - Source span of `seg`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning numeric digits.
    fn classify_numeric_segment(
        &mut self,
        seg: &str,
        area: MarginZone,
        spacing: SpacingHint,
        span: SourceSpan,
    ) -> Result<Token> {
        let label_kind = self.classify_proc_label_context(seg, area, spacing, span);
        self.prev_word = None;
        let (sign, unsigned) = seg.strip_prefix('+').map_or_else(
            || {
                seg.strip_prefix('-')
                    .map_or((LiteralSign::Unsigned, seg), |rest| {
                        (LiteralSign::Negative, rest)
                    })
            },
            |rest| (LiteralSign::Positive, rest),
        );

        if let Some(exp_pos) = unsigned.find(['E', 'e']) {
            let mantissa = unsigned.get(..exp_pos).unwrap_or("");
            let exp_part = unsigned.get(exp_pos + 1..).unwrap_or("");
            let exp_digits = exp_part
                .strip_prefix('+')
                .or_else(|| exp_part.strip_prefix('-'))
                .unwrap_or(exp_part);
            let sig_digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
            let valid_mantissa = count_char(mantissa, '.') == 1
                && sig_digits.len() <= 36
                && mantissa.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            let exp_val_opt = exp_part.parse::<i32>().ok();
            let valid_exp = !exp_digits.is_empty()
                && exp_digits.len() <= 4
                && exp_digits.bytes().all(|b| b.is_ascii_digit())
                && exp_val_opt.is_some_and(|ev| (-6143..=6144).contains(&ev));
            let zero_sig_invalid = sig_digits.iter().all(|&b| b == b'0')
                && (exp_val_opt != Some(0) || exp_part.starts_with('-'));
            if !valid_mantissa || !valid_exp || zero_sig_invalid {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0002Lexical,
                    Some(span),
                    format!("malformed floating-point literal `{seg}`"),
                ));
            }
            let sym = self.interner.intern(seg)?;
            return Ok(Token {
                kind: TokenKind::FloatLit(sym),
                span,
            });
        }

        let dot_count = count_char(unsigned, '.');
        if dot_count == 0 {
            if sign == LiteralSign::Unsigned {
                match label_kind {
                    NumericLabelKind::HeaderDefinition(def_span) => {
                        self.check_word_length_only(unsigned, def_span);
                    }
                    NumericLabelKind::ReferenceOrLevel => {}
                    NumericLabelKind::NotLabel => {
                        self.check_numeric_digit_limit(unsigned.len(), seg, span);
                    }
                }
            } else {
                self.check_numeric_digit_limit(unsigned.len(), seg, span);
            }
            let sym = self.interner.intern(seg)?;
            return Ok(Token {
                kind: TokenKind::IntegerLit(sym),
                span,
            });
        }

        if dot_count > 1 || unsigned.ends_with('.') {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("malformed numeric literal `{seg}`"),
            ));
        }

        let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let clean_frac: String = frac_part
            .chars()
            .filter(char::is_ascii_digit)
            .collect::<String>();
        let mut all_digits = String::with_capacity(int_part.len() + clean_frac.len());
        all_digits.push_str(int_part);
        all_digits.push_str(&clean_frac);
        self.check_numeric_digit_limit(all_digits.len(), seg, span);

        let raw_scale = i16::try_from(clean_frac.len()).unwrap_or(38).min(38);
        let scale = ScaleFactor::try_new(raw_scale).unwrap_or(ScaleFactor::ZERO);
        let digits_sym = self.interner.intern(&all_digits)?;
        Ok(Token {
            kind: TokenKind::DecimalLit {
                digits: digits_sym,
                scale,
                sign,
            },
            span,
        })
    }

    /// Checks `word` length against `self.dialect.max_word_length` and the hard `63`-character ceiling.
    ///
    /// # Arguments
    ///
    /// * `word` - Candidate word or numeric procedure label.
    /// * `span` - Source span.
    fn check_word_length_only(&mut self, word: &str, span: SourceSpan) {
        if word.len() > 63 {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("word length exceeds maximum of 63 characters: '{word}'"),
            ));
            return;
        }
        let max_len = usize::from(self.dialect.max_word_length);
        if word.len() > max_len {
            let is_relaxed = self.dialect.explicit_relax_syntax
                == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
                || (self.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed
                    && !matches!(self.dialect.base_dialect, Dialect::Gnu | Dialect::Default));
            if is_relaxed {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(span),
                    format!("word length exceeds {max_len} characters: '{word}'"),
                ));
            } else {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0002Lexical,
                    Some(span),
                    format!("word length exceeds {max_len} characters: '{word}'"),
                ));
            }
        }
    }

    /// Validates numeric literal digit length against `self.dialect.max_pic_digits`.
    ///
    /// # Arguments
    ///
    /// * `digit_len` - Count of decimal digits in the literal.
    /// * `raw` - Original literal spelling for diagnostic messages.
    /// * `span` - Source span of the literal.
    fn check_numeric_digit_limit(&mut self, digit_len: usize, raw: &str, span: SourceSpan) {
        let max_digits = usize::from(self.dialect.max_pic_digits);
        if digit_len > max_digits {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("numeric literal `{raw}` has {digit_len} digits (maximum is {max_digits})"),
            ));
        }
    }

    /// Lexes an HP COBOL `%octal` literal (emitting dialect error unless `hp-octal-literals` is enabled).
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw `%...` token text.
    /// * `span` - Source span.
    fn lex_octal_literal(&mut self, raw: &str, span: SourceSpan) -> Token {
        self.prev_word = None;
        let oct = raw.get(1..).unwrap_or("");
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::HpOctalLiterals)
            .copied()
            .unwrap_or(FeatureDisposition::Unconformable);
        emit_feature_disposition(self.sink, disp, span, "HP COBOL octal literal");
        if disp == FeatureDisposition::Ok {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                String::from("handling of HP COBOL octal literals is unfinished"),
            ));
        }

        let mut value = 0_u128;
        let mut valid = oct.len() <= 22;
        for b in oct.bytes() {
            if (b'0'..=b'7').contains(&b) {
                value = value.saturating_mul(8).saturating_add(u128::from(b - b'0'));
            } else {
                valid = false;
            }
        }
        if !valid || value > u128::from(u64::MAX) {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("invalid octal literal `{raw}`"),
            ));
        }
        let [.., b8, b9, b10, b11, b12, b13, b14, b15] = value.to_be_bytes();
        let be = [b8, b9, b10, b11, b12, b13, b14, b15];
        let first_nz = be.iter().position(|&b| b != 0).unwrap_or(be.len() - 1);
        let bytes = be.get(first_nz..).unwrap_or(&[0]).to_vec();
        Token {
            kind: TokenKind::StringLit {
                bytes,
                prefix: StringPrefix::HpOctal,
            },
            span,
        }
    }

    /// Lexes an ACUCOBOL radix numeric literal (`B#...`, `O#...`, `X#...`, `H#...`).
    ///
    /// # Arguments
    ///
    /// * `prefix_byte` - Leading radix indicator (`B`, `O`, `X`, or `H`, case-insensitive).
    /// * `digits` - Characters following `#`.
    /// * `span` - Source span of the literal.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning the decoded integer value.
    fn lex_acu_radix_literal(
        &mut self,
        prefix_byte: u8,
        digits: &str,
        span: SourceSpan,
    ) -> Result<Token> {
        self.prev_word = None;
        let default_disp = if matches!(
            self.dialect.base_dialect,
            Dialect::Acu | Dialect::MicroFocus | Dialect::Gnu | Dialect::Default
        ) {
            FeatureDisposition::Ok
        } else {
            FeatureDisposition::Unconformable
        };
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::AcuLiterals)
            .or_else(|| {
                self.dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::AcucobolLiterals)
            })
            .copied()
            .unwrap_or(default_disp);
        emit_feature_disposition(self.sink, disp, span, "ACUCOBOL numeric literal");
        if matches!(
            disp,
            FeatureDisposition::Error | FeatureDisposition::Unconformable
        ) {
            let zero = self.interner.intern("0")?;
            return Ok(Token {
                kind: TokenKind::IntegerLit(zero),
                span,
            });
        }

        let prefix_upper = prefix_byte.to_ascii_uppercase();
        let prefix_ch = char::from(prefix_upper);
        let (radix, max_len) = match prefix_upper {
            b'B' => (2_u64, 64_usize),
            b'O' => (8_u64, 22_usize),
            _ => (16_u64, 16_usize),
        };
        let shown = if digits.len() > 38 {
            format!("{}...", digits.get(..35).unwrap_or(digits))
        } else {
            String::from(digits)
        };
        let valid_chars = !digits.is_empty()
            && digits.bytes().all(|b| match prefix_upper {
                b'B' => matches!(b, b'0' | b'1'),
                b'O' => matches!(b, b'0'..=b'7'),
                _ => b.is_ascii_hexdigit(),
            });
        let limit = if self.dialect.base_dialect == Dialect::Acu {
            u64::from(u32::MAX)
        } else {
            u64::MAX
        };
        let parsed = if valid_chars && digits.len() <= max_len {
            parse_u64_radix(digits, radix)
        } else {
            None
        };
        let val = match parsed {
            Some(v) if v <= limit => v,
            Some(_) => {
                self.sink.emit(
                    Diagnostic::error(
                        DiagnosticCode::E0002Lexical,
                        Some(span),
                        format!("invalid {prefix_ch}# literal: '{shown}'"),
                    )
                    .with_note(Some(span), format!("literal exceeds limit {limit}")),
                );
                0
            }
            None => {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0002Lexical,
                    Some(span),
                    format!("invalid {prefix_ch}# literal: '{shown}'"),
                ));
                0
            }
        };
        let sym = self.interner.intern(&val.to_string())?;
        Ok(Token {
            kind: TokenKind::IntegerLit(sym),
            span,
        })
    }

    /// Interns `word`, checks `max_word_length`, and classifies its [`WordRole`].
    ///
    /// # Arguments
    ///
    /// * `word` - Raw COBOL word text.
    /// * `area` - Source margin zone.
    /// * `span` - Source span.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning `word`.
    fn make_word_token(&mut self, word: &str, area: MarginZone, span: SourceSpan) -> Result<Token> {
        self.check_word_length_only(word, span);
        let sym = self.interner.intern(word)?;
        let upper = word.to_ascii_uppercase();
        self.prev_word = Some(upper.clone());
        let role = if self.dialect.reserved_words.contains(&upper) {
            WordRole::ReservedKeyword
        } else {
            WordRole::ContextSoftWord
        };
        Ok(Token {
            kind: TokenKind::Word { sym, area, role },
            span,
        })
    }

    /// Decodes a `PpTokenKind::StringLiteral` into `TokenKind::StringLit` or numeric `TokenKind::IntegerLit`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw literal token text including prefix and quotes.
    /// * `span` - Source span of the literal.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning numeric hex/bit fallback values.
    fn decode_string_literal(&mut self, raw: &str, span: SourceSpan) -> Result<Token> {
        let ParsedStringPrefix {
            prefix,
            prefix_len,
            nc_form,
            l_flag,
        } = parse_string_prefix_ext(raw);
        let dialect_rejected = self.check_string_prefix_dialect(prefix, nc_form, span);

        let rest = raw.get(prefix_len..).unwrap_or("");
        let quote_ch = rest.chars().next().unwrap_or(DQ);
        let closed = rest.len() >= 2 && rest.ends_with(quote_ch);
        if !closed {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                String::from("unterminated string literal"),
            ));
        }
        let inner_end = if closed {
            rest.len() - quote_ch.len_utf8()
        } else {
            rest.len()
        };
        let body = rest.get(quote_ch.len_utf8()..inner_end).unwrap_or("");

        if closed && body.is_empty() {
            if l_flag == LiteralPrefixLFlag::LongPrefixed
                || matches!(prefix, StringPrefix::HexH | StringPrefix::NullTermZ)
            {
                if !dialect_rejected {
                    self.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0002Lexical,
                        Some(span),
                        String::from("prefixed literal cannot be empty"),
                    ));
                }
                return Ok(Token {
                    kind: TokenKind::StringLit {
                        bytes: Vec::new(),
                        prefix,
                    },
                    span,
                });
            }
            if !dialect_rejected {
                self.emit_zero_length_literal_diag(prefix, span);
            }
            return Ok(Token {
                kind: TokenKind::StringLit {
                    bytes: Vec::new(),
                    prefix,
                },
                span,
            });
        }

        if dialect_rejected {
            if matches!(prefix, StringPrefix::HexH | StringPrefix::BitB) {
                let zero = self.interner.intern("0")?;
                return Ok(Token {
                    kind: TokenKind::IntegerLit(zero),
                    span,
                });
            }
            return Ok(Token {
                kind: TokenKind::StringLit {
                    bytes: Vec::new(),
                    prefix,
                },
                span,
            });
        }

        self.decode_nonempty_string_body(prefix, body, quote_ch, span)
    }

    /// Decodes a non-empty, dialect-accepted string or radix-prefixed literal body.
    ///
    /// # Arguments
    ///
    /// * `prefix` - Parsed [`StringPrefix`].
    /// * `body` - Inner literal characters between quotes.
    /// * `quote_ch` - Enclosing quote delimiter (`"` or `'`).
    /// * `span` - Source span of the literal.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning `H"..."` numeric hex values.
    fn decode_nonempty_string_body(
        &mut self,
        prefix: StringPrefix,
        body: &str,
        quote_ch: char,
        span: SourceSpan,
    ) -> Result<Token> {
        let bytes = match prefix {
            StringPrefix::Plain | StringPrefix::HpOctal => {
                let unescaped = unescape_quotes(body, quote_ch);
                self.check_alnum_literal_length(unescaped.len(), span);
                unescaped.into_bytes()
            }
            StringPrefix::HexH => {
                let val = self.decode_hex_numeric_u64(body, span);
                let sym = self.interner.intern(&val.to_string())?;
                return Ok(Token {
                    kind: TokenKind::IntegerLit(sym),
                    span,
                });
            }
            StringPrefix::NullTermZ => {
                let mut b = unescape_quotes(body, quote_ch).into_bytes();
                b.push(0);
                b
            }
            StringPrefix::Utf8U => unescape_quotes(body, quote_ch).into_bytes(),
            StringPrefix::NationalN => {
                let unescaped = unescape_quotes(body, quote_ch);
                let mut utf16 = Vec::with_capacity(unescaped.len() * 2);
                for unit in unescaped.encode_utf16() {
                    utf16.extend_from_slice(&unit.to_be_bytes());
                }
                utf16
            }
            StringPrefix::HexX => self.decode_hex_pairs(body, span, OddNibblePolicy::Forbid, None),
            StringPrefix::BitHexBX => {
                let is_iso_boolean = matches!(
                    self.dialect.base_dialect,
                    Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
                ) && self
                    .dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::NumericBoolean)
                    != Some(&FeatureDisposition::Ok);
                let max_nib = if is_iso_boolean { None } else { Some(16) };
                let raw_bytes =
                    self.decode_hex_pairs(body, span, OddNibblePolicy::PadLeadingZero, max_nib);
                if !is_iso_boolean {
                    let mut val = 0_u128;
                    for &b in &raw_bytes {
                        val = (val << 8) | u128::from(b);
                    }
                    let sym = self.interner.intern(&val.to_string())?;
                    return Ok(Token {
                        kind: TokenKind::IntegerLit(sym),
                        span,
                    });
                }
                raw_bytes
            }
            StringPrefix::NationalHexNX => self.decode_national_hex(body, span),
            StringPrefix::Utf8HexUX => self.decode_utf8_hex(body, span),
            StringPrefix::BitB => {
                let is_iso_boolean = matches!(
                    self.dialect.base_dialect,
                    Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
                ) && self
                    .dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::NumericBoolean)
                    != Some(&FeatureDisposition::Ok);
                if !is_iso_boolean {
                    let val = self.decode_binary_numeric_u64(body, span);
                    let sym = self.interner.intern(&val.to_string())?;
                    return Ok(Token {
                        kind: TokenKind::IntegerLit(sym),
                        span,
                    });
                }
                self.decode_bit_string(body, span)
            }
        };

        Ok(Token {
            kind: TokenKind::StringLit { bytes, prefix },
            span,
        })
    }

    /// Decodes `H"..."` hexadecimal numeric literals (`1..=16` hex digits) into a `u64`.
    ///
    /// # Arguments
    ///
    /// * `body` - Inner hex characters.
    /// * `span` - Source span for error diagnostics.
    fn decode_hex_numeric_u64(&mut self, body: &str, span: SourceSpan) -> u64 {
        if body.len() > 16 {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("hexadecimal literal `{body}` exceeds maximum 16 hex digits"),
            ));
            return 0;
        }
        if let Some(val) = parse_u64_radix(body, 16) {
            val
        } else {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("invalid hexadecimal digit in literal `{body}`"),
            ));
            0
        }
    }

    /// Decodes `B"..."` numeric boolean literals (`1..=64` `'0'`/`'1'` bits) into a `u64`.
    ///
    /// # Arguments
    ///
    /// * `body` - Inner bit characters.
    /// * `span` - Source span for error diagnostics.
    fn decode_binary_numeric_u64(&mut self, body: &str, span: SourceSpan) -> u64 {
        if !body.is_empty()
            && body.len() <= 64
            && let Some(val) = parse_u64_radix(body, 2)
        {
            val
        } else {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("invalid binary literal `{body}`"),
            ));
            0
        }
    }

    /// Emits dialect/warning diagnostics for zero-length literals (`""`, `X""`, `N""`, `NX""`, `B""`, `BX""`).
    ///
    /// # Arguments
    ///
    /// * `prefix` - Parsed [`StringPrefix`] of the empty literal.
    /// * `span` - Literal span.
    fn emit_zero_length_literal_diag(&mut self, prefix: StringPrefix, span: SourceSpan) {
        let default_disp = if self.dialect.base_dialect.is_cobol85_or_earlier() {
            FeatureDisposition::Unconformable
        } else {
            FeatureDisposition::Ok
        };
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::ZeroLengthLiterals)
            .copied()
            .unwrap_or(default_disp);
        emit_feature_disposition(self.sink, disp, span, "zero-length literal");
        let msg = match prefix {
            StringPrefix::NationalN | StringPrefix::NationalHexNX => {
                "national literal has zero length; a SPACE will be assumed"
            }
            StringPrefix::HexX | StringPrefix::Utf8HexUX => {
                "hexadecimal literal has zero length; X'00' will be assumed"
            }
            StringPrefix::BitB | StringPrefix::BitHexBX => {
                "boolean literal has zero length; B'0' will be assumed"
            }
            _ => "alphanumeric literal has zero length; a SPACE will be assumed",
        };
        self.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::Redefinition,
            Some(span),
            String::from(msg),
        ));
    }

    /// Validates dialect support for prefixed literals (`Z`, `N`, `NC`, `NX`, `B`, `BX`, `H`, `U`, `UX`),
    /// returning `true` when the prefix was rejected as an error in the active dialect.
    ///
    /// # Arguments
    ///
    /// * `prefix` - Parsed [`StringPrefix`].
    /// * `nc_form` - Whether the literal used the `NC"..."` two-character national prefix.
    /// * `span` - Source span of the literal.
    fn check_string_prefix_dialect(
        &mut self,
        prefix: StringPrefix,
        nc_form: NationalPrefixForm,
        span: SourceSpan,
    ) -> bool {
        use coblang_diag::FeatureRuleKey as K;
        if nc_form == NationalPrefixForm::TwoCharNc {
            let default_nc = if self.dialect.base_dialect.is_cobol85_or_earlier() {
                FeatureDisposition::Unconformable
            } else {
                FeatureDisposition::Warning
            };
            let nc_disp = self
                .dialect
                .feature_rules
                .get(&K::NationalCharacterLiterals)
                .copied()
                .unwrap_or(default_nc);
            if nc_disp == FeatureDisposition::Warning {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Redefinition,
                    Some(span),
                    String::from("national-character literal used"),
                ));
            } else {
                emit_feature_disposition(self.sink, nc_disp, span, "national-character literal");
            }
            let rejected = matches!(
                nc_disp,
                FeatureDisposition::Error | FeatureDisposition::Unconformable
            );
            if !rejected && matches!(self.dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Unfinished,
                    Some(span),
                    String::from("handling of national literal is unfinished"),
                ));
            }
            return rejected;
        }
        let (rule_key, label) = match prefix {
            StringPrefix::Plain | StringPrefix::HexX | StringPrefix::HpOctal => return false,
            StringPrefix::HexH => (K::HexadecimalHLiterals, "`H'...'` hexadecimal literal"),
            StringPrefix::NullTermZ => (K::NullTerminatedLiterals, "`Z'...'` literal"),
            StringPrefix::BitB => (K::BinaryLiterals, "`B'...'` binary literal"),
            StringPrefix::BitHexBX => (K::HexadecimalBooleanLiterals, "`BX'...'` literal"),
            StringPrefix::NationalN => (K::NationalLiterals, "`N'...'` national literal"),
            StringPrefix::NationalHexNX => (
                K::HexadecimalNationalLiterals,
                "`NX'...'` national hex literal",
            ),
            StringPrefix::Utf8U => (K::Utf8Literals, "`U'...'` UTF-8 literal"),
            StringPrefix::Utf8HexUX => (K::HexadecimalUtf8Literals, "`UX'...'` UTF-8 hex literal"),
        };
        let default_disp = if self.dialect.base_dialect.is_cobol85_or_earlier() {
            FeatureDisposition::Unconformable
        } else {
            FeatureDisposition::Ok
        };
        let disp = self
            .dialect
            .feature_rules
            .get(&rule_key)
            .copied()
            .unwrap_or(default_disp);
        emit_feature_disposition(self.sink, disp, span, label);
        let rejected = matches!(
            disp,
            FeatureDisposition::Error | FeatureDisposition::Unconformable
        );
        if matches!(
            prefix,
            StringPrefix::NationalN | StringPrefix::NationalHexNX
        ) && !rejected
            && matches!(self.dialect.base_dialect, Dialect::Gnu | Dialect::Default)
        {
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                String::from("handling of national literal is unfinished"),
            ));
        }
        rejected
    }

    /// Checks plain literal byte length against `self.dialect.max_literal_length`.
    ///
    /// # Arguments
    ///
    /// * `byte_len` - Unescaped byte count.
    /// * `span` - Source span of the literal.
    fn check_alnum_literal_length(&mut self, byte_len: usize, span: SourceSpan) {
        let max_len = self.dialect.max_literal_length as usize;
        if byte_len > max_len {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("alphanumeric literal length {byte_len} exceeds maximum {max_len}"),
            ));
        }
    }

    /// Decodes hex digits in `body` into bytes, optionally padding an odd leading nibble (`H`/`BX`).
    ///
    /// # Arguments
    ///
    /// * `body` - Inner literal characters between quotes.
    /// * `span` - Source span for error diagnostics.
    /// * `odd_policy` - Policy governing odd hex nibble counts.
    /// * `max_nibbles` - Optional maximum hex digit count (`Some(16)` for `H`/`BX`).
    fn decode_hex_pairs(
        &mut self,
        body: &str,
        span: SourceSpan,
        odd_policy: OddNibblePolicy,
        max_nibbles: Option<usize>,
    ) -> Vec<u8> {
        let Some(nibbles) = collect_hex_nibbles(body) else {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("invalid hexadecimal digit in literal `{body}`"),
            ));
            return Vec::new();
        };
        if let Some(lim) = max_nibbles
            && nibbles.len() > lim
        {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("hexadecimal literal `{body}` exceeds maximum {lim} hex digits"),
            ));
        }
        if nibbles.len() % 2 != 0 && odd_policy == OddNibblePolicy::Forbid {
            if self.dialect.base_dialect == Dialect::MicroFocus {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Redefinition,
                    Some(span),
                    format!("hexadecimal literal `{body}` has odd number of hex digits"),
                ));
            } else {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0002Lexical,
                    Some(span),
                    format!(
                        "hexadecimal literal `{body}` must contain an even number of hex digits"
                    ),
                ));
            }
        }
        pack_nibbles(&nibbles)
    }

    /// Decodes `NX"..."` UTF-16BE hexadecimal literals (4 hex digits per code unit).
    ///
    /// # Arguments
    ///
    /// * `body` - Inner hex characters.
    /// * `span` - Source span for error diagnostics.
    fn decode_national_hex(&mut self, body: &str, span: SourceSpan) -> Vec<u8> {
        let Some(nibbles) = collect_hex_nibbles(body) else {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("invalid hexadecimal digit in national literal `{body}`"),
            ));
            return Vec::new();
        };
        if nibbles.len() % 4 != 0 {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!(
                    "national hex literal `{body}` must contain a non-zero multiple of 4 hex digits"
                ),
            ));
        }
        pack_nibbles(&nibbles)
    }

    /// Decodes `UX"..."` UTF-8 hexadecimal literals and verifies UTF-8 validity.
    ///
    /// # Arguments
    ///
    /// * `body` - Inner hex characters.
    /// * `span` - Source span for error diagnostics.
    fn decode_utf8_hex(&mut self, body: &str, span: SourceSpan) -> Vec<u8> {
        let bytes = self.decode_hex_pairs(body, span, OddNibblePolicy::Forbid, None);
        if core::str::from_utf8(&bytes).is_err() {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("UTF-8 hex literal `{body}` does not form valid UTF-8"),
            ));
        }
        bytes
    }

    /// Decodes `B"0101"` binary bit-string literals into packed bytes.
    ///
    /// # Arguments
    ///
    /// * `body` - Inner `'0'`/`'1'` bit characters.
    /// * `span` - Source span for error diagnostics.
    fn decode_bit_string(&mut self, body: &str, span: SourceSpan) -> Vec<u8> {
        if !body.bytes().all(|b| b == b'0' || b == b'1') {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("invalid binary literal `{body}`"),
            ));
            return Vec::new();
        }
        let mut out = Vec::with_capacity(body.len().div_ceil(8));
        let pad = (8 - (body.len() % 8)) % 8;
        let mut acc = 0_u8;
        let mut bit_count = pad;
        for b in body.bytes() {
            acc = (acc << 1) | u8::from(b == b'1');
            bit_count += 1;
            if bit_count == 8 {
                out.push(acc);
                acc = 0;
                bit_count = 0;
            }
        }
        out
    }

    /// Lexes a GCOS `""135,151"bar"195""` or `"  "135,151"bar"195 194"Z"` literal sequence
    /// with 1-based symbolic EBCDIC ordinals.
    ///
    /// # Arguments
    ///
    /// * `open_tok` - Opening quoted literal token text (`""`, `''`, `"  "`, etc.).
    /// * `start_span` - Span of the opening quoted token.
    fn lex_gcos_ebcdic_literal(&mut self, open_tok: &str, start_span: SourceSpan) -> Token {
        let quote_ch = open_tok.chars().next().unwrap_or(DQ);
        let mut bytes = Vec::new();
        if open_tok != "\"\"" && open_tok != "''" {
            let opening = self.decode_plain_gcos_chunk(open_tok, quote_ch, start_span);
            bytes.extend_from_slice(&opening);
        }
        let mut end_span = start_span;
        self.cursor += 1;

        loop {
            let mut last_was_comma = false;
            while let Some(tok) = self.pp_tokens.get(self.cursor).cloned() {
                if tok.spacing == SpacingHint::Newline {
                    break;
                }
                if tok.kind == PpTokenKind::StringLiteral && tok.text.starts_with(quote_ch) {
                    break;
                }
                if tok.kind == PpTokenKind::SeparatorPunct && tok.text == "," {
                    end_span = tok.span;
                    self.cursor += 1;
                    if last_was_comma {
                        self.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0002Lexical,
                            Some(tok.span),
                            String::from("extraneous `,` in symbolic EBCDIC character sequence"),
                        ));
                    }
                    last_was_comma = true;
                    continue;
                }
                if tok.kind == PpTokenKind::Word && tok.text.bytes().all(|b| b.is_ascii_digit()) {
                    end_span = tok.span;
                    self.cursor += 1;
                    last_was_comma = false;
                    self.push_gcos_ebcdic_code(&tok.text, tok.span, &mut bytes);
                } else if last_was_comma || tok.spacing == SpacingHint::Tight {
                    end_span = tok.span;
                    self.cursor += 1;
                    last_was_comma = false;
                    self.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0002Lexical,
                        Some(tok.span),
                        format!(
                            "invalid token `{}` in symbolic EBCDIC character sequence",
                            tok.text
                        ),
                    ));
                } else {
                    break;
                }
            }
            if last_was_comma {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0002Lexical,
                    Some(end_span),
                    String::from("extraneous trailing `,` in symbolic EBCDIC character sequence"),
                ));
            }
            let Some(str_tok) = self.pp_tokens.get(self.cursor).cloned() else {
                break;
            };
            if str_tok.spacing == SpacingHint::Newline
                || str_tok.kind != PpTokenKind::StringLiteral
                || !str_tok.text.starts_with(quote_ch)
            {
                break;
            }
            end_span = str_tok.span;
            self.cursor += 1;
            if str_tok.text != "\"\"" && str_tok.text != "''" {
                let decoded = self.decode_plain_gcos_chunk(&str_tok.text, quote_ch, str_tok.span);
                bytes.extend_from_slice(&decoded);
            }
            if !self.pp_tokens.get(self.cursor).is_some_and(|nxt| {
                nxt.spacing == SpacingHint::Tight && nxt.kind == PpTokenKind::Word
            }) {
                break;
            }
        }
        Token {
            kind: TokenKind::StringLit {
                bytes,
                prefix: StringPrefix::Plain,
            },
            span: start_span.merge(end_span),
        }
    }

    /// Parses and translates a 1-based GCOS symbolic EBCDIC code (`1..=256`) into `bytes`.
    ///
    /// # Arguments
    ///
    /// * `digits` - Decimal code token text.
    /// * `span` - Token source span.
    /// * `bytes` - Output literal byte buffer.
    fn push_gcos_ebcdic_code(&mut self, digits: &str, span: SourceSpan, bytes: &mut Vec<u8>) {
        let code = digits.parse::<u32>().unwrap_or(0);
        if let Some(ebcdic_byte) = code.checked_sub(1).and_then(|v| u8::try_from(v).ok()) {
            let mapped = match self.dialect.internal_charset {
                coblang_diag::InternalCharsetMode::Ascii => self
                    .dialect
                    .ebcdic_tables
                    .ebcdic_to_ascii
                    .get(usize::from(ebcdic_byte))
                    .copied()
                    .unwrap_or(ebcdic_byte),
                coblang_diag::InternalCharsetMode::Ebcdic => ebcdic_byte,
            };
            bytes.push(mapped);
        } else {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("symbolic EBCDIC character code `{code}` out of range 1..=256"),
            ));
        }
    }

    /// Decodes a plain quoted text chunk inside a GCOS literal without triggering zero-length warnings on closing `""`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Quoted token text.
    /// * `quote_ch` - Active delimiter.
    /// * `span` - Token span.
    fn decode_plain_gcos_chunk(&mut self, raw: &str, quote_ch: char, span: SourceSpan) -> Vec<u8> {
        let closed = raw.len() >= 2 && raw.ends_with(quote_ch);
        if !closed {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                String::from("unterminated string literal"),
            ));
        }
        let end = if closed {
            raw.len() - quote_ch.len_utf8()
        } else {
            raw.len()
        };
        let body = raw.get(quote_ch.len_utf8()..end).unwrap_or("");
        unescape_quotes(body, quote_ch).into_bytes()
    }
}

/// Checks whether `pp` (with optional lookahead `next`) begins a paragraph, section, `END DECLARATIVES`,
/// or unit-end header terminating [`LexerMode::NoteParagraph`].
///
/// # Arguments
///
/// * `pp` - Current [`PpToken`].
/// * `next` - Immediately following [`PpToken`], if any.
#[must_use]
fn should_exit_note_paragraph(pp: &PpToken, next: Option<&PpToken>) -> bool {
    if pp.kind != PpTokenKind::Word {
        return false;
    }
    if pp.zone == MarginZone::AreaA && pp.spacing == SpacingHint::Newline {
        return true;
    }
    if pp.zone != MarginZone::FreeFlow || pp.spacing != SpacingHint::Newline {
        return false;
    }
    let Some(next) = next else {
        return false;
    };
    if next.kind == PpTokenKind::Period {
        return true;
    }
    next.kind == PpTokenKind::Word
        && (next.text.eq_ignore_ascii_case("SECTION")
            || (pp.text.eq_ignore_ascii_case("END")
                && (next.text.eq_ignore_ascii_case("DECLARATIVES")
                    || next.text.eq_ignore_ascii_case("PROGRAM"))))
}

/// Checks whether `pp` begins a new division or `IDENTIFICATION DIVISION` paragraph ending a comment entry.
///
/// # Arguments
///
/// * `pp` - Candidate [`PpToken`] while in [`LexerMode::IdCommentParagraph`].
#[must_use]
fn should_exit_id_comment(pp: &PpToken) -> bool {
    if pp.kind != PpTokenKind::Word {
        return false;
    }
    if pp.zone == MarginZone::AreaA && pp.spacing == SpacingHint::Newline {
        return true;
    }
    let at_header = pp.zone == MarginZone::AreaA
        || (pp.zone == MarginZone::FreeFlow && pp.spacing == SpacingHint::Newline);
    if !at_header {
        return false;
    }
    matches!(
        pp.text.to_ascii_uppercase().as_str(),
        "PROGRAM-ID"
            | "FUNCTION-ID"
            | "CLASS-ID"
            | "INTERFACE-ID"
            | "FACTORY"
            | "OBJECT"
            | "METHOD-ID"
            | "OPTIONS"
            | "AUTHOR"
            | "INSTALLATION"
            | "DATE-WRITTEN"
            | "DATE-COMPILED"
            | "SECURITY"
            | "REMARKS"
            | "ENVIRONMENT"
            | "DATA"
            | "PROCEDURE"
            | "IDENTIFICATION"
            | "ID"
            | "END"
    )
}

/// Emits a warning or error into `sink` according to a `.conf` [`FeatureDisposition`].
///
/// # Arguments
///
/// * `sink` - Target diagnostic sink.
/// * `disp` - Configured feature disposition.
/// * `span` - Source span of the construct.
/// * `label` - Human-readable feature description.
fn emit_feature_disposition(
    sink: &mut DiagnosticSink,
    disp: FeatureDisposition,
    span: SourceSpan,
    label: &str,
) {
    match disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
        FeatureDisposition::Warning => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::DialectExtension,
                Some(span),
                format!("{label} used"),
            ));
        }
        FeatureDisposition::Archaic => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0001Archaic,
                WarningGroup::Archaic,
                Some(span),
                format!("{label} is archaic"),
            ));
        }
        FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                format!("{label} is obsolete"),
            ));
        }
        FeatureDisposition::Error => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0002Lexical,
                Some(span),
                format!("{label} is not permitted"),
            ));
        }
        FeatureDisposition::Unconformable => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!("{label} does not conform to active dialect"),
            ));
        }
    }
}

/// Matches an arithmetic, relational, or concatenation operator starting at `bytes[idx]`.
///
/// # Arguments
///
/// * `bytes` - Raw slice bytes.
/// * `idx` - Starting byte index.
/// * `b0` - Leading byte at `bytes[idx]`.
#[must_use]
fn match_operator_at(bytes: &[u8], idx: usize, b0: u8) -> Option<(TokenKind, usize)> {
    let b1 = bytes.get(idx + 1).copied();
    match (b0, b1) {
        (b'*', Some(b'*')) => Some((TokenKind::StarStar, 2)),
        (b'<', Some(b'=')) => Some((TokenKind::Le, 2)),
        (b'>', Some(b'=')) => Some((TokenKind::Ge, 2)),
        (b'<', Some(b'>')) | (b'!', Some(b'=')) => Some((TokenKind::Ne, 2)),
        (b'+', _) => Some((TokenKind::Plus, 1)),
        (b'-', _) => Some((TokenKind::Minus, 1)),
        (b'*', _) => Some((TokenKind::Star, 1)),
        (b'/', _) => Some((TokenKind::Slash, 1)),
        (b'=', _) => Some((TokenKind::Eq, 1)),
        (b'<', _) => Some((TokenKind::Lt, 1)),
        (b'>', _) => Some((TokenKind::Gt, 1)),
        (b'&', _) => Some((TokenKind::Ampersand, 1)),
        _ => None,
    }
}

/// Checks if `bytes[idx..]` begins a signed numeric literal (`+123`, `-4.5`, `-.5`) and returns its end index.
///
/// # Arguments
///
/// * `bytes` - Raw slice bytes.
/// * `idx` - Index of `+` or `-`.
#[must_use]
fn scan_signed_numeric_end(bytes: &[u8], idx: usize) -> Option<usize> {
    scan_unsigned_numeric_end(bytes, idx + 1)
}

/// Checks if `bytes[idx..]` begins an unsigned numeric/decimal/float literal (not a hyphenated word like `000-MAIN`).
///
/// # Arguments
///
/// * `bytes` - Raw slice bytes.
/// * `idx` - Candidate start index.
#[must_use]
fn scan_unsigned_numeric_end(bytes: &[u8], idx: usize) -> Option<usize> {
    let first = *bytes.get(idx)?;
    if first == b'.' && !bytes.get(idx + 1).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    if first != b'.' && !first.is_ascii_digit() {
        return None;
    }

    let mut saw_dot = false;
    let mut pos = idx;
    while let Some(&b) = bytes.get(pos) {
        if b.is_ascii_digit() {
            pos += 1;
        } else if b == b'.' {
            saw_dot = true;
            pos += 1;
        } else if saw_dot && (b == b'E' || b == b'e') {
            let after_e = bytes.get(pos + 1).copied();
            if matches!(after_e, Some(b'+' | b'-')) {
                pos += 2;
                while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                    pos += 1;
                }
                break;
            } else if after_e.is_some_and(|d| d.is_ascii_digit() || d == b'.') {
                pos += 1;
                while bytes
                    .get(pos)
                    .is_some_and(|&d| d.is_ascii_digit() || d == b'.')
                {
                    pos += 1;
                }
                break;
            } else if bytes.get(pos + 1).is_none() {
                pos += 1;
                break;
            }
            return None;
        } else {
            break;
        }
    }

    if !saw_dot
        && let Some(&next_b) = bytes.get(pos)
        && (is_word_start_byte(next_b)
            || (next_b == b'-' && bytes.get(pos + 1).is_some_and(|&c| is_word_char(c))))
    {
        return None;
    }
    Some(pos)
}

/// Returns `true` when `b` can start a COBOL word (`A-Z`, `a-z`, `0-9`, `$`, `#`).
///
/// # Arguments
///
/// * `b` - Candidate ASCII byte.
#[must_use]
const fn is_word_start_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'$' || b == b'#'
}

/// Returns `true` when `b` can continue a COBOL word (`A-Z`, `a-z`, `0-9`, `-`, `_`, `$`, `#`).
///
/// # Arguments
///
/// * `b` - Candidate ASCII byte.
#[must_use]
const fn is_word_char(b: u8) -> bool {
    is_word_start_byte(b) || b == b'_' || b == b'-'
}

/// Scans until the end of a COBOL word starting at `bytes[idx]`.
///
/// # Arguments
///
/// * `bytes` - Raw slice bytes.
/// * `idx` - Start index.
#[must_use]
fn scan_cobol_word_end(bytes: &[u8], idx: usize) -> usize {
    let mut pos = idx;
    while bytes.get(pos).is_some_and(|&b| is_word_char(b)) {
        pos += 1;
    }
    pos
}

/// Computes a sub-span within `base` starting at relative byte `rel_start` with byte length `len`.
///
/// # Arguments
///
/// * `base` - Enclosing token span.
/// * `rel_start` - Zero-based byte offset inside `base`.
/// * `len` - Sub-token byte length.
#[must_use]
fn slice_span(base: SourceSpan, rel_start: usize, len: usize) -> SourceSpan {
    let add = u32::try_from(rel_start).unwrap_or(0);
    let sub_len = u32::try_from(len).unwrap_or(0);
    let start = ByteOffset::new(base.start.as_u32().saturating_add(add));
    SourceSpan::new(
        base.file_id,
        start,
        ByteLength::new(sub_len),
        base.expansion_id,
    )
}

/// Counts occurrences of ASCII `needle` in `s`.
///
/// # Arguments
///
/// * `s` - Input string.
/// * `needle` - Target character.
#[must_use]
fn count_char(s: &str, needle: char) -> usize {
    s.chars().filter(|&c| c == needle).count()
}

/// Distinguishes standard `N"..."` from two-character `NC"..."` national prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NationalPrefixForm {
    /// Standard prefix (or non-`NC` literal).
    Standard,
    /// Two-character `NC"..."` national-character literal prefix.
    TwoCharNc,
}

/// Tracks whether a string literal carried the `L"..."` long-literal prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiteralPrefixLFlag {
    /// Not `L`-prefixed.
    Unprefixed,
    /// `L"..."` long-literal prefix present.
    LongPrefixed,
}

/// Policy governing odd hexadecimal nibble counts in hex-encoded literals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OddNibblePolicy {
    /// Odd hex digit counts emit a lexical diagnostic (`X"..."`).
    Forbid,
    /// Odd hex digit counts are left-padded with a leading `0` nibble (`BX"..."`).
    PadLeadingZero,
}

/// Structured prefix metadata decoded from the leading characters of a string literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedStringPrefix {
    /// Canonical [`StringPrefix`] kind.
    prefix: StringPrefix,
    /// Byte length of the leading prefix before the opening quote.
    prefix_len: usize,
    /// Whether the literal used `NC"..."`.
    nc_form: NationalPrefixForm,
    /// Whether the literal used `L"..."`.
    l_flag: LiteralPrefixLFlag,
}

/// Parses [`ParsedStringPrefix`] from a raw string literal token.
///
/// # Arguments
///
/// * `raw` - Raw string literal token text.
#[must_use]
fn parse_string_prefix_ext(raw: &str) -> ParsedStringPrefix {
    let mut chars = raw.chars();
    let c0 = chars.next().unwrap_or(DQ).to_ascii_uppercase();
    let c1 = chars.next().unwrap_or(DQ).to_ascii_uppercase();
    let mk = |prefix, prefix_len, nc_form, l_flag| ParsedStringPrefix {
        prefix,
        prefix_len,
        nc_form,
        l_flag,
    };
    match (c0, c1) {
        ('N', 'X') => mk(
            StringPrefix::NationalHexNX,
            2,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('N', 'C') => mk(
            StringPrefix::NationalN,
            2,
            NationalPrefixForm::TwoCharNc,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('U', 'X') => mk(
            StringPrefix::Utf8HexUX,
            2,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('B', 'X') => mk(
            StringPrefix::BitHexBX,
            2,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('X', _) => mk(
            StringPrefix::HexX,
            1,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('H', _) => mk(
            StringPrefix::HexH,
            1,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('Z', _) => mk(
            StringPrefix::NullTermZ,
            1,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('B', _) => mk(
            StringPrefix::BitB,
            1,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('N', _) => mk(
            StringPrefix::NationalN,
            1,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('U', _) => mk(
            StringPrefix::Utf8U,
            1,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
        ('L', _) => mk(
            StringPrefix::Plain,
            1,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::LongPrefixed,
        ),
        _ => mk(
            StringPrefix::Plain,
            0,
            NationalPrefixForm::Standard,
            LiteralPrefixLFlag::Unprefixed,
        ),
    }
}

/// Collapses doubled `quote_ch` escape pairs (`""` -> `"`, `''` -> `'`) inside `body`.
///
/// # Arguments
///
/// * `body` - Inner string literal body between outer quotes.
/// * `quote_ch` - Active delimiter character.
#[must_use]
fn unescape_quotes(body: &str, quote_ch: char) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == quote_ch && chars.peek() == Some(&quote_ch) {
            let _ignored = chars.next();
        }
    }
    out
}

/// Converts ASCII hex digits in `body` into `0..=15` nibble values, returning `None` on invalid chars.
///
/// # Arguments
///
/// * `body` - Raw hex literal interior.
#[must_use]
fn collect_hex_nibbles(body: &str) -> Option<Vec<u8>> {
    let mut nibbles = Vec::with_capacity(body.len());
    for b in body.bytes() {
        let val = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        nibbles.push(val);
    }
    Some(nibbles)
}

/// Parses ASCII digits in `body` under `radix` (`2`, `8`, or `16`) into a `u64`, returning `None` on invalid digits or `u64` overflow.
///
/// # Arguments
///
/// * `body` - Non-empty ASCII digit string.
/// * `radix` - Numeric base (`2`, `8`, or `16`).
#[must_use]
fn parse_u64_radix(body: &str, radix: u64) -> Option<u64> {
    let mut acc = 0_u64;
    for b in body.bytes() {
        let d = match b {
            b'0'..=b'9' => u64::from(b - b'0'),
            b'a'..=b'f' => u64::from(b - b'a' + 10),
            b'A'..=b'F' => u64::from(b - b'A' + 10),
            _ => return None,
        };
        if d >= radix {
            return None;
        }
        acc = acc.checked_mul(radix)?.wrapping_add(d);
    }
    Some(acc)
}

/// Packs 4-bit nibbles into big-endian bytes, left-padding with a zero nibble if odd length.
///
/// # Arguments
///
/// * `nibbles` - Slice of `0..=15` nibble values.
#[must_use]
fn pack_nibbles(nibbles: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(nibbles.len().div_ceil(2));
    let mut idx = if let Some(&first) = nibbles.first().filter(|_| nibbles.len() % 2 == 1) {
        bytes.push(first);
        1
    } else {
        0
    };
    while let (Some(&hi), Some(&lo)) = (nibbles.get(idx), nibbles.get(idx + 1)) {
        bytes.push((hi << 4) | lo);
        idx += 2;
    }
    bytes
}
