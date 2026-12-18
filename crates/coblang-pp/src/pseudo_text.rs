//! Preprocessor text-word tokenizer and `==...==` pseudo-text replacement engine.

use coblang_common::{ByteLength, ByteOffset, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition, FeatureRuleKey,
    PartialReplaceLiteralMode, WarningGroup,
};

use crate::format::{MarginZone, NormalizedLine};

/// Double-quote character (`0x22`).
const DQ: char = '"';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';

/// Classification of a preprocessor token for ANSI-85 / ISO 2023 text manipulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PpTokenKind {
    /// COBOL word, identifier, keyword, or numeric literal.
    Word,
    /// Quoted string literal (`"..."` or `'...'`, optionally prefixed by `X`, `Z`, `N`, `U`, `B`).
    StringLiteral,
    /// Pseudo-text delimiter `==`.
    PseudoDelimiter,
    /// Statement/entry separator period `.`.
    Period,
    /// Comma or semicolon separator `,` / `;`.
    SeparatorPunct,
    /// Left parenthesis `(`.
    LParen,
    /// Right parenthesis `)`.
    RParen,
    /// Reference-modification colon `:`.
    Colon,
}

/// Formatting whitespace hint preserved before a [`PpToken`] for `-E` output reconstruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpacingHint {
    /// Immediately adjacent to preceding token (`FOO(1)`).
    Tight,
    /// Separated by a single space (`MOVE A TO B`).
    Space,
    /// Starts on a new logical line.
    Newline,
}

/// Single preprocessor token carrying text, kind, margin zone, spacing hint, and [`SourceSpan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PpToken {
    /// Raw token text.
    pub text: String,
    /// Token classification.
    pub kind: PpTokenKind,
    /// Margin zone where the token originated.
    pub zone: MarginZone,
    /// Formatting whitespace preceding this token.
    pub spacing: SpacingHint,
    /// Byte-exact span in [`coblang_diag::SourceMap`].
    pub span: SourceSpan,
}

/// Matching mode for a `COPY ... REPLACING` or `REPLACE` substitution rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReplacementPatternKind {
    /// Match a sequence of full COBOL text-words (`==A OF B==` or `OLD-VAR`).
    FullSequence,
    /// Match and replace a prefix of a single COBOL word (`REPLACING LEADING ==TAG-== BY ==WS-==`).
    LeadingWordPrefix,
    /// Match and replace a strict prefix (skipping full-word matches when literal mode is `skip`).
    LeadingWordPrefixSkipSame,
    /// Match and replace a suffix of a single COBOL word (`REPLACING TRAILING ==-IN== BY ==-OUT==`).
    TrailingWordSuffix,
    /// Match and replace a strict suffix (skipping full-word matches when literal mode is `skip`).
    TrailingWordSuffixSkipSame,
}

/// Compiled `REPLACING` / `REPLACE` substitution rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacementRule {
    /// Full-sequence vs `LEADING` / `TRAILING` partial-word replacement mode.
    pub kind: ReplacementPatternKind,
    /// Canonical uppercase pattern tokens (`len >= 1`).
    pub pattern: Vec<String>,
    /// Replacement token sequence inserted on match (may be empty for `BY ====`).
    pub replacement: Vec<PpToken>,
}

/// Tokenizes [`NormalizedLine`] records into [`PpToken`]s for `COPY` and `REPLACE` manipulation.
///
/// # Arguments
///
/// * `lines` - Normalized source lines (with comments already stripped).
/// * `sink` - [`DiagnosticSink`] receiving unterminated literal diagnostics.
#[must_use]
pub fn tokenize_normalized_lines(
    lines: &[NormalizedLine],
    sink: &mut DiagnosticSink,
) -> Vec<PpToken> {
    tokenize_normalized_lines_with_note_mode(lines, NoteCommentaryPolicy::Disabled, sink)
}

/// Tokenizes [`NormalizedLine`] records into [`PpToken`]s honoring dialect `NOTE` commentary rules (`COBOL-60`..=`COBOL-68`).
///
/// # Arguments
///
/// * `lines` - Normalized source lines (with comments already stripped).
/// * `dialect_cfg` - Active [`DialectConfig`] governing whether `NOTE` commentary scanning is active.
/// * `sink` - [`DiagnosticSink`] receiving unterminated literal diagnostics.
#[must_use]
pub fn tokenize_normalized_lines_for_dialect(
    lines: &[NormalizedLine],
    dialect_cfg: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> Vec<PpToken> {
    let policy = if is_note_commentary_enabled(dialect_cfg) {
        NoteCommentaryPolicy::Enabled
    } else {
        NoteCommentaryPolicy::Disabled
    };
    tokenize_normalized_lines_with_note_mode(lines, policy, sink)
}

/// Whether CODASYL `NOTE` free-form commentary suppression is active during tokenization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoteCommentaryPolicy {
    /// Standard tokenization (`NOTE` is not treated as free-form commentary).
    Disabled,
    /// `COBOL-60`..=`COBOL-68` `NOTE` commentary mode (suppresses quote lexing inside `NOTE` sentences/paragraphs).
    Enabled,
}

/// Returns `true` when CODASYL `NOTE` commentary scanning is active in `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Active [`DialectConfig`].
#[must_use]
fn is_note_commentary_enabled(dialect_cfg: &DialectConfig) -> bool {
    dialect_cfg.reserved_words.contains("NOTE")
        && dialect_cfg
            .feature_rules
            .get(&FeatureRuleKey::NoteStatement)
            .copied()
            .is_some_and(|d| {
                !matches!(
                    d,
                    FeatureDisposition::Ignore | FeatureDisposition::Unconformable
                )
            })
}

