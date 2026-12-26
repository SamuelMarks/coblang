//! Cohesive `usage_and_bytecode` submodule for `picture`.

use super::scanner_and_rules::{combine_picture_and_usage, resolve_pictureless_usage};
use super::{
    CompXUsageVariant, ElementaryClauses, MAX_EXPANDED_PICTURE_LEN, NE_REP_FIXED_CUR,
    NE_REP_FLOAT_9, NE_REP_Z_CUR, NE_REP_Z_STAR, NE_SEEN_9, NE_SEEN_DEC, NE_SEEN_FLOAT_CUR,
    NE_SEEN_SIMPLE_INS, NE_SEEN_STAR, NE_SEEN_TRAIL_CUR, NE_SEEN_Z, PIC_9, PIC_A, PIC_BIT, PIC_DEC,
    PIC_L, PIC_L_BAD_POS, PIC_N, PIC_NUM_EDIT, PIC_S, PIC_SIGN, PIC_SIMPLE_INS, PIC_U, PIC_X,
    ParsedPicture, PicCharEnv, PicScanState, PicVariableLength, PictureContext, PictureFlavor,
    SuppressionSymbol, parse_picture_string,
};
use coblang_common::{DigitCount, ScaleFactor, SourceSpan};
use coblang_diag::{
    BinaryByteOrder, BinarySizePolicy, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    WarningGroup,
};
use coblang_hir::{
    BinaryEndianness, HirType, JustifiedSpec, PicEditOp, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    Cobol60ClassKind, Cobol60EditKind, Cobol60ElementarySpec, Cobol60PointDirection,
    Cobol60PointUnit, Cobol60SignPresence, Cobol60SizeUnit, DecimalPointKind, UsageKind,
};

/// Checks `Z` or `*` suppression ordering rules during numeric-edited validation.
///
/// # Arguments
///
/// * `symbol` - Suppression fill symbol (`Z` vs `*`).
/// * `flags` - Mutable `NE_*` bitmask.
/// * `span` - `PICTURE` clause span.
/// * `sink` - Diagnostic sink.
pub(super) fn check_suppression_op(
    symbol: SuppressionSymbol,
    flags: &mut u16,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let (this_bit, other_bit) = match symbol {
        SuppressionSymbol::Asterisk => (NE_SEEN_STAR, NE_SEEN_Z),
        SuppressionSymbol::SpaceZ => (NE_SEEN_Z, NE_SEEN_STAR),
    };
    *flags |= this_bit;
    if (*flags & other_bit) != 0 && (*flags & NE_REP_Z_STAR) == 0 {
        *flags |= NE_REP_Z_STAR;
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("cannot combine `Z` and `*` in PICTURE string"),
        ));
    }
    if (*flags & NE_SEEN_FLOAT_CUR) != 0
        && (*flags & NE_SEEN_DEC) == 0
        && (*flags & NE_REP_Z_CUR) == 0
    {
        *flags |= NE_REP_Z_CUR;
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("`Z` or `*` before decimal point cannot follow floating currency"),
        ));
    }
}

