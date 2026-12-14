//! Full `PicEditOp` numeric-edited bytecode formatter (`Z`, `*`, `$$`, `++`, `--`, `CR`, `DB`, `,`, `.`).

use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    FixedDecimal, HighOrderPolicy, RoundingMode, SignednessPolicy, SizeErrorStatus,
};
use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};

/// Configuration parameters for formatting a `FixedDecimal` through a numeric-edited `PICTURE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumericEditConfig {
    /// Total numeric digit positions (`1..=38`).
    pub digits: DigitCount,
    /// Fractional / `P` scale factor (`-38..=38`).
    pub scale: ScaleFactor,
    /// Whether the `PICTURE` contains a sign symbol (`+`, `-`, `CR`, `DB`).
    pub sign_capability: Signedness,
    /// `BLANK WHEN ZERO` setting.
    pub blank_zero: BlankZeroSpec,
    /// Active decimal point character (`b'.'` normally, `b','` under `DECIMAL-POINT IS COMMA`).
    pub decimal_char: u8,
    /// Active grouping separator character (`b','` normally, `b'.'` under `DECIMAL-POINT IS COMMA`).
    pub group_sep_char: u8,
}

impl NumericEditConfig {
    /// Creates a standard `.`-decimal, `,`-separator [`NumericEditConfig`].
    ///
    /// # Arguments
    ///
    /// * `digits` - Total digit positions.
    /// * `scale` - Scale factor.
    /// * `sign_capability` - Signedness capability.
    /// * `blank_zero` - `BLANK WHEN ZERO` mode.
    #[must_use]
    pub const fn standard(
        digits: DigitCount,
        scale: ScaleFactor,
        sign_capability: Signedness,
        blank_zero: BlankZeroSpec,
    ) -> Self {
        Self {
            digits,
            scale,
            sign_capability,
            blank_zero,
            decimal_char: b'.',
            group_sep_char: b',',
        }
    }
}

/// Formats `value` through `edit_ops` according to ISO COBOL numeric-editing rules.
///
/// # Arguments
///
/// * `value` - Source `FixedDecimal`.
/// * `edit_ops` - Compiled [`PicEditOp`] bytecode from `coblang-sema`.
/// * `cfg` - [`NumericEditConfig`] specifying digit count, scale, sign capability, and separators.
/// * `mode` - Rounding mode for excess low-order fractional digits.
/// * `high_order` - High-order digit overflow vs modulo-truncation policy.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::DecimalDomain`] only on internal scale bound violation.
pub fn format_numeric_edited(
    value: &FixedDecimal,
    edit_ops: &[PicEditOp],
    cfg: NumericEditConfig,
    mode: RoundingMode,
    high_order: HighOrderPolicy,
) -> Result<(Vec<u8>, SizeErrorStatus)> {
    let signed_pol = match cfg.sign_capability {
        Signedness::Signed => SignednessPolicy::Signed,
        Signedness::Unsigned => SignednessPolicy::Unsigned,
    };
    let (fitted, status) =
        value.fit_to_picture(cfg.digits, cfg.scale, signed_pol, mode, high_order)?;
    let display_len = compute_display_byte_len(edit_ops);

    if fitted.is_zero() && cfg.blank_zero == BlankZeroSpec::BlankWhenZero {
        return Ok((vec![b' '; display_len], status));
    }

    // ISO COBOL all-zero-suppression rule: if zero and no `DigitSlot` (`9`) exists anywhere,
    // fill with `' '` (or `'*'` except at `InsertDecimalPoint` when asterisk suppression is used).
    let has_hard_digit = edit_ops.contains(&PicEditOp::DigitSlot);
    if fitted.is_zero() && !has_hard_digit {
        return Ok((format_all_suppressed_zero(edit_ops, cfg), status));
    }

    let is_neg = fitted.is_negative();
    let digit_chars = extract_aligned_digits(&fitted, usize::from(cfg.digits.get()));
    let rendered = render_edited_ops(edit_ops, &digit_chars, is_neg, cfg);
    Ok((rendered, status))
}

/// Computes total output byte length of `edit_ops`.
///
/// # Arguments
///
/// * `edit_ops` - Compiled `PicEditOp` slice.
#[must_use]
fn compute_display_byte_len(edit_ops: &[PicEditOp]) -> usize {
    edit_ops
        .iter()
        .map(|op| match op {
            PicEditOp::ImpliedDecimal | PicEditOp::ScalingPosition => 0,
            PicEditOp::FixedCreditCr | PicEditOp::FixedDebitDb => 2,
            _ => 1,
        })
        .sum()
}

/// Renders an all-suppression `PICTURE` (`PIC ZZZ.ZZ`, `PIC ***.**`, `PIC $$$.$$`) when value is zero.
///
/// # Arguments
///
/// * `edit_ops` - Compiled `PicEditOp` slice.
/// * `cfg` - Numeric edit config.
#[must_use]
fn format_all_suppressed_zero(edit_ops: &[PicEditOp], cfg: NumericEditConfig) -> Vec<u8> {
    let is_asterisk = edit_ops.contains(&PicEditOp::ZeroSuppressAsterisk);
    let fill = if is_asterisk { b'*' } else { b' ' };
    let mut out = Vec::with_capacity(compute_display_byte_len(edit_ops));
    for &op in edit_ops {
        match op {
            PicEditOp::ImpliedDecimal | PicEditOp::ScalingPosition => {}
            PicEditOp::FixedCreditCr | PicEditOp::FixedDebitDb => {
                out.push(fill);
                out.push(fill);
            }
            PicEditOp::InsertDecimalPoint if is_asterisk => out.push(cfg.decimal_char),
            _ => out.push(fill),
        }
    }
    out
}