/// Tokenizes [`NormalizedLine`] records under an explicit [`NoteCommentaryPolicy`].
///
/// # Arguments
///
/// * `lines` - Normalized source lines.
/// * `note_policy` - Whether `NOTE` commentary quote suppression is active.
/// * `sink` - [`DiagnosticSink`].
#[must_use]
fn tokenize_normalized_lines_with_note_mode(
    lines: &[NormalizedLine],
    note_policy: NoteCommentaryPolicy,
    sink: &mut DiagnosticSink,
) -> Vec<PpToken> {
    let mut tokens = Vec::new();
    let mut state = PpQuoteScanState {
        quote_mode: QuoteDiagMode::ReportUnclosed,
        note_policy,
        in_proc_div: false,
        after_para_header: false,
    };
    for line in lines {
        if line.indicator == crate::format::LineIndicator::VendorDirectiveDollar
            || line.code.trim().is_empty()
            || line.code.trim_start().starts_with(">>")
        {
            continue;
        }
        if state.quote_mode == QuoteDiagMode::NoteParagraph
            && line_exits_note_paragraph(&line.code, line.zone)
        {
            state.quote_mode = QuoteDiagMode::ReportUnclosed;
        }
        tokenize_single_line(
            &line.code,
            line.zone,
            line.span,
            &mut state,
            &mut tokens,
            sink,
        );
    }
    tokens
}

/// Controls whether unclosed quotes on a normalized line emit lexical errors or are inside commentary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteDiagMode {
    /// Normal COBOL source: report unclosed string literals.
    ReportUnclosed,
    /// Inside `AUTHOR.`..`REMARKS.` free-form comment entry: tolerate English apostrophes/quotes.
    IdCommentEntry,
    /// Inside an inline `NOTE ... .` commentary sentence (`COBOL-60`..=`COBOL-68`).
    NoteSentence,
    /// Inside a paragraph-leading `NOTE` commentary paragraph (`COBOL-60`..=`COBOL-68`).
    NoteParagraph,
}

/// Mutable state tracking `IDENTIFICATION DIVISION` and `PROCEDURE DIVISION` `NOTE` commentary zones.
#[derive(Debug, Clone, Copy)]
struct PpQuoteScanState {
    /// Active quote/commentary lexing mode.
    quote_mode: QuoteDiagMode,
    /// Whether `NOTE` commentary scanning is enabled for the active dialect.
    note_policy: NoteCommentaryPolicy,
    /// `true` once `PROCEDURE DIVISION` has been entered in the current unit.
    in_proc_div: bool,
    /// `true` immediately after `<paragraph-name> .` before the first token of the paragraph body.
    after_para_header: bool,
}

/// Checks whether a normalized line begins an Area-A (or free-format) paragraph, section, or `END` header
/// that terminates a paragraph-level `NOTE` block.
///
/// # Arguments
///
/// * `code` - Normalized line code slice.
/// * `zone` - Margin zone of the line.
#[must_use]
fn line_exits_note_paragraph(code: &str, zone: MarginZone) -> bool {
    if zone == MarginZone::AreaA {
        return true;
    }
    if zone != MarginZone::FreeFlow {
        return false;
    }
    let trimmed = code.trim_start();
    let mut parts = trimmed.split_whitespace();
    let first = parts.next().unwrap_or("");
    if let Some(stem) = first.strip_suffix('.') {
        return !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && parts.next().is_none();
    }
    match parts.next() {
        Some(".") => first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        Some(second) if second.trim_end_matches('.').eq_ignore_ascii_case("SECTION") => true,
        Some(second)
            if first.eq_ignore_ascii_case("END")
                && matches!(
                    second.trim_end_matches('.').to_ascii_uppercase().as_str(),
                    "DECLARATIVES" | "PROGRAM"
                ) =>
        {
            true
        }
        _ => false,
    }
}

/// Tokenizes a single line's code payload into `out`.
///
/// # Arguments
///
/// * `code` - Code payload of the line.
/// * `line_zone` - Line margin zone (`AreaA`, `AreaB`, or `FreeFlow`).
/// * `base_span` - Line [`SourceSpan`].
/// * `state` - Active [`PpQuoteScanState`] tracking commentary modes.
/// * `out` - Output token vector.
/// * `sink` - Diagnostic sink.
fn tokenize_single_line(
    code: &str,
    line_zone: MarginZone,
    base_span: SourceSpan,
    state: &mut PpQuoteScanState,
    out: &mut Vec<PpToken>,
    sink: &mut DiagnosticSink,
) {
    let chars: Vec<(usize, char)> = code.char_indices().collect();
    let mut idx = 0_usize;
    let mut first_on_line = true;
    let mut had_space = false;

    while let Some(&(byte_pos, ch)) = chars.get(idx) {
        if ch.is_ascii_whitespace() {
            had_space = true;
            idx += 1;
            continue;
        }
        let spacing = if first_on_line {
            SpacingHint::Newline
        } else if had_space {
            SpacingHint::Space
        } else {
            SpacingHint::Tight
        };
        let zone = if first_on_line {
            line_zone
        } else if line_zone == MarginZone::FreeFlow {
            MarginZone::FreeFlow
        } else {
            MarginZone::AreaB
        };
        first_on_line = false;
        had_space = false;

        let loc = TokenLocCtx {
            zone,
            spacing,
            base_span,
            byte_pos,
        };
        let prev_len = out.len();
        idx = lex_one_pp_token(code, &chars, idx, loc, state.quote_mode, out, sink);
        update_commentary_scan_state(out, prev_len, base_span, state);
    }
}

/// Updates [`PpQuoteScanState`] when entering or leaving an `IDENTIFICATION DIVISION` comment paragraph
/// or a `PROCEDURE DIVISION` `NOTE` sentence/paragraph.
///
/// # Arguments
///
/// * `out` - Accumulated preprocessor tokens.
/// * `prev_len` - Length of `out` prior to appending the latest token.
/// * `base_span` - Fallback line span.
/// * `state` - Mutable [`PpQuoteScanState`].
fn update_commentary_scan_state(
    out: &[PpToken],
    prev_len: usize,
    base_span: SourceSpan,
    state: &mut PpQuoteScanState,
) {
    let fallback = PpToken {
        text: String::new(),
        kind: PpTokenKind::SeparatorPunct,
        zone: MarginZone::AreaB,
        spacing: SpacingHint::Tight,
        span: base_span,
    };
    let latest = out.get(prev_len).unwrap_or(&fallback);
    if state.quote_mode == QuoteDiagMode::NoteSentence {
        if latest.kind == PpTokenKind::Period {
            state.quote_mode = QuoteDiagMode::ReportUnclosed;
        }
        return;
    }
    if state.quote_mode == QuoteDiagMode::NoteParagraph {
        return;
    }
    if state.quote_mode == QuoteDiagMode::IdCommentEntry
        && latest.kind == PpTokenKind::Word
        && (latest.zone == MarginZone::AreaA
            || (latest.zone == MarginZone::FreeFlow
                && latest.spacing == SpacingHint::Newline
                && is_id_comment_exit_header(&latest.text)))
    {
        state.quote_mode = QuoteDiagMode::ReportUnclosed;
    }
    if state.note_policy == NoteCommentaryPolicy::Enabled {
        update_note_proc_state(out, prev_len, latest, state);
    }
    if state.quote_mode == QuoteDiagMode::ReportUnclosed && latest.kind == PpTokenKind::Period {
        let mut back = prev_len;
        while let Some(idx) = back.checked_sub(1)
            && out
                .get(idx)
                .is_some_and(|t| t.kind == PpTokenKind::SeparatorPunct)
        {
            back = idx;
        }
        if let Some(prev) = back.checked_sub(1).and_then(|p| out.get(p))
            && prev.kind == PpTokenKind::Word
            && (prev.zone == MarginZone::AreaA || prev.spacing == SpacingHint::Newline)
            && is_id_comment_paragraph_name(&prev.text)
        {
            state.quote_mode = QuoteDiagMode::IdCommentEntry;
        }
    }
}