/// Validates numeric-edited symbol ordering, mutually exclusive suppression/sign sets, and currency placement.
///
/// # Arguments
///
/// * `ops` - Compiled [`PicEditOp`] sequence.
/// * `env` - Precomputed per-string counts.
/// * `span` - `PICTURE` clause span.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_numeric_edited_ops(
    ops: &[PicEditOp],
    env: &PicCharEnv,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let multi_cnt =
        u8::from(env.total_plus > 1) + u8::from(env.total_minus > 1) + u8::from(env.total_cur > 1);
    if env.distinct_cur > 1 || multi_cnt > 1 || (env.total_plus > 0 && env.total_minus > 0) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("conflicting `+`, `-`, or currency repetition in PICTURE string"),
        ));
        return;
    }
    let mut flags: u16 = 0;
    for op in ops {
        match op {
            PicEditOp::ZeroSuppressSpace => {
                check_suppression_op(SuppressionSymbol::SpaceZ, &mut flags, span, sink);
            }
            PicEditOp::ZeroSuppressAsterisk => {
                check_suppression_op(SuppressionSymbol::Asterisk, &mut flags, span, sink);
            }
            PicEditOp::DigitSlot => {
                flags |= NE_SEEN_9;
                if (flags & NE_SEEN_TRAIL_CUR) != 0 && (flags & NE_REP_FIXED_CUR) == 0 {
                    flags |= NE_REP_FIXED_CUR;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("`9` cannot follow trailing currency symbol in PICTURE"),
                    ));
                }
            }
            PicEditOp::ImpliedDecimal | PicEditOp::InsertDecimalPoint => flags |= NE_SEEN_DEC,
            PicEditOp::FloatingSignPlus
            | PicEditOp::FloatingSignMinus
            | PicEditOp::FloatingCurrency(_)
            | PicEditOp::FloatingCurrencyPrefixByte(_) => {
                if matches!(
                    op,
                    PicEditOp::FloatingCurrency(_) | PicEditOp::FloatingCurrencyPrefixByte(_)
                ) {
                    flags |= NE_SEEN_FLOAT_CUR;
                }
                if (flags & NE_SEEN_9) != 0 && (flags & NE_REP_FLOAT_9) == 0 {
                    flags |= NE_REP_FLOAT_9;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("floating sign or currency symbol cannot follow `9`"),
                    ));
                }
            }
            PicEditOp::InsertBlank | PicEditOp::InsertZero | PicEditOp::InsertSlash => {
                flags |= NE_SEEN_SIMPLE_INS;
                if (flags & NE_SEEN_TRAIL_CUR) != 0 && (flags & NE_REP_FIXED_CUR) == 0 {
                    flags |= NE_REP_FIXED_CUR;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("`B`, `0`, or `/` cannot follow trailing currency symbol"),
                    ));
                }
            }
            PicEditOp::FixedCurrency(_) => {
                if (flags & (NE_SEEN_9 | NE_SEEN_Z | NE_SEEN_STAR)) != 0 {
                    flags |= NE_SEEN_TRAIL_CUR;
                } else if (flags & NE_SEEN_SIMPLE_INS) != 0 && (flags & NE_REP_FIXED_CUR) == 0 {
                    flags |= NE_REP_FIXED_CUR;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("leading currency symbol cannot follow `B`, `0`, or `/`"),
                    ));
                }
            }
            _ => {}
        }
    }
}

impl PicScanState {
    /// Returns `true` if any bit in `mask` is set.
    ///
    /// # Arguments
    ///
    /// * `mask` - `PIC_*` bitmask to test.
    #[must_use]
    pub(super) const fn has(&self, mask: u16) -> bool {
        (self.flags & mask) != 0
    }

    /// Sets `mask` bits in `self.flags`.
    ///
    /// # Arguments
    ///
    /// * `mask` - `PIC_*` bitmask to set.
    pub(super) const fn set(&mut self, mask: u16) {
        self.flags |= mask;
    }

    /// Increments `frac_digits` if past decimal point, else `int_digits`.
    pub(super) const fn add_digit_slot(&mut self) {
        if self.has(PIC_DEC) {
            self.frac_digits += 1;
        } else {
            self.int_digits += 1;
        }
    }
}

/// Processes one character in an expanded `PICTURE` string.
///
/// # Arguments
///
/// * `raw_c` - Raw character from expanded `PICTURE` string.
/// * `idx` - Character index.
/// * `env` - Precomputed [`PicCharEnv`].
/// * `st` - Mutable scan state.
/// * `sink` - Diagnostic sink.
pub(super) fn scan_single_pic_char(
    raw_c: char,
    idx: usize,
    env: &PicCharEnv,
    st: &mut PicScanState,
    sink: &mut DiagnosticSink,
) {
    if env.ctx.lookup_currency(raw_c).is_some() {
        scan_sign_or_currency_char(raw_c, idx, env, st, sink);
        return;
    }
    let c = raw_c.to_ascii_uppercase();
    match c {
        'S' => {
            if idx != 0 {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    String::from("`S` may only appear once as the first character of PICTURE"),
                ));
            }
            st.set(PIC_S | PIC_SIGN);
        }
        'V' => {
            if st.has(PIC_DEC) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    String::from("multiple decimal points (`V`/`.`) in PICTURE"),
                ));
            }
            st.set(PIC_DEC);
            st.ops.push(PicEditOp::ImpliedDecimal);
        }
        'P' => scan_p_scaling(env.span, st, sink),
        '9' => {
            st.set(PIC_9);
            st.display_len += 1;
            st.add_digit_slot();
            st.ops.push(PicEditOp::DigitSlot);
        }
        'A' | 'X' | 'N' | 'U' | '1' => {
            let (flag, op) = match c {
                'A' => (PIC_A, PicEditOp::AlphaSlot),
                'X' => (PIC_X, PicEditOp::AnyCharSlot),
                'N' => (PIC_N, PicEditOp::NationalSlot),
                'U' => (PIC_U, PicEditOp::Utf8Slot),
                _ => (PIC_BIT, PicEditOp::BitSlot),
            };
            st.set(flag);
            st.display_len += 1;
            st.ops.push(op);
        }
        'Z' | '*' => {
            st.set(PIC_NUM_EDIT);
            st.display_len += 1;
            st.add_digit_slot();
            st.ops.push(if c == 'Z' {
                PicEditOp::ZeroSuppressSpace
            } else {
                PicEditOp::ZeroSuppressAsterisk
            });
        }
        'B' | '0' | '/' => {
            st.set(PIC_SIMPLE_INS);
            st.display_len += 1;
            st.ops.push(match c {
                'B' => PicEditOp::InsertBlank,
                '0' => PicEditOp::InsertZero,
                _ => PicEditOp::InsertSlash,
            });
        }
        'L' => {
            if idx != 0 {
                st.set(PIC_L_BAD_POS);
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    String::from("L must be at start of PICTURE string"),
                ));
                if st.has(PIC_A | PIC_X) {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(env.span),
                        String::from("L cannot follow A or X"),
                    ));
                }
            }
            st.set(PIC_L);
        }
        _ => scan_sign_or_currency_char(raw_c, idx, env, st, sink),
    }
}