/// Extracts exact `digit_count` right-aligned ASCII digits `'0'..'9'` from `fitted`.
///
/// # Arguments
///
/// * `fitted` - Quantized `FixedDecimal`.
/// * `digit_count` - Declared `PICTURE` digit count.
#[must_use]
fn extract_aligned_digits(fitted: &FixedDecimal, digit_count: usize) -> Vec<u8> {
    let raw = fitted.mantissa().magnitude().to_decimal_digits();
    let mut buf = vec![b'0'; digit_count];
    let copy_len = raw.len().min(digit_count);
    let src_start = raw.len() - copy_len;
    let dst_start = digit_count - copy_len;
    for (slot, &b) in buf
        .get_mut(dst_start..)
        .unwrap_or(&mut [])
        .iter_mut()
        .zip(raw.get(src_start..).unwrap_or(&[]))
    {
        *slot = b;
    }
    buf
}

/// State machine executing `edit_ops` against `digit_chars`.
struct EditRenderState {
    /// Whether a significant digit (`1..9`) or `DigitSlot` or `.` has started unsuppressed output.
    started: bool,
    /// Whether at least one `ZeroSuppress*` or `Floating*` op has begun an active suppression span.
    seen_suppress_or_float: bool,
    /// Fill character used during suppression (`b' '` or `b'*'`).
    suppress_fill: u8,
    /// Pending floating sign/currency byte string (`"$"` / `"$US"` / `"+"` / `"-"`) emitted before the first significant position.
    pending_float_bytes: Vec<u8>,
    /// Index of the most recent output byte written by a suppressed floating slot, so the float symbol can be placed ending there.
    last_float_out_idx: Option<usize>,
    /// Whether the first anchor `Floating*` op has already been seen.
    seen_float_anchor: bool,
    /// Current index into `digit_chars`.
    digit_idx: usize,
}

/// Executes `edit_ops` over `digit_chars` and `is_neg` to produce the formatted display bytes.
///
/// # Arguments
///
/// * `edit_ops` - Compiled `PicEditOp` slice.
/// * `digit_chars` - Right-aligned ASCII digit characters `'0'..'9'`.
/// * `is_neg` - `true` when quantized value is `< 0`.
/// * `cfg` - Numeric edit config.
#[must_use]
fn render_edited_ops(
    edit_ops: &[PicEditOp],
    digit_chars: &[u8],
    is_neg: bool,
    cfg: NumericEditConfig,
) -> Vec<u8> {
    let fill = if edit_ops.contains(&PicEditOp::ZeroSuppressAsterisk) {
        b'*'
    } else {
        b' '
    };
    let pending_float_bytes = detect_float_bytes(edit_ops, is_neg);
    let mut st = EditRenderState {
        started: false,
        seen_suppress_or_float: false,
        suppress_fill: fill,
        pending_float_bytes,
        last_float_out_idx: None,
        seen_float_anchor: false,
        digit_idx: 0,
    };

    let mut out = Vec::with_capacity(compute_display_byte_len(edit_ops));
    for &op in edit_ops {
        render_single_op(op, digit_chars, is_neg, cfg, &mut st, &mut out);
    }
    if !st.pending_float_bytes.is_empty() {
        let fl = core::mem::take(&mut st.pending_float_bytes);
        let end = st.last_float_out_idx.unwrap_or(0);
        let start = (end + 1).saturating_sub(fl.len());
        for (dst_b, &src_b) in out.iter_mut().skip(start).zip(fl.iter()) {
            *dst_b = src_b;
        }
    }
    out
}

/// Determines the floating insertion byte sequence (`"$"` / `"$US"` / `"+"` / `"-"`, etc.), if any.
///
/// # Arguments
///
/// * `edit_ops` - Compiled `PicEditOp` slice.
/// * `is_neg` - Whether quantized value is `< 0`.
#[must_use]
fn detect_float_bytes(edit_ops: &[PicEditOp], is_neg: bool) -> Vec<u8> {
    let mut prefix = Vec::new();
    for &op in edit_ops {
        match op {
            PicEditOp::FloatingCurrencyPrefixByte(b) => prefix.push(b),
            PicEditOp::FloatingSignPlus => return vec![if is_neg { b'-' } else { b'+' }],
            PicEditOp::FloatingSignMinus => return vec![if is_neg { b'-' } else { b' ' }],
            PicEditOp::FloatingCurrency(ch) => {
                prefix.push(u8::try_from(u32::from(ch)).unwrap_or(b'$'));
                return prefix;
            }
            _ => {}
        }
    }
    Vec::new()
}

/// Flushes any pending floating sign/currency bytes ending at `last_float_out_idx` when significance begins.
///
/// # Arguments
///
/// * `st` - Mutable render state.
/// * `out` - Output byte buffer.
fn flush_float_on_start(st: &mut EditRenderState, out: &mut [u8]) {
    if !st.started {
        st.started = true;
        if !st.pending_float_bytes.is_empty() {
            let fl = core::mem::take(&mut st.pending_float_bytes);
            let end = st.last_float_out_idx.unwrap_or(0);
            let start = (end + 1).saturating_sub(fl.len());
            if let Some(dst) = out.get_mut(start..=end)
                && dst.len() == fl.len()
            {
                dst.copy_from_slice(&fl);
            }
        }
    }
}