/// Tracks `PROCEDURE DIVISION` entry, paragraph headers, and `NOTE` transitions inside [`PpQuoteScanState`].
///
/// # Arguments
///
/// * `out` - Accumulated preprocessor tokens.
/// * `prev_len` - Index of `latest` in `out`.
/// * `latest` - Most recently appended [`PpToken`].
/// * `state` - Mutable [`PpQuoteScanState`].
fn update_note_proc_state(
    out: &[PpToken],
    prev_len: usize,
    latest: &PpToken,
    state: &mut PpQuoteScanState,
) {
    if latest.kind == PpTokenKind::Word && latest.text.eq_ignore_ascii_case("DIVISION") {
        state.in_proc_div = prev_len
            .checked_sub(1)
            .and_then(|p| out.get(p))
            .is_some_and(|prev| {
                prev.kind == PpTokenKind::Word && prev.text.eq_ignore_ascii_case("PROCEDURE")
            });
        state.after_para_header = false;
        return;
    }
    if !state.in_proc_div {
        return;
    }
    if latest.kind == PpTokenKind::Word && latest.text.eq_ignore_ascii_case("NOTE") {
        state.quote_mode = if state.after_para_header {
            QuoteDiagMode::NoteParagraph
        } else {
            QuoteDiagMode::NoteSentence
        };
        state.after_para_header = false;
        return;
    }
    if latest.kind == PpTokenKind::Period {
        let prev1 = prev_len.checked_sub(1).and_then(|p| out.get(p));
        let prev2 = prev_len.checked_sub(2).and_then(|p| out.get(p));
        let is_non_para_header = prev1.is_some_and(|p1| {
            p1.text.eq_ignore_ascii_case("DIVISION")
                || p1.text.eq_ignore_ascii_case("SECTION")
                || p1.text.eq_ignore_ascii_case("DECLARATIVES")
        }) || prev2.is_some_and(|p2| {
            p2.text.eq_ignore_ascii_case("SECTION") || p2.text.eq_ignore_ascii_case("DIVISION")
        });
        state.after_para_header = !is_non_para_header
            && prev1.is_some_and(|p1| {
                p1.kind == PpTokenKind::Word
                    && (p1.zone == MarginZone::AreaA || p1.spacing == SpacingHint::Newline)
                    && prev2.is_none_or(|p2| p2.kind == PpTokenKind::Period)
            });
    } else {
        state.after_para_header = false;
    }
}

/// Checks if `word` names one of the 6 COBOL-85 `IDENTIFICATION DIVISION` comment paragraphs.
///
/// # Arguments
///
/// * `word` - Candidate token spelling.
#[must_use]
fn is_id_comment_paragraph_name(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "AUTHOR" | "INSTALLATION" | "DATE-WRITTEN" | "DATE-COMPILED" | "SECURITY" | "REMARKS"
    )
}

/// Checks if `word` is an Area-A header that exits an `IDENTIFICATION DIVISION` comment paragraph.
///
/// # Arguments
///
/// * `word` - Candidate token spelling.
#[must_use]
fn is_id_comment_exit_header(word: &str) -> bool {
    is_id_comment_paragraph_name(word)
        || matches!(
            word.to_ascii_uppercase().as_str(),
            "PROGRAM-ID"
                | "FUNCTION-ID"
                | "CLASS-ID"
                | "INTERFACE-ID"
                | "FACTORY"
                | "OBJECT"
                | "METHOD-ID"
                | "OPTIONS"
                | "ENVIRONMENT"
                | "DATA"
                | "PROCEDURE"
                | "IDENTIFICATION"
                | "ID"
                | "END"
        )
}

/// Location and spacing metadata for a single token being scanned on a normalized line.
#[derive(Debug, Clone, Copy)]
struct TokenLocCtx {
    /// Margin zone of the token.
    zone: MarginZone,
    /// Preceding whitespace hint.
    spacing: SpacingHint,
    /// Span of the enclosing line.
    base_span: SourceSpan,
    /// Starting byte offset within the line.
    byte_pos: usize,
}