/// Processes `'P'` scaling position inside `PICTURE`.
///
/// # Arguments
///
/// * `span` - Clause span.
/// * `st` - Mutable scan state.
/// * `sink` - Diagnostic sink.
pub(super) fn scan_p_scaling(span: SourceSpan, st: &mut PicScanState, sink: &mut DiagnosticSink) {
    if st.has(PIC_DEC) {
        if st.frac_digits == 0
            && (st.leading_p == 0 || st.ops.last() == Some(&PicEditOp::ScalingPosition))
        {
            st.leading_p = st.leading_p.saturating_add(1);
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("`P` must be at start or end of PICTURE string"),
            ));
        }
    } else if st.int_digits > 0 {
        st.trailing_p = st.trailing_p.saturating_add(1);
    } else {
        st.set(PIC_DEC);
        st.leading_p = st.leading_p.saturating_add(1);
    }
    st.ops.push(PicEditOp::ScalingPosition);
}

/// Processes `.`/`,`/`+`/`-`/currency/invalid characters in `PICTURE`.
///
/// # Arguments
///
/// * `raw_c` - Raw character from expanded `PICTURE` string.
/// * `idx` - Character index.
/// * `env` - Precomputed [`PicCharEnv`].
/// * `st` - Mutable scan state.
/// * `sink` - Diagnostic sink.
pub(super) fn scan_sign_or_currency_char(
    raw_c: char,
    idx: usize,
    env: &PicCharEnv,
    st: &mut PicScanState,
    sink: &mut DiagnosticSink,
) {
    let c = raw_c.to_ascii_uppercase();
    if c == env.dec_ch {
        if st.has(PIC_DEC) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(env.span),
                String::from("multiple decimal points in PICTURE"),
            ));
        }
        st.set(PIC_DEC | PIC_NUM_EDIT);
        st.display_len += 1;
        st.ops.push(PicEditOp::InsertDecimalPoint);
    } else if c == env.grp_ch {
        st.set(PIC_NUM_EDIT);
        st.display_len += 1;
        st.ops.push(PicEditOp::InsertGroupSep);
    } else if c == '+' || c == '-' {
        st.set(PIC_NUM_EDIT | PIC_SIGN);
        st.display_len += 1;
        let is_plus = c == '+';
        let total = if is_plus {
            env.total_plus
        } else {
            env.total_minus
        };
        if total > 1 {
            let cnt = if is_plus {
                st.floating_plus += 1;
                st.floating_plus
            } else {
                st.floating_minus += 1;
                st.floating_minus
            };
            if cnt > 1 {
                st.add_digit_slot();
            }
            st.ops.push(if is_plus {
                PicEditOp::FloatingSignPlus
            } else {
                PicEditOp::FloatingSignMinus
            });
        } else {
            if idx != 0 && idx + 1 != env.total_len && !(env.total_plus > 0 && env.total_minus > 0)
            {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    format!("fixed `{c}` sign must be leading or trailing in PICTURE"),
                ));
            }
            st.ops.push(if is_plus {
                PicEditOp::FixedSignPlus
            } else {
                PicEditOp::FixedSignMinus
            });
        }
    } else if let Some(cur_entry) = env.ctx.lookup_currency(raw_c) {
        st.set(PIC_NUM_EDIT);
        let bytes = cur_entry.active_bytes();
        let last_ch = bytes.last().copied().map_or('$', char::from);
        if env.total_cur > 1 {
            st.floating_cur += 1;
            if st.floating_cur == 1 {
                st.display_len += u32::try_from(bytes.len()).unwrap_or(1);
                for &b in bytes.iter().take(bytes.len().saturating_sub(1)) {
                    st.ops.push(PicEditOp::FloatingCurrencyPrefixByte(b));
                }
            } else {
                st.display_len += 1;
                st.add_digit_slot();
            }
            st.ops.push(PicEditOp::FloatingCurrency(last_ch));
        } else {
            st.display_len += u32::try_from(bytes.len()).unwrap_or(1);
            for &b in bytes {
                st.ops.push(PicEditOp::FixedCurrency(char::from(b)));
            }
        }
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(env.span),
            format!("invalid symbol `{c}` in PICTURE character-string"),
        ));
    }
}