/// Emits `literal_byte` unless zero-suppression or floating insertion has started and significance has not yet begun.
///
/// # Arguments
///
/// * `literal_byte` - Unsuppressed insertion byte (`','`, `' '`, `'0'`, or `'/'`).
/// * `st` - Mutable [`EditRenderState`].
/// * `out` - Output display buffer.
fn emit_simple_insertion(literal_byte: u8, st: &mut EditRenderState, out: &mut Vec<u8>) {
    if st.started || !st.seen_suppress_or_float {
        out.push(literal_byte);
    } else {
        if st.seen_float_anchor {
            st.last_float_out_idx = Some(out.len());
        }
        out.push(st.suppress_fill);
    }
}

/// Processes a single [`PicEditOp`] during numeric-edited formatting.
///
/// # Arguments
///
/// * `op` - Current bytecode instruction.
/// * `digit_chars` - Aligned ASCII digits.
/// * `is_neg` - Negative flag.
/// * `cfg` - Numeric edit config.
/// * `st` - Mutable [`EditRenderState`].
/// * `out` - Output display buffer.
fn render_single_op(
    op: PicEditOp,
    digit_chars: &[u8],
    is_neg: bool,
    cfg: NumericEditConfig,
    st: &mut EditRenderState,
    out: &mut Vec<u8>,
) {
    match op {
        PicEditOp::ImpliedDecimal => {
            flush_float_on_start(st, out);
        }
        PicEditOp::DigitSlot => {
            let d = next_digit(digit_chars, &mut st.digit_idx);
            flush_float_on_start(st, out);
            out.push(d);
        }
        PicEditOp::ZeroSuppressSpace | PicEditOp::ZeroSuppressAsterisk => {
            st.seen_suppress_or_float = true;
            let d = next_digit(digit_chars, &mut st.digit_idx);
            if st.started || d != b'0' {
                flush_float_on_start(st, out);
                out.push(d);
            } else {
                out.push(st.suppress_fill);
            }
        }
        PicEditOp::FloatingCurrencyPrefixByte(_) => {
            st.seen_suppress_or_float = true;
            out.push(b' ');
        }
        PicEditOp::FloatingSignPlus
        | PicEditOp::FloatingSignMinus
        | PicEditOp::FloatingCurrency(_) => {
            st.seen_suppress_or_float = true;
            if st.seen_float_anchor {
                let d = next_digit(digit_chars, &mut st.digit_idx);
                if st.started || d != b'0' {
                    flush_float_on_start(st, out);
                    out.push(d);
                } else {
                    st.last_float_out_idx = Some(out.len());
                    out.push(b' ');
                }
            } else {
                st.seen_float_anchor = true;
                st.last_float_out_idx = Some(out.len());
                out.push(b' ');
            }
        }
        PicEditOp::InsertDecimalPoint => {
            flush_float_on_start(st, out);
            out.push(cfg.decimal_char);
        }
        PicEditOp::InsertGroupSep => emit_simple_insertion(cfg.group_sep_char, st, out),
        PicEditOp::InsertBlank => emit_simple_insertion(b' ', st, out),
        PicEditOp::InsertZero => emit_simple_insertion(b'0', st, out),
        PicEditOp::InsertSlash => emit_simple_insertion(b'/', st, out),
        PicEditOp::FixedSignPlus => out.push(if is_neg { b'-' } else { b'+' }),
        PicEditOp::FixedSignMinus => out.push(if is_neg { b'-' } else { b' ' }),
        PicEditOp::FixedCreditCr => {
            out.extend_from_slice(if is_neg { b"CR" } else { b"  " });
        }
        PicEditOp::FixedDebitDb => {
            out.extend_from_slice(if is_neg { b"DB" } else { b"  " });
        }
        PicEditOp::FixedCurrency(ch) => {
            out.push(u8::try_from(u32::from(ch)).unwrap_or(b'$'));
        }
        PicEditOp::ScalingPosition
        | PicEditOp::AlphaSlot
        | PicEditOp::AnyCharSlot
        | PicEditOp::BitSlot
        | PicEditOp::NationalSlot
        | PicEditOp::Utf8Slot => {}
    }
}

/// Fetches `digit_chars[digit_idx]` and advances `digit_idx`.
///
/// # Arguments
///
/// * `digit_chars` - Aligned ASCII digits.
/// * `digit_idx` - Mutable cursor.
#[must_use]
fn next_digit(digit_chars: &[u8], digit_idx: &mut usize) -> u8 {
    let d = digit_chars.get(*digit_idx).copied().unwrap_or(b'0');
    *digit_idx += 1;
    d
}

/// Static 200-byte lookup table mapping `0..=99` (`2 * pair .. 2 * pair + 2`) to two-digit ASCII bytes `"00".."99"`.
pub const DIGIT_PAIRS_100: [u8; 200] = *b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";

/// Compile-time structural mask family of a [`FastNumericEditTemplate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastNumericEditMaskKind {
    /// Leading floating currency symbol (`$$$,$$9.99CR`, etc.).
    FloatingCurrencyMask,
    /// Leading zero-suppression (`Z` / `*`) or floating `+`/`-` (`ZZZ,ZZ9.99-`, etc.).
    ZeroSuppressMask,
    /// Unsuppressed fixed digit slots with optional decimal point and fixed sign (`9(13).99`, etc.).
    PureFixedDigitsDotMask,
}

impl FastNumericEditMaskKind {
    /// Encodes `self` into its 1-byte wire header tag (`0..=2`).
    #[must_use]
    pub const fn to_wire_tag(self) -> u8 {
        match self {
            Self::FloatingCurrencyMask => 0,
            Self::ZeroSuppressMask => 1,
            Self::PureFixedDigitsDotMask => 2,
        }
    }