/// Lexes a single non-whitespace [`PpToken`] starting at `chars[idx]` and returns the next char index.
///
/// # Arguments
///
/// * `code` - Full line string.
/// * `chars` - `(byte_offset, char)` pairs of `code`.
/// * `idx` - Starting index in `chars`.
/// * `loc` - Token location and spacing metadata.
/// * `quote_mode` - Active [`QuoteDiagMode`] governing unclosed-quote error emission.
/// * `out` - Output token list.
/// * `sink` - Diagnostic sink.
fn lex_one_pp_token(
    code: &str,
    chars: &[(usize, char)],
    idx: usize,
    loc: TokenLocCtx,
    quote_mode: QuoteDiagMode,
    out: &mut Vec<PpToken>,
    sink: &mut DiagnosticSink,
) -> usize {
    let ch = chars.get(idx).map_or(' ', |p| p.1);

    if matches!(
        quote_mode,
        QuoteDiagMode::NoteSentence | QuoteDiagMode::NoteParagraph
    ) {
        if ch == '.' && is_period_boundary(chars, idx + 1) {
            out.push(make_tok(".", PpTokenKind::Period, loc, 1));
            return idx + 1;
        }
        let mut end_idx = idx + 1;
        while let Some(&(_, c)) = chars.get(end_idx) {
            if c.is_ascii_whitespace() || (c == '.' && is_period_boundary(chars, end_idx + 1)) {
                break;
            }
            end_idx += 1;
        }
        let end_byte = chars.get(end_idx).map_or(code.len(), |p| p.0);
        let text = code.get(loc.byte_pos..end_byte).unwrap_or("");
        out.push(make_tok(
            text,
            PpTokenKind::Word,
            loc,
            end_byte - loc.byte_pos,
        ));
        return end_idx;
    }

    // Pseudo-text delimiter `==`.
    if ch == '=' && chars.get(idx + 1).map(|p| p.1) == Some('=') {
        out.push(make_tok("==", PpTokenKind::PseudoDelimiter, loc, 2));
        return idx + 2;
    }

    // Single-character punctuation separators.
    let single_kind = match ch {
        '(' => Some(PpTokenKind::LParen),
        ')' => Some(PpTokenKind::RParen),
        ':' => Some(PpTokenKind::Colon),
        ',' | ';' => Some(PpTokenKind::SeparatorPunct),
        '.' => {
            if is_period_boundary(chars, idx + 1) {
                Some(PpTokenKind::Period)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(kind) = single_kind {
        let slice = code
            .get(loc.byte_pos..loc.byte_pos + ch.len_utf8())
            .unwrap_or(".");
        out.push(make_tok(slice, kind, loc, ch.len_utf8()));
        return idx + 1;
    }

    // Quoted literal or prefixed literal (`X"..."`, `N'...'`, `Z"..."`, `NX"..."`).
    if ch == DQ || ch == SQ {
        return lex_quoted_literal(code, chars, idx, loc, quote_mode, out, sink);
    }
    if is_literal_prefix(ch, chars, idx) {
        let q_idx = if chars.get(idx + 1).is_some_and(|p| p.1 == DQ || p.1 == SQ) {
            idx + 1
        } else {
            idx + 2
        };
        return lex_quoted_literal(code, chars, q_idx, loc, quote_mode, out, sink);
    }

    // General COBOL word / numeric token.
    let mut end_idx = idx + 1;
    while let Some(&(_, c)) = chars.get(end_idx) {
        if c.is_ascii_whitespace() || matches!(c, '(' | ')' | ':' | ',' | ';' | DQ | SQ) {
            break;
        }
        if c == '=' && chars.get(end_idx + 1).map(|p| p.1) == Some('=') {
            break;
        }
        if c == '.' && is_period_boundary(chars, end_idx + 1) {
            break;
        }
        end_idx += 1;
    }
    let end_byte = chars.get(end_idx).map_or(code.len(), |p| p.0);
    let text = code.get(loc.byte_pos..end_byte).unwrap_or("");
    out.push(make_tok(
        text,
        PpTokenKind::Word,
        loc,
        end_byte - loc.byte_pos,
    ));
    end_idx
}

/// Returns `true` if `chars[next_idx..]` terminates a separator period (EOF, whitespace, `,`, `;`, or `==`).
///
/// # Arguments
///
/// * `chars` - `(byte_offset, char)` pairs of the current line.
/// * `next_idx` - Index immediately following `.`.
#[must_use]
fn is_period_boundary(chars: &[(usize, char)], next_idx: usize) -> bool {
    let mut k = next_idx;
    while chars.get(k).map(|p| p.1) == Some('.') {
        k += 1;
    }
    match chars.get(k).map(|p| p.1) {
        None | Some(',' | ';') => true,
        Some(c) if c.is_ascii_whitespace() => true,
        Some('=') => chars.get(k + 1).map(|p| p.1) == Some('='),
        Some(_) => false,
    }
}

/// Checks if `chars[idx..]` begins a `X"`, `Z"`, `N"`, `U"`, `B"`, `H"`, `NX"`, `UX"`, or `BX"` literal.
///
/// # Arguments
///
/// * `first_ch` - Character at `chars[idx]`.
/// * `chars` - Character slice.
/// * `idx` - Candidate prefix index.
#[must_use]
fn is_literal_prefix(first_ch: char, chars: &[(usize, char)], idx: usize) -> bool {
    let c0 = first_ch.to_ascii_uppercase();
    let Some(c1) = chars.get(idx + 1).map(|p| p.1) else {
        return false;
    };
    if matches!(c0, 'X' | 'Z' | 'N' | 'U' | 'B' | 'H' | 'L') && (c1 == DQ || c1 == SQ) {
        return true;
    }
    let c1_up = c1.to_ascii_uppercase();
    let c2 = chars.get(idx + 2).map(|p| p.1);
    (matches!((c0, c1_up), ('N' | 'U' | 'B', 'X')) || (c0, c1_up) == ('N', 'C'))
        && matches!(c2, Some(DQ | SQ))
}

/// Lexes a string literal whose opening quote is at `quote_idx`.
///
/// # Arguments
///
/// * `code` - Full line string.
/// * `chars` - Character index list.
/// * `quote_idx` - Index of opening `"` or `'`.
/// * `loc` - Token location metadata.
/// * `quote_mode` - Active [`QuoteDiagMode`] governing unclosed-quote error emission.
/// * `out` - Output token list.
/// * `sink` - Diagnostic sink.
fn lex_quoted_literal(
    code: &str,
    chars: &[(usize, char)],
    quote_idx: usize,
    loc: TokenLocCtx,
    quote_mode: QuoteDiagMode,
    out: &mut Vec<PpToken>,
    sink: &mut DiagnosticSink,
) -> usize {
    let delim = chars.get(quote_idx).map_or(DQ, |p| p.1);
    let mut i = quote_idx + 1;
    let mut closed = false;
    while let Some(&(_, c)) = chars.get(i) {
        if c == delim {
            if chars.get(i + 1).map(|p| p.1) == Some(delim) {
                i += 2;
                continue;
            }
            i += 1;
            closed = true;
            break;
        }
        i += 1;
    }
    let end_byte = chars.get(i).map_or(code.len(), |p| p.0);
    let tok_span = sub_span(
        loc.base_span,
        loc.byte_pos,
        end_byte.saturating_sub(loc.byte_pos),
    );
    if !closed && quote_mode == QuoteDiagMode::ReportUnclosed {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0002Lexical,
            Some(tok_span),
            format!("unterminated string literal (missing closing `{delim}`)"),
        ));
    }
    let text = code.get(loc.byte_pos..end_byte).unwrap_or("");
    out.push(PpToken {
        text: String::from(text),
        kind: PpTokenKind::StringLiteral,
        zone: loc.zone,
        spacing: loc.spacing,
        span: tok_span,
    });
    i
}

/// Constructs a [`PpToken`] with an offset-adjusted [`SourceSpan`].
///
/// # Arguments
///
/// * `text` - Token text.
/// * `kind` - Token [`PpTokenKind`].
/// * `loc` - Token location metadata.
/// * `byte_len` - Token byte length.
#[must_use]
fn make_tok(text: &str, kind: PpTokenKind, loc: TokenLocCtx, byte_len: usize) -> PpToken {
    PpToken {
        text: String::from(text),
        kind,
        zone: loc.zone,
        spacing: loc.spacing,
        span: sub_span(loc.base_span, loc.byte_pos, byte_len),
    }
}

/// Computes a child [`SourceSpan`] inside `base_span`.
///
/// # Arguments
///
/// * `base_span` - Parent line span.
/// * `rel_byte` - Relative starting byte offset.
/// * `byte_len` - Slice byte length.
#[must_use]
fn sub_span(base_span: SourceSpan, rel_byte: usize, byte_len: usize) -> SourceSpan {
    let add_off = u32::try_from(rel_byte).unwrap_or(0);
    let len_u32 = u32::try_from(byte_len).unwrap_or(0);
    SourceSpan::new(
        base_span.file_id,
        ByteOffset::new(base_span.start.as_u32().saturating_add(add_off)),
        ByteLength::new(len_u32),
        base_span.expansion_id,
    )
}

/// Parses `[LEADING|TRAILING] {==...== | operand} BY {==...== | operand}` clauses from `tokens`.
///
/// # Arguments
///
/// * `tokens` - Slice of tokens inside a `REPLACING` or `REPLACE` clause (excluding trailing `.`).
/// * `err_span` - Fallback [`SourceSpan`] for syntax diagnostics.
/// * `sink` - [`DiagnosticSink`] receiving malformed clause errors.
#[must_use]
pub fn parse_replacing_clauses(
    tokens: &[PpToken],
    err_span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> Vec<ReplacementRule> {
    parse_replacing_clauses_with_mode(
        tokens,
        err_span,
        PartialReplaceLiteralMode::SkipSameLength,
        sink,
    )
}

/// Parses `REPLACING` / `REPLACE` clauses enforcing `lit_mode` for literal `LEADING` / `TRAILING` operands.
///
/// # Arguments
///
/// * `tokens` - Slice of tokens inside a `REPLACING` or `REPLACE` clause (excluding trailing `.`).
/// * `err_span` - Fallback [`SourceSpan`] for syntax diagnostics.
/// * `lit_mode` - [`PartialReplaceLiteralMode`] governing string literals in partial replacement.
/// * `sink` - [`DiagnosticSink`] receiving malformed clause diagnostics.
#[must_use]
pub fn parse_replacing_clauses_with_mode(
    tokens: &[PpToken],
    err_span: SourceSpan,
    lit_mode: PartialReplaceLiteralMode,
    sink: &mut DiagnosticSink,
) -> Vec<ReplacementRule> {
    parse_replacing_clauses_checked(tokens, err_span, lit_mode, sink).0
}

/// Parses `REPLACING` / `REPLACE` clauses and returns `(rules, had_syntax_error)`.
///
/// # Arguments
///
/// * `tokens` - Slice of tokens inside a `REPLACING` or `REPLACE` clause (excluding trailing `.`).
/// * `err_span` - Fallback [`SourceSpan`] for syntax diagnostics.
/// * `lit_mode` - [`PartialReplaceLiteralMode`] governing string literals in partial replacement.
/// * `sink` - [`DiagnosticSink`] receiving malformed clause diagnostics.
#[must_use]
pub(crate) fn parse_replacing_clauses_checked(
    tokens: &[PpToken],
    err_span: SourceSpan,
    lit_mode: PartialReplaceLiteralMode,
    sink: &mut DiagnosticSink,
) -> (Vec<ReplacementRule>, bool) {
    let mut rules = Vec::new();
    let mut pos = 0_usize;
    if tokens.iter().all(|t| t.kind == PpTokenKind::SeparatorPunct) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(err_span),
            String::from("expected pattern after `REPLACING`"),
        ));
        return (rules, true);
    }

    let mut had_syntax_error = false;
    while let Some(tok) = tokens.get(pos) {
        if tok.kind == PpTokenKind::SeparatorPunct {
            pos += 1;
            continue;
        }
        let mut kind = ReplacementPatternKind::FullSequence;
        if tok.text.eq_ignore_ascii_case("LEADING") {
            kind = ReplacementPatternKind::LeadingWordPrefix;
            pos += 1;
        } else if tok.text.eq_ignore_ascii_case("TRAILING") {
            kind = ReplacementPatternKind::TrailingWordSuffix;
            pos += 1;
        }
        pos = skip_separator_punct(tokens, pos);
        let lhs_is_pseudo = tokens
            .get(pos)
            .is_some_and(|t| t.kind == PpTokenKind::PseudoDelimiter);

        let Some((lhs_tokens, after_lhs)) = take_replacing_operand(tokens, pos) else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(tokens.get(pos).map_or(err_span, |t| t.span)),
                String::from("malformed REPLACING pattern operand"),
            ));
            had_syntax_error = true;
            break;
        };
        pos = skip_separator_punct(tokens, after_lhs);

        let Some(by_tok) = tokens.get(pos) else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(lhs_tokens.last().map_or(err_span, |t| t.span)),
                String::from("expected `BY` in REPLACING clause"),
            ));
            had_syntax_error = true;
            break;
        };
        if !by_tok.text.eq_ignore_ascii_case("BY") {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(by_tok.span),
                format!("expected `BY` in REPLACING clause, found `{}`", by_tok.text),
            ));
            had_syntax_error = true;
            break;
        }
        pos = skip_separator_punct(tokens, pos + 1);
        let rhs_is_pseudo = tokens
            .get(pos)
            .is_some_and(|t| t.kind == PpTokenKind::PseudoDelimiter);

        let Some((rhs_tokens, after_rhs)) = take_replacing_operand(tokens, pos) else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(tokens.get(pos).map_or(err_span, |t| t.span)),
                String::from("malformed REPLACING target after `BY`"),
            ));
            had_syntax_error = true;
            break;
        };
        pos = after_rhs;

        if let Some(rule) = finalize_replacing_rule(
            kind,
            (lhs_is_pseudo, &lhs_tokens),
            (rhs_is_pseudo, rhs_tokens),
            lit_mode,
            err_span,
            sink,
        ) {
            rules.push(rule);
        } else {
            had_syntax_error = true;
        }
    }
    (rules, had_syntax_error)
}

