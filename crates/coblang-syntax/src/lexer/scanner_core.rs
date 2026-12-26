//! Cohesive `scanner_core` submodule for `lexer`.

use super::{
    DQ, Lexer, LiteralPrefixLFlag, NationalPrefixForm, OddNibblePolicy, ParsedStringPrefix,
};
use crate::token::{StringPrefix, Token, TokenKind};
use coblang_common::{ByteLength, ByteOffset, Dialect, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, FeatureDisposition, WarningGroup};
use coblang_pp::{MarginZone, PpToken, PpTokenKind, SpacingHint};

impl Lexer<'_> {
    /// Validates dialect support for prefixed literals (`Z`, `N`, `NC`, `NX`, `B`, `BX`, `H`, `U`, `UX`),
    /// returning `true` when the prefix was rejected as an error in the active dialect.
    ///
    /// # Arguments
    ///
    /// * `prefix` - Parsed [`StringPrefix`].
    /// * `nc_form` - Whether the literal used the `NC"..."` two-character national prefix.
    /// * `span` - Source span of the literal.
    pub(super) fn check_string_prefix_dialect(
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
    pub(super) fn check_alnum_literal_length(&mut self, byte_len: usize, span: SourceSpan) {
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
    pub(super) fn decode_hex_pairs(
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
    pub(super) fn decode_national_hex(&mut self, body: &str, span: SourceSpan) -> Vec<u8> {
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
    pub(super) fn decode_utf8_hex(&mut self, body: &str, span: SourceSpan) -> Vec<u8> {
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
    pub(super) fn decode_bit_string(&mut self, body: &str, span: SourceSpan) -> Vec<u8> {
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
    pub(super) fn lex_gcos_ebcdic_literal(
        &mut self,
        open_tok: &str,
        start_span: SourceSpan,
    ) -> Token {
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
    pub(super) fn push_gcos_ebcdic_code(
        &mut self,
        digits: &str,
        span: SourceSpan,
        bytes: &mut Vec<u8>,
    ) {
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
    pub(super) fn decode_plain_gcos_chunk(
        &mut self,
        raw: &str,
        quote_ch: char,
        span: SourceSpan,
    ) -> Vec<u8> {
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
/// or unit-end header terminating `LexerMode::NoteParagraph`.
///
/// # Arguments
///
/// * `pp` - Current [`PpToken`].
/// * `next` - Immediately following [`PpToken`], if any.
#[must_use]
pub(super) fn should_exit_note_paragraph(pp: &PpToken, next: Option<&PpToken>) -> bool {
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
/// * `pp` - Candidate [`PpToken`] while in `LexerMode::IdCommentParagraph`.
#[must_use]
pub(super) fn should_exit_id_comment(pp: &PpToken) -> bool {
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
pub(super) fn emit_feature_disposition(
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
pub(super) fn match_operator_at(bytes: &[u8], idx: usize, b0: u8) -> Option<(TokenKind, usize)> {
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
pub(super) fn scan_signed_numeric_end(bytes: &[u8], idx: usize) -> Option<usize> {
    scan_unsigned_numeric_end(bytes, idx + 1)
}

/// Checks if `bytes[idx..]` begins an unsigned numeric/decimal/float literal (not a hyphenated word like `000-MAIN`).
///
/// # Arguments
///
/// * `bytes` - Raw slice bytes.
/// * `idx` - Candidate start index.
#[must_use]
pub(super) fn scan_unsigned_numeric_end(bytes: &[u8], idx: usize) -> Option<usize> {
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
pub(super) const fn is_word_start_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'$' || b == b'#'
}

/// Returns `true` when `b` can continue a COBOL word (`A-Z`, `a-z`, `0-9`, `-`, `_`, `$`, `#`).
///
/// # Arguments
///
/// * `b` - Candidate ASCII byte.
#[must_use]
pub(super) const fn is_word_char(b: u8) -> bool {
    is_word_start_byte(b) || b == b'_' || b == b'-'
}

/// Scans until the end of a COBOL word starting at `bytes[idx]`.
///
/// # Arguments
///
/// * `bytes` - Raw slice bytes.
/// * `idx` - Start index.
#[must_use]
pub(super) fn scan_cobol_word_end(bytes: &[u8], idx: usize) -> usize {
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
pub(super) fn slice_span(base: SourceSpan, rel_start: usize, len: usize) -> SourceSpan {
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
pub(super) fn count_char(s: &str, needle: char) -> usize {
    s.chars().filter(|&c| c == needle).count()
}

/// Parses [`ParsedStringPrefix`] from a raw string literal token.
///
/// # Arguments
///
/// * `raw` - Raw string literal token text.
#[must_use]
pub(super) fn parse_string_prefix_ext(raw: &str) -> ParsedStringPrefix {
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
pub(super) fn unescape_quotes(body: &str, quote_ch: char) -> String {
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
pub(super) fn collect_hex_nibbles(body: &str) -> Option<Vec<u8>> {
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
pub(super) fn parse_u64_radix(body: &str, radix: u64) -> Option<u64> {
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
pub(super) fn pack_nibbles(nibbles: &[u8]) -> Vec<u8> {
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