    /// Decodes a 1-byte wire header tag (`0..=2`) into [`FastNumericEditMaskKind`].
    ///
    /// # Arguments
    ///
    /// * `tag` - Raw header byte.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::PictureCodec`] if `tag > 2`.
    pub fn from_wire_tag(tag: u8) -> Result<Self> {
        match tag {
            0 => Ok(Self::FloatingCurrencyMask),
            1 => Ok(Self::ZeroSuppressMask),
            2 => Ok(Self::PureFixedDigitsDotMask),
            other => Err(CoblangError::PictureCodec {
                picture: String::from("<fast-edit-wire>"),
                message: format!("invalid FastNumericEditMaskKind wire tag {other}"),
            }),
        }
    }
}

/// Fill byte policy for suppressed leading positions in [`FastNumericEditTemplate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuppressFillKind {
    /// Fill suppressed slots with ASCII space (`b' '`).
    Space,
    /// Check-protection asterisk fill (`b'*'`).
    Asterisk,
}

/// Indicates whether a [`FastNumericEditTemplate`] contains at least one mandatory `'9'` slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardDigitPresence {
    /// At least one `PicEditOp::DigitSlot` (`9`) is present.
    HasHardDigit,
    /// Every digit slot uses `Z`, `*`, or floating suppression (`all-zero` fills the entire field).
    AllSuppressed,
}

/// Single-byte floating insertion symbol for [`FastNumericEditTemplate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastFloatSymbol {
    /// No floating insertion symbol.
    None,
    /// Floating `+` (`'+'` when `>= 0`, `'-'` when `< 0`).
    SignPlusOrMinus,
    /// Floating `-` (`' '` when `>= 0`, `'-'` when `< 0`).
    SignMinusOrSpace,
    /// Single-byte ASCII currency symbol (e.g. `b'$'`).
    AsciiCurrency(
        /// 7-bit ASCII currency byte (`0x01..=0x7F`).
        u8,
    ),
}

/// Single-byte bytecode instruction inside a precompiled [`FastNumericEditTemplate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastEditSlotOp {
    /// Implied decimal `V` (`0` output bytes; starts significance and flushes floating symbol).
    ImpliedDecimal,
    /// Mandatory `'9'` digit slot (`1` output byte).
    DigitSlot,
    /// `'Z'` or `'*'` zero-suppressed digit slot (`1` output byte).
    ZeroSuppress,
    /// First anchor floating slot (`$`, `+`, `-`; consumes `0` digits, emits `1` output byte).
    FloatAnchor,
    /// Subsequent floating digit slot (`$`, `+`, `-`; consumes `1` digit, emits `1` output byte).
    FloatDigit,
    /// Physical decimal point `.` (`1` output byte; starts significance).
    DecimalPoint,
    /// Grouping separator `,` (`1` output byte; suppressed before significance).
    GroupSep,
    /// Insertion blank `B` (`1` output byte; suppressed before significance).
    InsertBlank,
    /// Insertion zero `0` (`1` output byte; suppressed before significance).
    InsertZero,
    /// Insertion slash `/` (`1` output byte; suppressed before significance).
    InsertSlash,
    /// Fixed `+` sign (`'+'` or `'-'`, `1` output byte).
    FixedSignPlus,
    /// Fixed `-` sign (`'-'` or `' '`, `1` output byte).
    FixedSignMinus,
    /// Fixed `CR` credit symbol (`"CR"` or `"  "`, `2` output bytes).
    FixedCreditCr,
    /// Fixed `DB` debit symbol (`"DB"` or `"  "`, `2` output bytes).
    FixedDebitDb,
    /// Fixed 7-bit ASCII currency symbol (`1` output byte).
    FixedCurrencyByte(
        /// 7-bit ASCII currency character (`0x01..=0x7F`).
        u8,
    ),
}

impl FastEditSlotOp {
    /// Encodes `self` into its single-byte wire opcode.
    #[must_use]
    const fn to_wire_byte(self) -> u8 {
        match self {
            Self::ImpliedDecimal => 0,
            Self::DigitSlot => 1,
            Self::ZeroSuppress => 2,
            Self::FloatAnchor => 3,
            Self::FloatDigit => 4,
            Self::DecimalPoint => 5,
            Self::GroupSep => 6,
            Self::InsertBlank => 7,
            Self::InsertZero => 8,
            Self::InsertSlash => 9,
            Self::FixedSignPlus => 10,
            Self::FixedSignMinus => 11,
            Self::FixedCreditCr => 12,
            Self::FixedDebitDb => 13,
            Self::FixedCurrencyByte(b) => 0x80 | (b & 0x7F),
        }
    }
}

/// Precompiled zero-allocation ASCII `NumericEdited` template for `1..=37`-digit `MOVE` formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastNumericEditTemplate {
    /// Structural mask classification (`FloatingCurrencyMask`, `ZeroSuppressMask`, or `PureFixedDigitsDotMask`).
    pub mask_kind: FastNumericEditMaskKind,
    /// Declared numeric digit capacity (`1..=37`).
    pub digits: DigitCount,
    /// Declared fractional/scaling factor (`-38..=38`).
    pub scale: ScaleFactor,
    /// Whether negative values retain a sign indicator.
    pub sign_capability: Signedness,
    /// `BLANK WHEN ZERO` policy.
    pub blank_zero: BlankZeroSpec,
    /// Space vs asterisk suppression fill.
    pub suppress_fill: SuppressFillKind,
    /// Whether at least one mandatory `'9'` slot exists.
    pub hard_digit: HardDigitPresence,
    /// Active physical decimal separator (`b'.'` or `b','`).
    pub decimal_char: u8,
    /// Active grouping separator (`b','` or `b'.'`).
    pub group_sep_char: u8,
    /// Optional floating currency/sign byte.
    pub float_sym: FastFloatSymbol,
    /// Exact formatted destination byte length (`1..=255`).
    pub expected_byte_len: u8,
    /// Compiled single-byte slot instructions.
    pub slots: Vec<FastEditSlotOp>,
}