/// Validates cross-category combinations and produces [`ParsedPicture`].
///
/// # Arguments
///
/// * `st` - Accumulated scan state.
/// * `span` - Clause span.
/// * `sink` - Diagnostic sink.
pub(super) fn finalize_parsed_picture(
    st: PicScanState,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> ParsedPicture {
    if st.has(PIC_A | PIC_X) && (st.has(PIC_S | PIC_DEC | PIC_NUM_EDIT) || st.trailing_p > 0) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("alphanumeric `A`/`X` symbols cannot combine with `S`, `V`, `P`, or numeric editing"),
        ));
    }
    if st.has(PIC_N) && st.has(PIC_A | PIC_X | PIC_9 | PIC_U | PIC_BIT) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("national `N` symbol cannot mix with `A`, `X`, `9`, `U`, or `1`"),
        ));
    }
    if st.has(PIC_S) && st.has(PIC_NUM_EDIT) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("`S` cannot combine with numeric editing symbols in PICTURE"),
        ));
    }

    let digit_positions = st.int_digits + st.frac_digits;
    let kind = classify_picture_flavor(&st, digit_positions, span, sink);
    let frac_i16 = i16::try_from(st.frac_digits).unwrap_or(38);
    let raw_scale = if st.trailing_p > 0 {
        -st.trailing_p
    } else {
        frac_i16.saturating_add(st.leading_p)
    };
    let clamped_scale = raw_scale.clamp(-38, 38);
    let signed = if st.has(PIC_SIGN) {
        Signedness::Signed
    } else {
        Signedness::Unsigned
    };

    let var_len = if st.has(PIC_L_BAD_POS) {
        PicVariableLength::MisplacedL
    } else if st.has(PIC_L) {
        PicVariableLength::LeadingL
    } else {
        PicVariableLength::Fixed
    };

    ParsedPicture {
        ops: st.ops,
        display_len: st.display_len,
        digit_positions,
        scale: clamped_scale,
        signed,
        kind,
        var_len,
    }
}

/// Classifies the [`PictureFlavor`] from accumulated flags and emits zero-digit errors.
///
/// # Arguments
///
/// * `st` - Scan state.
/// * `digit_positions` - Total digit count.
/// * `span` - Clause span.
/// * `sink` - Diagnostic sink.
pub(super) fn classify_picture_flavor(
    st: &PicScanState,
    digit_positions: u32,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> PictureFlavor {
    if st.has(PIC_N) {
        if st.has(PIC_SIMPLE_INS) {
            PictureFlavor::NationalEdited
        } else {
            PictureFlavor::National
        }
    } else if st.has(PIC_U) {
        PictureFlavor::Utf8
    } else if st.has(PIC_BIT) {
        PictureFlavor::Bit
    } else if st.has(PIC_X) || (st.has(PIC_A) && st.has(PIC_9)) {
        if st.has(PIC_SIMPLE_INS) {
            PictureFlavor::AlphanumericEdited
        } else {
            PictureFlavor::Alphanumeric
        }
    } else if st.has(PIC_A) {
        if st.has(PIC_SIMPLE_INS) {
            PictureFlavor::AlphanumericEdited
        } else {
            PictureFlavor::Alphabetic
        }
    } else if st.has(PIC_NUM_EDIT | PIC_SIMPLE_INS) {
        if digit_positions == 0 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("numeric-edited PICTURE must represent at least one digit position"),
            ));
        }
        PictureFlavor::NumericEdited
    } else {
        if digit_positions == 0 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("empty or zero-digit PICTURE character-string"),
            ));
        }
        PictureFlavor::Numeric
    }
}

/// Advances `idx` past the next closing `')'` (if present) during `PICTURE` repetition error recovery.
///
/// # Arguments
///
/// * `chars` - `PICTURE` character slice.
/// * `idx` - Mutable cursor index.
pub(super) fn skip_past_closing_paren(chars: &[char], idx: &mut usize) {
    while chars.get(*idx).is_some_and(|&ch| ch != ')') {
        *idx += 1;
    }
    if chars.get(*idx) == Some(&')') {
        *idx += 1;
    }
}

