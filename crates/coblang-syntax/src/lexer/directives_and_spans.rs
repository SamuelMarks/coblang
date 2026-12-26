//! Cohesive `directives_and_spans` submodule for `lexer`.

use super::scanner_core::{
    count_char, emit_feature_disposition, is_word_start_byte, parse_string_prefix_ext,
    parse_u64_radix, scan_cobol_word_end, slice_span, unescape_quotes,
};
use super::{DQ, Lexer, LiteralPrefixLFlag, NumericLabelKind, OddNibblePolicy, ParsedStringPrefix};
use crate::token::{LiteralSign, StringPrefix, Token, TokenKind, WordRole};
use coblang_common::{Dialect, Result, ScaleFactor, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, FeatureDisposition, RelaxedSyntaxMode, WarningGroup,
};
use coblang_pp::{MarginZone, PpTokenKind, SpacingHint};

impl Lexer<'_> {
    /// Collects the raw text and merged [`SourceSpan`] of a `PICTURE` string attached directly to `PIC`/`PICTURE`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Enclosing preprocessor word text.
    /// * `pic_start` - Byte offset within `raw` immediately following `PIC` or `PICTURE`.
    /// * `base_span` - Base [`SourceSpan`] of `raw`.
    pub(super) fn collect_attached_picture_text(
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
    pub(super) fn skip_invalid_word_byte(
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
    pub(super) fn try_scan_directive_or_radix(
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
    pub(super) fn classify_proc_label_context(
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
    pub(super) fn classify_numeric_segment(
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
    pub(super) fn check_word_length_only(&mut self, word: &str, span: SourceSpan) {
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
    pub(super) fn check_numeric_digit_limit(
        &mut self,
        digit_len: usize,
        raw: &str,
        span: SourceSpan,
    ) {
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
    pub(super) fn lex_octal_literal(&mut self, raw: &str, span: SourceSpan) -> Token {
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
    pub(super) fn lex_acu_radix_literal(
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
    pub(super) fn make_word_token(
        &mut self,
        word: &str,
        area: MarginZone,
        span: SourceSpan,
    ) -> Result<Token> {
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
    pub(super) fn decode_string_literal(&mut self, raw: &str, span: SourceSpan) -> Result<Token> {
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
    pub(super) fn decode_nonempty_string_body(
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
    pub(super) fn decode_hex_numeric_u64(&mut self, body: &str, span: SourceSpan) -> u64 {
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
    pub(super) fn decode_binary_numeric_u64(&mut self, body: &str, span: SourceSpan) -> u64 {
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
    pub(super) fn emit_zero_length_literal_diag(&mut self, prefix: StringPrefix, span: SourceSpan) {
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
}