/// Advances `pos` past any [`PpTokenKind::SeparatorPunct`] tokens in `tokens`.
///
/// # Arguments
///
/// * `tokens` - Token slice.
/// * `pos` - Starting index.
#[must_use]
fn skip_separator_punct(tokens: &[PpToken], mut pos: usize) -> usize {
    while tokens
        .get(pos)
        .is_some_and(|t| t.kind == PpTokenKind::SeparatorPunct)
    {
        pos += 1;
    }
    pos
}

/// Validates and builds one [`ReplacementRule`] from parsed LHS/RHS operands.
///
/// # Arguments
///
/// * `kind` - Initial [`ReplacementPatternKind`].
/// * `lhs` - `(lhs_is_pseudo, lhs_tokens)` pair.
/// * `rhs` - `(rhs_is_pseudo, rhs_tokens)` pair.
/// * `lit_mode` - Active [`PartialReplaceLiteralMode`].
/// * `err_span` - Fallback diagnostic span.
/// * `sink` - Diagnostic sink.
fn finalize_replacing_rule(
    mut kind: ReplacementPatternKind,
    lhs: (bool, &[PpToken]),
    rhs: (bool, Vec<PpToken>),
    lit_mode: PartialReplaceLiteralMode,
    err_span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> Option<ReplacementRule> {
    let (lhs_is_pseudo, lhs_tokens) = lhs;
    let (rhs_is_pseudo, rhs_tokens) = rhs;
    if kind != ReplacementPatternKind::FullSequence
        && !validate_partial_replacing_pair(
            &mut kind,
            (lhs_is_pseudo, lhs_tokens),
            (rhs_is_pseudo, &rhs_tokens),
            lit_mode,
            sink,
        )
    {
        return None;
    }

    let pattern: Vec<String> = lhs_tokens
        .iter()
        .filter(|t| t.kind != PpTokenKind::SeparatorPunct)
        .map(canonical_match_text)
        .collect();
    if pattern.is_empty() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(err_span),
            String::from("empty pseudo-text pattern `====` is not allowed on LHS of REPLACING"),
        ));
        return None;
    }
    Some(ReplacementRule {
        kind,
        pattern,
        replacement: rhs_tokens,
    })
}