/// Expands `char(count)` repetition factors inside `raw` (e.g. `S9(4)V9(2)` -> `S9999V99`).
///
/// # Arguments
///
/// * `raw` - Raw `PICTURE` string.
/// * `span` - Source span for malformed repetition diagnostics.
/// * `sink` - Diagnostic sink.
#[must_use]
pub(super) fn expand_picture_repetitions(
    raw: &str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    let chars: Vec<char> = raw.chars().collect();
    let mut idx = 0;
    while let Some(&c) = chars.get(idx) {
        if c == '(' {
            if !expand_paren_repetition(&chars, &mut idx, &mut out, span, sink) {
                break;
            }
        } else {
            if out.len() >= MAX_EXPANDED_PICTURE_LEN {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    format!("expanded PICTURE exceeds maximum length {MAX_EXPANDED_PICTURE_LEN}"),
                ));
                break;
            }
            out.push(c);
            idx += 1;
        }
    }
    out
}

/// Expands a single `(...)` repetition factor starting at `*idx`, returning `false` when scanning must stop.
///
/// # Arguments
///
/// * `chars` - Collected `PICTURE` characters.
/// * `idx` - Mutable cursor pointing at `'('`.
/// * `out` - Expanded output buffer.
/// * `span` - Source span for diagnostics.
/// * `sink` - Diagnostic sink.
pub(super) fn expand_paren_repetition(
    chars: &[char],
    idx: &mut usize,
    out: &mut String,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    if *idx > 0 && chars.get(*idx - 1) == Some(&')') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("parentheses must be preceded by a PICTURE symbol"),
        ));
        skip_past_closing_paren(chars, idx);
        return true;
    }
    let Some(prev) = out.chars().last() else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("repetition factor `(...)` has no preceding PICTURE symbol"),
        ));
        skip_past_closing_paren(chars, idx);
        return true;
    };
    if let Some([p2, p1]) = chars.get(idx.wrapping_sub(2)..*idx)
        && p1.eq_ignore_ascii_case(p2)
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            Some(span),
            String::from("uncommon parentheses in PICTURE string"),
        ));
    }
    let mut end = *idx + 1;
    while chars.get(end).is_some_and(|&ch| ch != ')') {
        end += 1;
    }
    if chars.get(end) != Some(&')') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("unclosed `(` in PICTURE repetition factor"),
        ));
        return false;
    }
    let num_str: String = chars.get(*idx + 1..end).into_iter().flatten().collect();
    let sig = num_str.trim_start_matches('0');
    if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) && sig.len() > 10 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("only up to 10 significant digits are permitted within parentheses"),
        ));
    } else {
        match num_str.parse::<usize>() {
            Ok(n) if (1..=MAX_EXPANDED_PICTURE_LEN).contains(&n) => {
                let extra = n - 1;
                if out.len().saturating_add(extra) > MAX_EXPANDED_PICTURE_LEN {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        format!(
                            "expanded PICTURE exceeds maximum length {MAX_EXPANDED_PICTURE_LEN}"
                        ),
                    ));
                    let remaining = MAX_EXPANDED_PICTURE_LEN.saturating_sub(out.len());
                    out.extend(core::iter::repeat_n(prev, remaining));
                    return false;
                }
                out.extend(core::iter::repeat_n(prev, extra));
            }
            _ => {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    format!("invalid PICTURE repetition count `({num_str})`"),
                ));
            }
        }
    }
    *idx = end + 1;
    if num_str.contains('(') {
        while chars.get(*idx) == Some(&')') {
            *idx += 1;
        }
    }
    true
}

/// Computes exact unsigned byte width for `PIC 9(d) COMP-X` / `COMP-N` (`ceil(log256(10^d))`).
///
/// # Arguments
///
/// * `digits` - Decimal digit count (`1..=38`).
#[must_use]
pub(super) const fn compute_comp_x_numeric_byte_width(digits: u8) -> u8 {
    match digits {
        1..=2 => 1,
        3..=4 => 2,
        5..=7 => 3,
        8..=9 => 4,
        10..=12 => 5,
        13..=14 => 6,
        15..=16 => 7,
        17..=19 => 8,
        20..=21 => 9,
        22..=24 => 10,
        25..=26 => 11,
        27..=28 => 12,
        29..=31 => 13,
        32..=33 => 14,
        34..=36 => 15,
        _ => 16,
    }
}