impl FastNumericEditTemplate {
    /// Attempts to compile `(edit_ops, cfg)` into a [`FastNumericEditTemplate`].
    ///
    /// Returns `None` for 38-digit masks, multi-byte `CURRENCY SIGN` prefixes, non-ASCII currency characters,
    /// non-numeric slots, or masks exceeding `255` display bytes.
    ///
    /// # Arguments
    ///
    /// * `edit_ops` - Compiled [`PicEditOp`] slice from HIR.
    /// * `cfg` - [`NumericEditConfig`] specifying digits, scale, sign, `BLANK WHEN ZERO`, and separators.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "Exhaustively translates all 24 PicEditOp variants into FastEditSlotOp instructions."
    )]
    pub fn try_compile(edit_ops: &[PicEditOp], cfg: NumericEditConfig) -> Option<Self> {
        if cfg.digits.get() > 37 {
            return None;
        }
        let disp_len = compute_display_byte_len(edit_ops);
        if disp_len == 0 {
            return None;
        }
        let expected_byte_len = u8::try_from(disp_len).ok()?;
        let mut slots = Vec::with_capacity(edit_ops.len());
        let mut float_sym = FastFloatSymbol::None;
        let mut seen_anchor = false;
        let mut has_suppress = false;
        let mut has_asterisk = false;
        let mut has_hard = false;

        for &op in edit_ops {
            match op {
                PicEditOp::ScalingPosition => {}
                PicEditOp::ImpliedDecimal => slots.push(FastEditSlotOp::ImpliedDecimal),
                PicEditOp::DigitSlot => {
                    has_hard = true;
                    slots.push(FastEditSlotOp::DigitSlot);
                }
                PicEditOp::ZeroSuppressSpace => {
                    has_suppress = true;
                    slots.push(FastEditSlotOp::ZeroSuppress);
                }
                PicEditOp::ZeroSuppressAsterisk => {
                    has_suppress = true;
                    has_asterisk = true;
                    slots.push(FastEditSlotOp::ZeroSuppress);
                }
                PicEditOp::FloatingSignPlus => {
                    has_suppress = true;
                    float_sym = FastFloatSymbol::SignPlusOrMinus;
                    slots.push(next_float_slot(&mut seen_anchor));
                }
                PicEditOp::FloatingSignMinus => {
                    has_suppress = true;
                    float_sym = FastFloatSymbol::SignMinusOrSpace;
                    slots.push(next_float_slot(&mut seen_anchor));
                }
                PicEditOp::FloatingCurrency(ch) => {
                    let b = ascii_currency_byte(ch)?;
                    float_sym = FastFloatSymbol::AsciiCurrency(b);
                    slots.push(next_float_slot(&mut seen_anchor));
                }
                PicEditOp::InsertDecimalPoint => slots.push(FastEditSlotOp::DecimalPoint),
                PicEditOp::InsertGroupSep => slots.push(FastEditSlotOp::GroupSep),
                PicEditOp::InsertBlank => slots.push(FastEditSlotOp::InsertBlank),
                PicEditOp::InsertZero => slots.push(FastEditSlotOp::InsertZero),
                PicEditOp::InsertSlash => slots.push(FastEditSlotOp::InsertSlash),
                PicEditOp::FixedSignPlus => slots.push(FastEditSlotOp::FixedSignPlus),
                PicEditOp::FixedSignMinus => slots.push(FastEditSlotOp::FixedSignMinus),
                PicEditOp::FixedCreditCr => slots.push(FastEditSlotOp::FixedCreditCr),
                PicEditOp::FixedDebitDb => slots.push(FastEditSlotOp::FixedDebitDb),
                PicEditOp::FixedCurrency(ch) => {
                    let b = ascii_currency_byte(ch)?;
                    slots.push(FastEditSlotOp::FixedCurrencyByte(b));
                }
                PicEditOp::FloatingCurrencyPrefixByte(_)
                | PicEditOp::AlphaSlot
                | PicEditOp::AnyCharSlot
                | PicEditOp::BitSlot
                | PicEditOp::NationalSlot
                | PicEditOp::Utf8Slot => return None,
            }
        }

        let mask_kind = match float_sym {
            FastFloatSymbol::AsciiCurrency(_) => FastNumericEditMaskKind::FloatingCurrencyMask,
            FastFloatSymbol::SignPlusOrMinus | FastFloatSymbol::SignMinusOrSpace => {
                FastNumericEditMaskKind::ZeroSuppressMask
            }
            FastFloatSymbol::None => {
                if has_suppress {
                    FastNumericEditMaskKind::ZeroSuppressMask
                } else {
                    FastNumericEditMaskKind::PureFixedDigitsDotMask
                }
            }
        };

        Some(Self {
            mask_kind,
            digits: cfg.digits,
            scale: cfg.scale,
            sign_capability: cfg.sign_capability,
            blank_zero: cfg.blank_zero,
            suppress_fill: if has_asterisk {
                SuppressFillKind::Asterisk
            } else {
                SuppressFillKind::Space
            },
            hard_digit: if has_hard {
                HardDigitPresence::HasHardDigit
            } else {
                HardDigitPresence::AllSuppressed
            },
            decimal_char: cfg.decimal_char,
            group_sep_char: cfg.group_sep_char,
            float_sym,
            expected_byte_len,
            slots,
        })
    }

    /// Encodes this [`FastNumericEditTemplate`] into a compact static wire byte vector (`10 + slots.len()` bytes).
    #[must_use]
    pub fn encode_wire(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(10 + self.slots.len());
        out.push(self.mask_kind.to_wire_tag());
        out.push(self.digits.get());
        out.extend_from_slice(&self.scale.get().to_le_bytes());
        let flags = u8::from(self.sign_capability == Signedness::Signed)
            | (u8::from(self.blank_zero == BlankZeroSpec::BlankWhenZero) << 1)
            | (u8::from(self.suppress_fill == SuppressFillKind::Asterisk) << 2)
            | (u8::from(self.hard_digit == HardDigitPresence::HasHardDigit) << 3);
        out.push(flags);
        out.push(self.decimal_char);
        out.push(self.group_sep_char);
        let (ftag, fbyte) = match self.float_sym {
            FastFloatSymbol::None => (0_u8, 0_u8),
            FastFloatSymbol::SignPlusOrMinus => (1, 0),
            FastFloatSymbol::SignMinusOrSpace => (2, 0),
            FastFloatSymbol::AsciiCurrency(b) => (3, b),
        };
        out.push(ftag);
        out.push(fbyte);
        out.push(self.expected_byte_len);
        for &slot in &self.slots {
            out.push(slot.to_wire_byte());
        }
        out
    }
}