/// Validates `LEADING` / `TRAILING` operands and applies `PartialReplaceLiteralMode`.
///
/// # Arguments
///
/// * `kind` - Mutable [`ReplacementPatternKind`].
/// * `lhs` - `(lhs_is_pseudo, lhs_tokens)` pair.
/// * `rhs` - `(rhs_is_pseudo, rhs_tokens)` pair.
/// * `lit_mode` - Active [`PartialReplaceLiteralMode`].
/// * `sink` - Diagnostic sink.
fn validate_partial_replacing_pair(
    kind: &mut ReplacementPatternKind,
    lhs: (bool, &[PpToken]),
    rhs: (bool, &[PpToken]),
    lit_mode: PartialReplaceLiteralMode,
    sink: &mut DiagnosticSink,
) -> bool {
    let (lhs_is_pseudo, lhs_tokens) = lhs;
    let (rhs_is_pseudo, rhs_tokens) = rhs;
    let mut ok = true;
    let mut used_literal = false;

    if !lhs_is_pseudo {
        let err_span_lhs = lhs_tokens.first().map(|t| t.span);
        let lhs_lit = lhs_tokens
            .first()
            .filter(|t| t.kind == PpTokenKind::StringLiteral);
        if let Some(lt) = lhs_lit {
            used_literal = true;
            let inner = lt.text.trim_matches(DQ).trim_matches(SQ);
            if inner.is_empty() || inner.trim() != inner {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(lt.span),
                    String::from("invalid partial replacement string literal pattern"),
                ));
                ok = false;
            } else {
                emit_partial_literal_disposition(lit_mode, lt.span, sink);
            }
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                err_span_lhs,
                String::from("partial replacement source must be pseudo-text or string literal"),
            ));
            ok = false;
        }
    }

    if !rhs_is_pseudo {
        let err_span_rhs = rhs_tokens.first().map(|t| t.span);
        let is_spaces_kw = rhs_tokens.len() == 1
            && rhs_tokens.first().is_some_and(|rt| {
                rt.kind == PpTokenKind::Word
                    && matches!(rt.text.to_ascii_uppercase().as_str(), "SPACE" | "SPACES")
            });
        let rhs_lit = rhs_tokens
            .first()
            .filter(|rt| rt.kind == PpTokenKind::StringLiteral);
        if let Some(rt) = rhs_lit {
            used_literal = true;
            let inner = rt.text.trim_matches(DQ).trim_matches(SQ);
            if !inner.trim().is_empty() && inner.trim() != inner {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(rt.span),
                    String::from("invalid partial replacement target literal with spaces"),
                ));
                ok = false;
            } else {
                emit_partial_literal_disposition(lit_mode, rt.span, sink);
            }
        } else if !is_spaces_kw {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                err_span_rhs,
                String::from(
                    "partial replacement target must be pseudo-text, literal, or `SPACES`",
                ),
            ));
            ok = false;
        }
    }

    if ok && used_literal && lit_mode == PartialReplaceLiteralMode::SkipSameLength {
        *kind = match *kind {
            ReplacementPatternKind::LeadingWordPrefix => {
                ReplacementPatternKind::LeadingWordPrefixSkipSame
            }
            _ => ReplacementPatternKind::TrailingWordSuffixSkipSame,
        };
    }
    ok
}