/// Computes equivalent decimal display digit width for `PIC X(bw) COMP-X` / `COMP-N`.
///
/// # Arguments
///
/// * `byte_width` - Storage width in bytes (`1..=16`).
/// * `variant` - `COMP-X` vs `COMP-N` representation variant.
#[must_use]
pub(super) const fn comp_x_alpha_digit_capacity(byte_width: u8, variant: CompXUsageVariant) -> u8 {
    match byte_width {
        1 => 3,
        2 => 5,
        3 => 8,
        4 => 10,
        5 => 13,
        6 => 15,
        7 => 17,
        8 => match variant {
            CompXUsageVariant::CompN => 20,
            CompXUsageVariant::CompX => 19,
        },
        9 => 22,
        10 => 25,
        11 => 27,
        12 => 29,
        13 => 32,
        14 => 34,
        15 => 37,
        _ => 38,
    }
}

/// Validates and clamps `digit_positions` to `1..=max_digits`, emitting `E0006InvalidPicture` on overflow.
///
/// # Arguments
///
/// * `digit_positions` - Parsed digit count.
/// * `max_digits` - Dialect maximum digit count (`18` or `38`).
/// * `span` - Source span.
/// * `sink` - Diagnostic sink.
pub(super) fn clamp_digits(
    digit_positions: u32,
    max_digits: u8,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> DigitCount {
    if digit_positions > u32::from(max_digits) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            format!("numeric PICTURE has {digit_positions} digits (maximum is {max_digits})"),
        ));
    }
    let clamped = u8::try_from(digit_positions.clamp(1, 38)).unwrap_or(1);
    DigitCount::try_new(clamped).unwrap_or(DigitCount::ONE)
}

/// Constructs a pictureless `HirType::BinaryInt` for `BINARY-CHAR/SHORT/LONG/DOUBLE`.
///
/// # Arguments
///
/// * `byte_width` - Storage width (`1`, `2`, `4`, or `8`).
/// * `digits_raw` - Equivalent decimal precision.
/// * `sign` - Signed vs unsigned.
/// * `endian` - Target byte order.
#[must_use]
pub(super) fn fixed_bin_int(
    byte_width: u8,
    digits_raw: u8,
    sign: Signedness,
    endian: BinaryEndianness,
) -> HirType {
    let digits = DigitCount::try_new(digits_raw).unwrap_or(DigitCount::ONE);
    HirType::BinaryInt {
        byte_width,
        digits,
        scale: ScaleFactor::ZERO,
        sign,
        endian,
        trunc: TruncationPolicy::FullBinaryRange,
    }
}

/// Maps `DialectConfig::binary_byteorder` to [`BinaryEndianness`].
///
/// # Arguments
///
/// * `dialect` - Active dialect config.
#[must_use]
pub(super) const fn dialect_binary_endian(dialect: &DialectConfig) -> BinaryEndianness {
    match dialect.binary_byteorder {
        BinaryByteOrder::Native => BinaryEndianness::Native,
        BinaryByteOrder::BigEndian => BinaryEndianness::BigEndian,
    }
}

/// Computes `BINARY`/`COMP` byte width from decimal `digits`, `sign`, and [`BinarySizePolicy`].
///
/// # Arguments
///
/// * `digits` - Decimal digit count (`1..=38`).
/// * `sign` - Declared [`Signedness`].
/// * `policy` - Dialect `binary-size` policy.
#[must_use]
pub(super) const fn compute_binary_byte_width(
    digits: u8,
    sign: Signedness,
    policy: BinarySizePolicy,
) -> u8 {
    match policy {
        BinarySizePolicy::TwoFourEight => match digits {
            1..=4 => 2,
            5..=9 => 4,
            10..=18 => 8,
            _ => 16,
        },
        BinarySizePolicy::OneTwoFourEight => match digits {
            1..=2 => 1,
            3..=4 => 2,
            5..=9 => 4,
            10..=18 => 8,
            _ => 16,
        },
        BinarySizePolicy::OneToEight => match (sign, digits) {
            (_, 1..=2) => 1,
            (_, 3..=4) => 2,
            (_, 5..=6) | (Signedness::Unsigned, 7) => 3,
            (Signedness::Signed, 7) | (_, 8..=9) => 4,
            (_, 10..=11) | (Signedness::Unsigned, 12) => 5,
            (Signedness::Signed, 12) | (_, 13..=14) => 6,
            (_, 15..=16) => 7,
            (_, 17..=18) => 8,
            _ => 16,
        },
    }
}