/// Converts a 7-bit non-NUL ASCII `char` into `Some(u8)`, or `None` for non-ASCII / NUL characters.
///
/// # Arguments
///
/// * `ch` - Candidate currency character.
fn ascii_currency_byte(ch: char) -> Option<u8> {
    u8::try_from(u32::from(ch))
        .ok()
        .filter(|&b| (1..=0x7F).contains(&b))
}

/// Returns `FloatAnchor` on the first floating position and `FloatDigit` on subsequent positions.
///
/// # Arguments
///
/// * `seen_anchor` - Mutable flag tracking whether the anchor slot has already been emitted.
const fn next_float_slot(seen_anchor: &mut bool) -> FastEditSlotOp {
    if *seen_anchor {
        FastEditSlotOp::FloatDigit
    } else {
        *seen_anchor = true;
        FastEditSlotOp::FloatAnchor
    }
}

/// Precomputed `10^0 ..= 10^19` powers in native 64-bit `u64` (eliminating 128-bit `__umodti3` / `__udivti3` on `wasm32`).
const POW10_U64: [u64; 20] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
    10_000_000_000_000_000_000,
];

/// Computes `10^exp` in `u128` (`0 <= exp <= 38`).
///
/// # Arguments
///
/// * `exp` - Decimal exponent (`0..=38`).
#[must_use]
const fn pow10_u128(exp: u8) -> u128 {
    let mut acc = 1_u128;
    let mut i = 0_u8;
    while i < exp {
        acc *= 10;
        i += 1;
    }
    acc
}

/// Formats `chunk` (`0 <= chunk < 10^count`, `1 <= count <= 18`) backward into `dst_slice` (`len == count`) using [`DIGIT_PAIRS_100`].
///
/// # Arguments
///
/// * `chunk` - Unsigned 64-bit integer chunk.
/// * `dst_slice` - Output ASCII digit slice initialized to `'0'`.
fn write_u64_digits_backward(mut chunk: u64, dst_slice: &mut [u8]) {
    let mut cursor = dst_slice.len();
    while cursor >= 2 && chunk >= 100 {
        let rem = usize::try_from(chunk % 100).unwrap_or(0);
        let pair_off = rem * 2;
        chunk /= 100;
        cursor -= 2;
        let _ = dst_slice
            .get_mut(cursor..cursor + 2)
            .zip(DIGIT_PAIRS_100.get(pair_off..pair_off + 2))
            .map(|(out2, src2)| out2.copy_from_slice(src2));
    }
    if chunk >= 10 {
        let pair_off = usize::try_from(chunk).unwrap_or(0) * 2;
        cursor = cursor.saturating_sub(2);
        let _ = dst_slice
            .get_mut(cursor..cursor + 2)
            .zip(DIGIT_PAIRS_100.get(pair_off..pair_off + 2))
            .map(|(out2, src2)| out2.copy_from_slice(src2));
    } else if chunk > 0 {
        cursor = cursor.saturating_sub(1);
        let dig = u8::try_from(chunk).unwrap_or(0);
        let _ = dst_slice.get_mut(cursor).map(|slot| *slot = b'0' + dig);
    }
}

/// Extracts `digits` (`1..=37`) right-aligned ASCII digits into `buf[..digits]` from `fitted_mag` (`< 10^digits`) with zero heap allocations.
///
/// # Arguments
///
/// * `fitted_mag` - Quantized modulo-truncated magnitude (`0 <= fitted_mag < 10^digits`).
/// * `digits` - Declared `PICTURE` digit count (`1..=37`).
/// * `buf` - Stack digit buffer initialized to `b'0'` (`len >= usize::from(digits)`).
fn extract_u128_digits_pairs(mut fitted_mag: u128, digits: u8, buf: &mut [u8; 38]) {
    /// 18-digit decimal chunk radix (`10^18`) for 64-bit fast division.
    const POW10_18: u128 = 1_000_000_000_000_000_000;
    let mut end = usize::from(digits);
    if end <= 19 {
        let mag64 = u64::try_from(fitted_mag).unwrap_or(0);
        if mag64 > 0 {
            let _ = buf
                .get_mut(..end)
                .map(|sub| write_u64_digits_backward(mag64, sub));
        }
        return;
    }
    while end > 18 && fitted_mag > 0 {
        let lo = u64::try_from(fitted_mag % POW10_18).unwrap_or(0);
        fitted_mag /= POW10_18;
        let _ = buf
            .get_mut(end - 18..end)
            .map(|sub| write_u64_digits_backward(lo, sub));
        end -= 18;
    }
    if fitted_mag > 0 {
        let hi = u64::try_from(fitted_mag).unwrap_or(0);
        let _ = buf
            .get_mut(..end)
            .map(|sub| write_u64_digits_backward(hi, sub));
    }
}