/// Emits any configured diagnostic for a string literal in `LEADING` / `TRAILING`.
///
/// # Arguments
///
/// * `lit_mode` - Active [`PartialReplaceLiteralMode`].
/// * `span` - Literal token span.
/// * `sink` - Diagnostic sink.
fn emit_partial_literal_disposition(
    lit_mode: PartialReplaceLiteralMode,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    match lit_mode {
        PartialReplaceLiteralMode::SkipSameLength | PartialReplaceLiteralMode::DefaultOk => {}
        PartialReplaceLiteralMode::Error => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                String::from("partial replacing with literal used"),
            ));
        }
        PartialReplaceLiteralMode::Unconformable => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                String::from("partial replacing with literal does not conform to active dialect"),
            ));
        }
        PartialReplaceLiteralMode::Warning => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from("partial replacing with literal used"),
            ));
        }
    }
}

/// Extracts a `== ... ==` pseudo-text operand or a single/qualified COBOL operand starting at `pos`.
///
/// # Arguments
///
/// * `tokens` - Clause token slice.
/// * `pos` - Starting token index.
#[must_use]
fn take_replacing_operand(tokens: &[PpToken], pos: usize) -> Option<(Vec<PpToken>, usize)> {
    let first = tokens.get(pos)?;
    if first.kind == PpTokenKind::PseudoDelimiter {
        let mut cursor = pos + 1;
        let mut body = Vec::new();
        while let Some(tok) = tokens.get(cursor) {
            if tok.kind == PpTokenKind::PseudoDelimiter {
                return Some((body, cursor + 1));
            }
            body.push(tok.clone());
            cursor += 1;
        }
        return None;
    }
    if first.kind == PpTokenKind::Word
        && matches!(first.text.to_ascii_uppercase().as_str(), "BY" | "REPLACING")
    {
        return None;
    }

    // Single literal or potentially `IN`/`OF`-qualified / subscripted identifier before `BY` or next operand.
    let mut out = vec![first.clone()];
    let mut cursor = pos + 1;
    if first.kind == PpTokenKind::Word {
        while let Some(next) = tokens.get(cursor) {
            if next.text.eq_ignore_ascii_case("IN") || next.text.eq_ignore_ascii_case("OF") {
                let qual = tokens.get(cursor + 1)?;
                if qual.kind != PpTokenKind::Word
                    || !qual.text.bytes().any(|b| b.is_ascii_alphabetic())
                    || matches!(qual.text.to_ascii_uppercase().as_str(), "BY" | "REPLACING")
                {
                    return None;
                }
                out.push(next.clone());
                out.push(qual.clone());
                cursor += 2;
            } else if next.kind == PpTokenKind::LParen {
                let mut depth = 1_usize;
                out.push(next.clone());
                cursor += 1;
                while depth > 0 {
                    let inner = tokens.get(cursor)?;
                    if inner.kind == PpTokenKind::LParen {
                        depth += 1;
                    } else if inner.kind == PpTokenKind::RParen {
                        depth -= 1;
                    }
                    out.push(inner.clone());
                    cursor += 1;
                }
            } else {
                break;
            }
        }
    }
    Some((out, cursor))
}

/// Applies `rules` in strict declaration order across `input` tokens (`first matching rule wins`).
///
/// # Arguments
///
/// * `input` - Input [`PpToken`] sequence.
/// * `rules` - Ordered [`ReplacementRule`] list.
#[must_use]
pub fn apply_replacement_rules(input: &[PpToken], rules: &[ReplacementRule]) -> Vec<PpToken> {
    if rules.is_empty() {
        return input.to_vec();
    }
    let mut out = Vec::with_capacity(input.len());
    let mut idx = 0_usize;
    let mut carry_spacing: Option<SpacingHint> = None;

    while let Some(cur_tok) = input.get(idx) {
        let mut matched = false;
        for rule in rules {
            if let Some((consumed, produced)) = try_apply_single_rule(cur_tok, input, idx, rule) {
                if produced.is_empty() {
                    carry_spacing = Some(
                        carry_spacing
                            .map_or(cur_tok.spacing, |c| wider_spacing(c, cur_tok.spacing)),
                    );
                } else {
                    for (p_idx, mut tok) in produced.into_iter().enumerate() {
                        if p_idx == 0
                            && let Some(carried) = carry_spacing.take()
                        {
                            tok.spacing = wider_spacing(carried, tok.spacing);
                        }
                        push_coalescing_tight_word(&mut out, tok);
                    }
                }
                idx += consumed;
                matched = true;
                break;
            }
        }
        if !matched {
            let mut tok = cur_tok.clone();
            if let Some(carried) = carry_spacing.take() {
                tok.spacing = wider_spacing(carried, tok.spacing);
            }
            push_coalescing_tight_word(&mut out, tok);
            idx += 1;
        }
    }
    out
}

/// Selects the wider [`SpacingHint`] (`Newline` > `Space` > `Tight`) when an empty replacement drops tokens.
///
/// # Arguments
///
/// * `prior` - Carried [`SpacingHint`] from an erased token sequence.
/// * `current` - [`SpacingHint`] of the surviving token.
#[must_use]
const fn wider_spacing(prior: SpacingHint, current: SpacingHint) -> SpacingHint {
    match (prior, current) {
        (SpacingHint::Newline, _) | (_, SpacingHint::Newline) => SpacingHint::Newline,
        (SpacingHint::Space, _) | (_, SpacingHint::Space) => SpacingHint::Space,
        (SpacingHint::Tight, SpacingHint::Tight) => SpacingHint::Tight,
    }
}

/// Appends `tok` to `out`, concatenating adjacent `SpacingHint::Tight` `Word` stems (`:TAG:-VAR` -> `NEW-VAR`).
///
/// # Arguments
///
/// * `out` - Output token buffer.
/// * `tok` - Next token to append.
fn push_coalescing_tight_word(out: &mut Vec<PpToken>, tok: PpToken) {
    if tok.kind == PpTokenKind::Word
        && tok.spacing == SpacingHint::Tight
        && let Some(prev) = out.last_mut()
        && prev.kind == PpTokenKind::Word
    {
        prev.text.push_str(&tok.text);
        return;
    }
    out.push(tok);
}