/// Returns `true` for `USAGE` representations that forbid an accompanying `PICTURE` clause.
///
/// # Arguments
///
/// * `u` - Usage kind.
#[must_use]
pub(super) const fn usage_forbids_picture(u: &UsageKind) -> bool {
    matches!(
        u,
        UsageKind::FloatShort
            | UsageKind::FloatLong
            | UsageKind::FloatExtended
            | UsageKind::FloatDecimal16
            | UsageKind::FloatDecimal34
            | UsageKind::BinaryCharSigned
            | UsageKind::BinaryCharUnsigned
            | UsageKind::BinaryShortSigned
            | UsageKind::BinaryShortUnsigned
            | UsageKind::BinaryLongSigned
            | UsageKind::BinaryLongUnsigned
            | UsageKind::BinaryDoubleSigned
            | UsageKind::BinaryDoubleUnsigned
            | UsageKind::BinaryCLongSigned
            | UsageKind::BinaryCLongUnsigned
            | UsageKind::Index
            | UsageKind::Pointer
            | UsageKind::ProgramPointer
            | UsageKind::FunctionPointer
            | UsageKind::AsyncHandle
            | UsageKind::ObjectReference(_)
    )
}

/// Synthesizes a [`HirType`] from pre-`PICTURE` `COBOL-60` elementary clauses (`SIZE`, `CLASS`, `POINT LOCATION`, `SIGNED`, editing).
///
/// # Arguments
///
/// * `c60` - Parsed [`Cobol60ElementarySpec`].
/// * `clauses` - Enclosing [`ElementaryClauses`] (`USAGE`, `SIGN`, `JUSTIFIED`, `BLANK WHEN ZERO`).
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink.
#[must_use]
pub(super) fn compile_cobol60_pictureless_spec(
    c60: &Cobol60ElementarySpec,
    clauses: &ElementaryClauses<'_>,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    let Some(sz) = c60.size else {
        if clauses.usage.is_some_and(usage_forbids_picture) {
            return resolve_pictureless_usage(clauses.usage, clauses.entry_span, dialect, sink);
        }
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(clauses.entry_span),
            String::from("elementary data item requires a `SIZE` clause in COBOL-60"),
        ));
        return HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        };
    };
    if sz.count == 0 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(sz.span),
            String::from("`SIZE` clause must specify a positive integer count"),
        ));
        return HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        };
    }

    let is_comp_usage = clauses.usage.is_some_and(|u| {
        matches!(
            u,
            UsageKind::Binary
                | UsageKind::Comp5
                | UsageKind::PackedDecimal
                | UsageKind::Comp6
                | UsageKind::CompX
                | UsageKind::CompN
        )
    });
    let eff_class = c60.class.map_or_else(
        || {
            if c60.edit.is_some()
                || c60.point.is_some()
                || c60.sign == Cobol60SignPresence::Signed
                || sz.unit == Cobol60SizeUnit::Digits
                || is_comp_usage
            {
                Cobol60ClassKind::Numeric
            } else {
                Cobol60ClassKind::Alphanumeric
            }
        },
        |(k, _)| k,
    );
    let synth_pic = synthesize_cobol60_picture_string(sz.count, eff_class, c60, clauses.pic_ctx);
    let parsed = parse_picture_string(&synth_pic, sz.span, clauses.pic_ctx, dialect, sink);
    combine_picture_and_usage(parsed, sz.span, clauses, dialect, sink)
}

/// Synthesizes an equivalent canonical `PICTURE` string from pre-`PICTURE` `COBOL-60` clauses.
///
/// # Arguments
///
/// * `count` - Positive `SIZE` count (`>= 1`).
/// * `eff_class` - Effective [`Cobol60ClassKind`].
/// * `c60` - Parsed [`Cobol60ElementarySpec`].
/// * `pic_ctx` - Active [`PictureContext`] providing decimal-point and currency symbols.
#[must_use]
pub(super) fn synthesize_cobol60_picture_string(
    count: u32,
    eff_class: Cobol60ClassKind,
    c60: &Cobol60ElementarySpec,
    pic_ctx: PictureContext,
) -> String {
    match eff_class {
        Cobol60ClassKind::Alphanumeric => format!("X({count})"),
        Cobol60ClassKind::Alphabetic => format!("A({count})"),
        Cobol60ClassKind::Numeric => {
            let cur = pic_ctx.currency_symbol;
            let dec_ch = match pic_ctx.decimal_point {
                DecimalPointKind::Period => '.',
                DecimalPointKind::Comma => ',',
            };
            let frac = match c60.point {
                Some(pt) if pt.direction == Cobol60PointDirection::Left => {
                    if pt.unit == Cobol60PointUnit::Bits {
                        (pt.count / 3).max(u32::from(pt.count > 0))
                    } else {
                        pt.count
                    }
                }
                _ => 0,
            };
            let right_p = match c60.point {
                Some(pt) if pt.direction == Cobol60PointDirection::Right => {
                    if pt.unit == Cobol60PointUnit::Bits {
                        (pt.count / 3).max(u32::from(pt.count > 0))
                    } else {
                        pt.count
                    }
                }
                _ => 0,
            };
            if let Some((edit_kind, _)) = c60.edit {
                let int_slots = count.saturating_sub(frac);
                return match edit_kind {
                    Cobol60EditKind::ZeroSuppress => {
                        if frac > 0 {
                            format!("Z({}){dec_ch}9({frac})", int_slots.max(1))
                        } else {
                            format!("Z({count})")
                        }
                    }
                    Cobol60EditKind::CheckProtect => {
                        if frac > 0 {
                            format!("*({}){dec_ch}9({frac})", int_slots.max(1))
                        } else {
                            format!("*({count})")
                        }
                    }
                    Cobol60EditKind::FloatDollarSign => {
                        let float_cnt = int_slots.max(1).saturating_add(1);
                        if frac > 0 {
                            format!("{cur}({float_cnt}){dec_ch}9({frac})")
                        } else {
                            format!("{cur}({})", count.saturating_add(1).max(2))
                        }
                    }
                    Cobol60EditKind::DollarSign => {
                        if frac > 0 {
                            format!("{cur}9({}){dec_ch}9({frac})", int_slots.max(1))
                        } else {
                            format!("{cur}9({count})")
                        }
                    }
                };
            }
            let sign_pfx = if c60.sign == Cobol60SignPresence::Signed {
                "S"
            } else {
                ""
            };
            if right_p > 0 {
                format!("{sign_pfx}9({count})P({right_p})")
            } else if frac == 0 {
                format!("{sign_pfx}9({count})")
            } else if frac < count {
                format!("{sign_pfx}9({})V9({frac})", count - frac)
            } else if frac == count {
                format!("{sign_pfx}V9({count})")
            } else {
                format!("{sign_pfx}VP({})9({count})", frac - count)
            }
        }
    }
}