/// Rescales `raw_signed` by `scale_diff` (`dst_scale - src_scale`) with ISO `MOVE` truncation and modulo-`10^digits` wrapping,
/// using hardware 64-bit integer division whenever `digits <= 19` and `|raw_signed| <= u64::MAX`.
///
/// # Arguments
///
/// * `raw_signed` - Signed unpacked source integer.
/// * `scale_diff` - `i32::from(dst_scale) - i32::from(src_scale)`.
/// * `digits` - Destination `PICTURE` digit count (`1..=37`).
#[must_use]
fn rescale_and_fit_i128(raw_signed: i128, scale_diff: i32, digits: u8) -> u128 {
    let mag = raw_signed.unsigned_abs();
    if let (Ok(mag64), Some(&cap64)) = (u64::try_from(mag), POW10_U64.get(usize::from(digits))) {
        let res64 = match scale_diff.cmp(&0) {
            core::cmp::Ordering::Equal => mag64 % cap64,
            core::cmp::Ordering::Greater => {
                let up = usize::try_from(scale_diff).unwrap_or(0);
                if up >= usize::from(digits) {
                    0
                } else {
                    let rem_cap = POW10_U64
                        .get(usize::from(digits) - up)
                        .copied()
                        .unwrap_or(1);
                    let mul = POW10_U64.get(up).copied().unwrap_or(1);
                    (mag64 % rem_cap) * mul
                }
            }
            core::cmp::Ordering::Less => {
                let drop = usize::try_from(-scale_diff).unwrap_or(20);
                if let Some(&div64) = POW10_U64.get(drop) {
                    (mag64 / div64) % cap64
                } else {
                    0
                }
            }
        };
        return u128::from(res64);
    }
    let cap = pow10_u128(digits);
    match scale_diff.cmp(&0) {
        core::cmp::Ordering::Equal => mag % cap,
        core::cmp::Ordering::Greater => {
            let up = u32::try_from(scale_diff).unwrap_or(0);
            if up >= u32::from(digits) {
                0
            } else {
                let up_u8 = u8::try_from(up).unwrap_or(0);
                let rem_cap = pow10_u128(digits - up_u8);
                (mag % rem_cap) * pow10_u128(up_u8)
            }
        }
        core::cmp::Ordering::Less => {
            let drop = u32::try_from(-scale_diff).unwrap_or(39);
            if drop >= 39 {
                0
            } else {
                let div = pow10_u128(u8::try_from(drop).unwrap_or(38));
                (mag / div) % cap
            }
        }
    }
}

/// Renders an all-suppressed zero wire template (`!has_hard_digit && fitted_mag == 0`) directly into `dst`.
///
/// # Arguments
///
/// * `slot_bytes` - Wire slot opcodes (`&wire[10..]`).
/// * `is_asterisk` - Whether check-protection `'*'` fill is active.
/// * `decimal_char` - Physical decimal separator byte.
/// * `dst` - Destination buffer.
fn render_wire_all_suppressed_zero(
    slot_bytes: &[u8],
    is_asterisk: bool,
    decimal_char: u8,
    dst: &mut [u8],
) {
    let fill = if is_asterisk { b'*' } else { b' ' };
    dst.fill(fill);
    if is_asterisk {
        let mut out_pos = 0_usize;
        for &op in slot_bytes {
            match op {
                0 => {}
                5 => {
                    let _ = dst.get_mut(out_pos).map(|slot| *slot = decimal_char);
                    out_pos += 1;
                }
                12 | 13 => out_pos += 2,
                _ => out_pos += 1,
            }
        }
    }
}