/// Attempts to match `rule` at `input[start_idx]`, returning `(tokens_consumed, replacement_tokens)`.
///
/// # Arguments
///
/// * `first_tok` - Token at `input[start_idx]`.
/// * `input` - Input token slice.
/// * `start_idx` - Candidate match index.
/// * `rule` - Substitution rule to test.
#[must_use]
fn try_apply_single_rule(
    first_tok: &PpToken,
    input: &[PpToken],
    start_idx: usize,
    rule: &ReplacementRule,
) -> Option<(usize, Vec<PpToken>)> {
    if first_tok.kind == PpTokenKind::SeparatorPunct {
        return None;
    }

    match rule.kind {
        ReplacementPatternKind::FullSequence => {
            if rule.pattern.is_empty() {
                return None;
            }
            let mut cursor = start_idx;
            for pat_word in &rule.pattern {
                while input
                    .get(cursor)
                    .is_some_and(|t| t.kind == PpTokenKind::SeparatorPunct && cursor > start_idx)
                {
                    cursor += 1;
                }
                let candidate = input.get(cursor)?;
                if !token_matches_pattern_word(candidate, input, cursor, pat_word) {
                    return None;
                }
                cursor += 1;
            }
            let mut repl = Vec::with_capacity(rule.replacement.len());
            for (r_idx, r_tok) in rule.replacement.iter().enumerate() {
                let mut cloned = r_tok.clone();
                if r_idx == 0 {
                    cloned.spacing = first_tok.spacing;
                    cloned.zone = first_tok.zone;
                }
                repl.push(cloned);
            }
            Some((cursor - start_idx, repl))
        }
        ReplacementPatternKind::LeadingWordPrefix
        | ReplacementPatternKind::LeadingWordPrefixSkipSame => {
            if first_tok.kind != PpTokenKind::Word {
                return None;
            }
            let prefix = strip_affix_quotes(rule.pattern.first()?);
            let upper_word = first_tok.text.to_ascii_uppercase();
            let suffix = upper_word.strip_prefix(&prefix)?;
            if rule.kind == ReplacementPatternKind::LeadingWordPrefixSkipSame && suffix.is_empty() {
                return None;
            }
            let repl_prefix = join_affix_replacement(&rule.replacement);
            let new_text = format!("{repl_prefix}{suffix}");
            if new_text.is_empty() {
                return Some((1, Vec::new()));
            }
            let mut updated = first_tok.clone();
            updated.text = new_text;
            Some((1, vec![updated]))
        }
        ReplacementPatternKind::TrailingWordSuffix
        | ReplacementPatternKind::TrailingWordSuffixSkipSame => {
            if first_tok.kind != PpTokenKind::Word {
                return None;
            }
            let suffix = strip_affix_quotes(rule.pattern.first()?);
            let upper_word = first_tok.text.to_ascii_uppercase();
            let stem = upper_word.strip_suffix(&suffix)?;
            if rule.kind == ReplacementPatternKind::TrailingWordSuffixSkipSame && stem.is_empty() {
                return None;
            }
            let repl_suffix = join_affix_replacement(&rule.replacement);
            let new_text = format!("{stem}{repl_suffix}");
            if new_text.is_empty() {
                return Some((1, Vec::new()));
            }
            let mut updated = first_tok.clone();
            updated.text = new_text;
            Some((1, vec![updated]))
        }
    }
}

/// Checks whether `candidate` at `input[cursor]` matches `pat_word` (supporting case-insensitive
/// partial-word string literal tags when `Tight`-adjacent to a [`PpTokenKind::Word`]).
///
/// # Arguments
///
/// * `candidate` - Candidate token in `input`.
/// * `input` - Full input token slice.
/// * `cursor` - Index of `candidate` in `input`.
/// * `pat_word` - Canonical pattern word from [`ReplacementRule::pattern`].
#[must_use]
fn token_matches_pattern_word(
    candidate: &PpToken,
    input: &[PpToken],
    cursor: usize,
    pat_word: &str,
) -> bool {
    if canonical_match_text(candidate) == pat_word {
        return true;
    }
    if candidate.kind == PpTokenKind::StringLiteral
        && (pat_word.starts_with(DQ) || pat_word.starts_with(SQ))
    {
        let tight_before = candidate.spacing == SpacingHint::Tight
            && cursor > 0
            && input
                .get(cursor - 1)
                .is_some_and(|p| p.kind == PpTokenKind::Word);
        let tight_after = input
            .get(cursor + 1)
            .is_some_and(|n| n.spacing == SpacingHint::Tight && n.kind == PpTokenKind::Word);
        if tight_before || tight_after {
            let cand_inner = candidate.text.trim_matches(DQ).trim_matches(SQ);
            let pat_inner = pat_word.trim_matches(DQ).trim_matches(SQ);
            return cand_inner.eq_ignore_ascii_case(pat_inner);
        }
    }
    false
}

/// Computes canonical text-word comparison key for `tok`.
///
/// # Arguments
///
/// * `tok` - Preprocessor token to normalize.
#[must_use]
fn canonical_match_text(tok: &PpToken) -> String {
    if tok.kind == PpTokenKind::StringLiteral {
        tok.text.clone()
    } else {
        tok.text.to_ascii_uppercase()
    }
}

/// Strips optional surrounding quotes on `LEADING` / `TRAILING` partial-word patterns.
///
/// # Arguments
///
/// * `raw` - Raw pattern string.
#[must_use]
fn strip_affix_quotes(raw: &str) -> String {
    raw.trim_matches(DQ).trim_matches(SQ).to_ascii_uppercase()
}

/// Concatenates replacement tokens for `LEADING` / `TRAILING` partial-word substitution.
///
/// # Arguments
///
/// * `tokens` - Replacement token slice.
#[must_use]
fn join_affix_replacement(tokens: &[PpToken]) -> String {
    let mut buf = String::new();
    for tok in tokens {
        let stripped = tok.text.trim_matches(DQ).trim_matches(SQ);
        if tok.kind == PpTokenKind::Word
            && matches!(stripped.to_ascii_uppercase().as_str(), "SPACE" | "SPACES")
        {
            continue;
        }
        if tok.kind == PpTokenKind::StringLiteral && stripped.chars().all(|c| c == ' ') {
            continue;
        }
        buf.push_str(stripped);
    }
    buf
}