/// Cross-checks `COBOL-61` optional `SIZE`, `CLASS`, `POINT LOCATION`, and `SIGNED` clauses against an explicit `PICTURE`.
///
/// # Arguments
///
/// * `c60` - Parsed [`Cobol60ElementarySpec`].
/// * `parsed` - Mutable [`ParsedPicture`] compiled from the item's `PICTURE` string.
/// * `pic_span` - Span of the `PICTURE` string.
/// * `sink` - Diagnostic sink receiving conflict diagnostics.
pub(super) fn cross_check_cobol61_clauses_with_picture(
    c60: &Cobol60ElementarySpec,
    parsed: &mut ParsedPicture,
    pic_span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if let Some(sz) = c60.size {
        let expected = match sz.unit {
            Cobol60SizeUnit::Digits => parsed.digit_positions,
            Cobol60SizeUnit::Characters => parsed.display_len,
            Cobol60SizeUnit::Unspecified => {
                if parsed.kind == PictureFlavor::Numeric {
                    parsed.digit_positions
                } else {
                    parsed.display_len
                }
            }
        };
        if sz.count != expected {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(sz.span),
                format!(
                    "`SIZE` clause ({}) conflicts with `PICTURE` size ({expected})",
                    sz.count
                ),
            ));
        }
    }
    if let Some((cls, cls_sp)) = c60.class {
        let matches_cls = match cls {
            Cobol60ClassKind::Alphanumeric => matches!(
                parsed.kind,
                PictureFlavor::Alphanumeric | PictureFlavor::AlphanumericEdited
            ),
            Cobol60ClassKind::Alphabetic => parsed.kind == PictureFlavor::Alphabetic,
            Cobol60ClassKind::Numeric => matches!(
                parsed.kind,
                PictureFlavor::Numeric | PictureFlavor::NumericEdited
            ),
        };
        if !matches_cls {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(cls_sp),
                String::from("`CLASS` clause conflicts with `PICTURE` category"),
            ));
        }
    }
    if c60.sign == Cobol60SignPresence::Signed {
        if parsed.kind == PictureFlavor::Numeric {
            parsed.signed = Signedness::Signed;
        } else if parsed.kind != PictureFlavor::NumericEdited {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                c60.sign_span.or(Some(pic_span)),
                String::from("`SIGNED` clause requires a numeric item"),
            ));
        }
    }
    if let Some(pt) = c60.point {
        let pt_scale = match pt.direction {
            Cobol60PointDirection::Left => i16::try_from(pt.count).unwrap_or(0),
            Cobol60PointDirection::Right => -i16::try_from(pt.count).unwrap_or(0),
        };
        if parsed.scale == 0 {
            parsed.scale = pt_scale;
        } else if parsed.scale != pt_scale {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(pt.span),
                format!(
                    "`POINT LOCATION` scale ({pt_scale}) conflicts with `PICTURE` scale ({})",
                    parsed.scale
                ),
            ));
        }
    }
}