/// Formats a signed `i128` value directly into `dst` using a serialized [`FastNumericEditTemplate`] wire slice with **zero heap allocations**.
///
/// # Arguments
///
/// * `raw_signed` - Unpacked signed source mantissa.
/// * `scale_diff` - `i32::from(dst_scale) - i32::from(src_scale)`.
/// * `wire` - Compact template bytes produced by [`FastNumericEditTemplate::encode_wire`].
/// * `dst` - Destination storage slice (`dst.len() == expected_byte_len`).
///
/// # Errors
///
/// Returns [`CoblangError::PictureCodec`] if `wire` is truncated/invalid or `dst.len()` mismatches `expected_byte_len`.
#[expect(
    clippy::too_many_lines,
    reason = "Single-pass zero-allocation wire interpreter covering all numeric-edited slot opcodes."
)]
pub fn format_i128_fast_wire(
    raw_signed: i128,
    scale_diff: i32,
    wire: &[u8],
    dst: &mut [u8],
) -> Result<()> {
    let Some(
        &[
            kind_tag,
            digits,
            _,
            _,
            flags,
            decimal_char,
            group_sep_char,
            float_tag,
            float_cur,
            expected_len,
        ],
    ) = wire.first_chunk::<10>()
    else {
        return Err(CoblangError::PictureCodec {
            picture: String::from("<fast-edit-wire>"),
            message: String::from("truncated FastNumericEditTemplate header"),
        });
    };
    let _ = FastNumericEditMaskKind::from_wire_tag(kind_tag)?;
    if !(1..=37).contains(&digits) || usize::from(expected_len) != dst.len() {
        return Err(CoblangError::PictureCodec {
            picture: String::from("<fast-edit-wire>"),
            message: String::from("invalid digits or destination length in fast edit"),
        });
    }
    let slot_bytes = wire.get(10..).unwrap_or(&[]);
    let is_signed = (flags & 1) != 0;
    let blank_when_zero = (flags & 2) != 0;
    let is_asterisk = (flags & 4) != 0;
    let has_hard_digit = (flags & 8) != 0;

    let fitted_mag = rescale_and_fit_i128(raw_signed, scale_diff, digits);
    let is_zero = fitted_mag == 0;
    if is_zero && blank_when_zero {
        dst.fill(b' ');
        return Ok(());
    }
    if is_zero && !has_hard_digit {
        render_wire_all_suppressed_zero(slot_bytes, is_asterisk, decimal_char, dst);
        return Ok(());
    }

    let is_neg = is_signed && !is_zero && raw_signed < 0;
    let mut dig_buf = [b'0'; 38];
    extract_u128_digits_pairs(fitted_mag, digits, &mut dig_buf);

    let fill = if is_asterisk { b'*' } else { b' ' };
    let float_char: Option<u8> = match float_tag {
        1 => Some(if is_neg { b'-' } else { b'+' }),
        2 => Some(if is_neg { b'-' } else { b' ' }),
        3 => Some(float_cur),
        _ => None,
    };

    let mut pending_float = float_char;
    let mut started = false;
    let mut seen_sup_or_float = false;
    let mut seen_anchor = false;
    let mut last_float_idx = 0_usize;
    let mut dig_idx = 0_usize;
    let mut out_pos = 0_usize;

    let flush_float =
        |started_flag: &mut bool, pending: &mut Option<u8>, last_idx: usize, out_buf: &mut [u8]| {
            if !*started_flag {
                *started_flag = true;
                if let Some(fb) = pending.take() {
                    let _ = out_buf.get_mut(last_idx).map(|slot| *slot = fb);
                }
            }
        };

    for &op in slot_bytes {
        match op {
            0 => flush_float(&mut started, &mut pending_float, last_float_idx, dst),
            1 => {
                let d = dig_buf.get(dig_idx).copied().unwrap_or(b'0');
                dig_idx += 1;
                flush_float(&mut started, &mut pending_float, last_float_idx, dst);
                let _ = dst.get_mut(out_pos).map(|slot| *slot = d);
                out_pos += 1;
            }
            2 => {
                seen_sup_or_float = true;
                let d = dig_buf.get(dig_idx).copied().unwrap_or(b'0');
                dig_idx += 1;
                let out_b = if started || d != b'0' {
                    flush_float(&mut started, &mut pending_float, last_float_idx, dst);
                    d
                } else {
                    fill
                };
                let _ = dst.get_mut(out_pos).map(|slot| *slot = out_b);
                out_pos += 1;
            }
            3 => {
                seen_sup_or_float = true;
                seen_anchor = true;
                last_float_idx = out_pos;
                let _ = dst.get_mut(out_pos).map(|slot| *slot = b' ');
                out_pos += 1;
            }
            4 => {
                seen_sup_or_float = true;
                let d = dig_buf.get(dig_idx).copied().unwrap_or(b'0');
                dig_idx += 1;
                let out_b = if started || d != b'0' {
                    flush_float(&mut started, &mut pending_float, last_float_idx, dst);
                    d
                } else {
                    last_float_idx = out_pos;
                    b' '
                };
                let _ = dst.get_mut(out_pos).map(|slot| *slot = out_b);
                out_pos += 1;
            }
            5 => {
                flush_float(&mut started, &mut pending_float, last_float_idx, dst);
                let _ = dst.get_mut(out_pos).map(|slot| *slot = decimal_char);
                out_pos += 1;
            }
            6..=9 => {
                let lit = match op {
                    6 => group_sep_char,
                    7 => b' ',
                    8 => b'0',
                    _ => b'/',
                };
                let out_b = if started || !seen_sup_or_float {
                    lit
                } else {
                    if seen_anchor {
                        last_float_idx = out_pos;
                    }
                    fill
                };
                let _ = dst.get_mut(out_pos).map(|slot| *slot = out_b);
                out_pos += 1;
            }
            10 => {
                let sgn_b = if is_neg { b'-' } else { b'+' };
                let _ = dst.get_mut(out_pos).map(|slot| *slot = sgn_b);
                out_pos += 1;
            }
            11 => {
                let sgn_b = if is_neg { b'-' } else { b' ' };
                let _ = dst.get_mut(out_pos).map(|slot| *slot = sgn_b);
                out_pos += 1;
            }
            12 | 13 => {
                let pair: &[u8; 2] = if !is_neg {
                    b"  "
                } else if op == 12 {
                    b"CR"
                } else {
                    b"DB"
                };
                let _ = dst
                    .get_mut(out_pos..out_pos + 2)
                    .map(|sub| sub.copy_from_slice(pair));
                out_pos += 2;
            }
            other if (other & 0x80) != 0 => {
                let _ = dst.get_mut(out_pos).map(|slot| *slot = other & 0x7F);
                out_pos += 1;
            }
            unknown => {
                return Err(CoblangError::PictureCodec {
                    picture: String::from("<fast-edit-wire>"),
                    message: format!("invalid slot opcode {unknown}"),
                });
            }
        }
    }
    if let Some(fb) = pending_float {
        let _ = dst.get_mut(last_float_idx).map(|slot| *slot = fb);
    }
    Ok(())
}
