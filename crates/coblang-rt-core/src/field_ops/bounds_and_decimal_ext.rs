//! Cohesive `bounds_and_decimal_ext` submodule for `field_ops`.

use super::{
    BoundCheckDisposition, DisplayStagingBuffer, InitStagingState, LAST_FLOAT_TO_DEC_F64_BITS,
    OwnedReplacementSource, RefModLengthArg, RuntimeBoundFailureMode, RuntimeMoveSourceKind,
    StagedInitReplacement, swap_utf16be_to_le,
};
use crate::LineAdvancing;
use crate::desc_codec::{
    DecodedTableSortPlan, FillerMembership, RedefinesMembership, RuntimeTableSortKey,
    decode_field_spec, decode_init_plan, decode_table_sort_plan,
};
use coblang_common::{CoblangError, DigitCount, Result, ScaleFactor};
use coblang_decimal::{FixedDecimal, FloatBinary128, RoundingMode, SignednessPolicy};
use coblang_hir::{
    DataCategory, FloatBinaryWidth, HirDisplayStyle, HirFigurative, HirSortDirection, HirType,
    NumericSignSpec, Signedness,
};
use coblang_pic::{
    InitTargetField, InitializeSpec, MoveFieldDesc, MoveSource, check_field_is_numeric,
    decode_numeric_field, execute_initialize, format_field_for_display,
};
use core::cmp::Ordering;
use std::io::Write;

/// Extracts `(DigitCount, ScaleFactor, SignednessPolicy)` for `DIVIDE ... REMAINDER` quotient calculation.
///
/// # Arguments
///
/// * `desc` - Quotient field descriptor.
pub(super) fn extract_quotient_capacity(
    desc: &MoveFieldDesc,
) -> (DigitCount, ScaleFactor, SignednessPolicy) {
    match &desc.ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => (
            *digits,
            *scale,
            if matches!(sign, NumericSignSpec::Unsigned) {
                SignednessPolicy::Unsigned
            } else {
                SignednessPolicy::Signed
            },
        ),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        }
        | HirType::NumericEdited {
            digits,
            scale,
            sign_capability: sign,
            ..
        } => (
            *digits,
            *scale,
            if *sign == Signedness::Signed {
                SignednessPolicy::Signed
            } else {
                SignednessPolicy::Unsigned
            },
        ),
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            trunc,
            ..
        } => {
            let eff_digits = match trunc {
                coblang_hir::TruncationPolicy::TruncateToPic => *digits,
                coblang_hir::TruncationPolicy::FullBinaryRange
                | coblang_hir::TruncationPolicy::BinaryNoTrunc => {
                    let hw = match *byte_width {
                        1 => 3,
                        2 => 5,
                        3 => 8,
                        4 => 10,
                        5..=7 => 18,
                        8 => 20,
                        _ => 38,
                    };
                    DigitCount::try_new(hw).unwrap_or(DigitCount::ONE)
                }
            };
            (
                eff_digits,
                *scale,
                if *sign == Signedness::Signed {
                    SignednessPolicy::Signed
                } else {
                    SignednessPolicy::Unsigned
                },
            )
        }
        _ => (
            DigitCount::try_new(38).unwrap_or(DigitCount::ONE),
            ScaleFactor::ZERO,
            SignednessPolicy::Signed,
        ),
    }
}

/// Captures the unscaled integer mantissa produced when moving a `FloatBinary` source into a fixed-point numeric destination.
///
/// # Arguments
///
/// * `src_bytes` - Stored IEEE-754 binary float bytes.
/// * `src_desc` - Source [`MoveFieldDesc`].
/// * `dst_desc` - Destination [`MoveFieldDesc`].
pub(super) fn record_float_to_dec_mantissa(
    src_bytes: &[u8],
    src_desc: &MoveFieldDesc,
    dst_desc: &MoveFieldDesc,
) {
    let (_, dst_scale, _) = extract_quotient_capacity(dst_desc);
    let bits = decode_numeric_field(src_bytes, src_desc)
        .and_then(|val| val.rescale(dst_scale.get(), RoundingMode::Truncation))
        .map_or(0_u64, |(scaled, _)| {
            let unscaled: String = scaled.to_string().chars().filter(|&c| c != '.').collect();
            unscaled.parse::<f64>().unwrap_or(0.0).to_bits()
        });
    LAST_FLOAT_TO_DEC_F64_BITS.store(bits, core::sync::atomic::Ordering::Relaxed);
}

/// Returns `true` when `bytes` holds an IEEE-754 `NaN` bit pattern for `COMP-1` (`Bits32`) or `COMP-2` (`Bits64`).
///
/// # Arguments
///
/// * `bytes` - Stored float bytes.
/// * `width` - Declared [`FloatBinaryWidth`].
pub(super) fn is_non_iso_ieee_nan(bytes: &[u8], width: FloatBinaryWidth) -> bool {
    match width {
        FloatBinaryWidth::Bits32 => <[u8; 4]>::try_from(bytes)
            .map(f32::from_ne_bytes)
            .is_ok_and(f32::is_nan),
        FloatBinaryWidth::Bits64 => <[u8; 8]>::try_from(bytes)
            .map(f64::from_ne_bytes)
            .is_ok_and(f64::is_nan),
        FloatBinaryWidth::Bits128 => false,
    }
}

/// Returns `true` when `bytes` holds a uniform printable ASCII byte whose low nibble is `>= 10` (e.g. `MOVE ALL '*'`).
///
/// # Arguments
///
/// * `bytes` - Stored float bytes.
/// * `width` - Declared [`FloatBinaryWidth`].
pub(super) fn is_non_digit_all_fill_float(bytes: &[u8], width: FloatBinaryWidth) -> bool {
    let expected_len = match width {
        FloatBinaryWidth::Bits32 => 4,
        FloatBinaryWidth::Bits64 => 8,
        FloatBinaryWidth::Bits128 => return false,
    };
    bytes.len() == expected_len
        && bytes.first().is_some_and(|&b0| {
            (0x20..=0x7E).contains(&b0) && (b0 & 0x0F) >= 10 && bytes.iter().all(|&b| b == b0)
        })
}

impl DisplayStagingBuffer {
    /// Creates an empty [`DisplayStagingBuffer`].
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Clears staged output bytes.
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Drains and returns all staged bytes, leaving the staging buffer empty.
    #[must_use]
    pub fn take_bytes(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.buf)
    }

    /// Appends raw literal or alphanumeric slice bytes verbatim.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw bytes to append.
    pub fn push_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Formats a typed COBOL field (`Zoned`, `Packed`, `Binary`, `Edited`, `Pointer`, `Float`) and appends it.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Stored field bytes.
    /// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if descriptor or numeric decoding fails.
    pub fn push_field(&mut self, bytes: &[u8], spec_bytes: &[u8]) -> Result<()> {
        let spec = decode_field_spec(spec_bytes)?;
        if let HirType::FloatBinary { width } = spec.desc.ty {
            if spec.desc.display_style == HirDisplayStyle::IsoPicWidth {
                if spec.packed_sign_rule == coblang_decimal::PackedSignPolicy::Ibm {
                    let formatted =
                        format_ibm_ieee_float_display(bytes, width, spec.desc.decimal_char)?;
                    self.buf.extend_from_slice(&formatted);
                    return Ok(());
                }
            } else if is_non_iso_ieee_nan(bytes, width) {
                self.buf.extend_from_slice(b"NaN");
                return Ok(());
            } else if is_non_digit_all_fill_float(bytes, width) {
                let f = f64::from_bits(
                    LAST_FLOAT_TO_DEC_F64_BITS.load(core::sync::atomic::Ordering::Relaxed),
                );
                let formatted = if width == FloatBinaryWidth::Bits32 {
                    let f32_val = coblang_decimal::narrow_f64_to_f32(f);
                    format_field_for_display(&f32_val.to_ne_bytes(), &spec.desc).unwrap_or_default()
                } else {
                    format_field_for_display(&f.to_ne_bytes(), &spec.desc).unwrap_or_default()
                };
                self.buf.extend_from_slice(&formatted);
                return Ok(());
            }
        }
        let formatted = format_field_for_display(bytes, &spec.desc)?;
        self.buf.extend_from_slice(&formatted);
        Ok(())
    }

    /// Appends uppercase hexadecimal nibble pairs (`FUNCTION HEX-OF(x)`) for each byte in `bytes`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw byte slice to hex-encode.
    pub fn push_hex_of(&mut self, bytes: &[u8]) {
        /// Uppercase hex alphabet.
        pub(super) const HEX: &[u8; 16] = b"0123456789ABCDEF";
        self.buf.reserve(bytes.len() * 2);
        for &b in bytes {
            let hi = usize::from(b >> 4);
            let lo = usize::from(b & 0x0F);
            self.buf.push(HEX.get(hi).copied().unwrap_or(b'0'));
            self.buf.push(HEX.get(lo).copied().unwrap_or(b'0'));
        }
    }

    /// Writes staged bytes + optional newline to `writer`, flushes `writer`, and clears the staging buffer.
    ///
    /// # Arguments
    ///
    /// * `advancing` - Whether to emit trailing LF (`0x0A`).
    /// * `writer` - Target output stream.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::Io`] if writing or flushing fails.
    pub fn flush_to(&mut self, advancing: LineAdvancing, writer: &mut dyn Write) -> Result<()> {
        if !self.buf.is_empty() {
            writer.write_all(&self.buf).map_err(CoblangError::from)?;
        }
        if advancing == LineAdvancing::AdvanceLine {
            writer.write_all(&[0x0A]).map_err(CoblangError::from)?;
        }
        self.buf.clear();
        writer.flush().map_err(CoblangError::from)
    }
}

impl OwnedReplacementSource {
    /// Borrows this owned replacement source as a [`MoveSource`].
    #[must_use]
    pub fn as_move_source(&self) -> MoveSource<'_> {
        match self {
            Self::Field { bytes, desc } => MoveSource::Field { bytes, desc },
            Self::AlphanumericLiteral(b) => MoveSource::AlphanumericLiteral(b),
            Self::NationalLiteralUtf16Le(b) => MoveSource::NationalLiteralUtf16Le(b),
            Self::Utf8Literal(b) => MoveSource::Utf8Literal(b),
            Self::Figurative(fig) => MoveSource::Figurative(fig.clone()),
            Self::Decimal(dec) => MoveSource::Decimal(*dec),
        }
    }
}

impl InitStagingState {
    /// Creates an empty [`InitStagingState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            replacements: Vec::new(),
        }
    }

    /// Clears staged `REPLACING` entries.
    pub fn clear(&mut self) {
        self.replacements.clear();
    }

    /// Appends a `REPLACING <category> BY <source>` rule.
    ///
    /// # Arguments
    ///
    /// * `category` - Target [`DataCategory`].
    /// * `kind` - Source operand kind.
    /// * `payload` - Snapshot of source operand bytes.
    /// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`] when `kind == Field`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `kind == Field` and `spec_bytes` is malformed, or `DecimalAscii` is invalid.
    pub fn push_replacement(
        &mut self,
        category: DataCategory,
        kind: RuntimeMoveSourceKind,
        payload: Vec<u8>,
        spec_bytes: &[u8],
    ) -> Result<()> {
        let source = match kind {
            RuntimeMoveSourceKind::Field => OwnedReplacementSource::Field {
                bytes: payload,
                desc: decode_field_spec(spec_bytes)?.desc,
            },
            RuntimeMoveSourceKind::AlphanumericLiteral => {
                OwnedReplacementSource::AlphanumericLiteral(payload)
            }
            RuntimeMoveSourceKind::FigZero => {
                OwnedReplacementSource::Figurative(HirFigurative::Zero)
            }
            RuntimeMoveSourceKind::FigSpace => {
                OwnedReplacementSource::Figurative(HirFigurative::Space)
            }
            RuntimeMoveSourceKind::FigHigh => {
                OwnedReplacementSource::Figurative(HirFigurative::HighValue)
            }
            RuntimeMoveSourceKind::FigLow => {
                OwnedReplacementSource::Figurative(HirFigurative::LowValue)
            }
            RuntimeMoveSourceKind::FigQuote => {
                OwnedReplacementSource::Figurative(HirFigurative::Quote)
            }
            RuntimeMoveSourceKind::FigNull => {
                OwnedReplacementSource::Figurative(HirFigurative::Null)
            }
            RuntimeMoveSourceKind::FigAll => {
                OwnedReplacementSource::Figurative(HirFigurative::All(payload))
            }
            RuntimeMoveSourceKind::DecimalAscii => {
                let text =
                    core::str::from_utf8(&payload).map_err(|_err| CoblangError::DecimalDomain {
                        operation: coblang_common::DecimalOpKind::InitializeReplacing,
                        message: String::from("non-UTF8 decimal ASCII replacement"),
                    })?;
                OwnedReplacementSource::Decimal(FixedDecimal::parse_str(text)?)
            }
            RuntimeMoveSourceKind::NationalLiteral => {
                OwnedReplacementSource::NationalLiteralUtf16Le(swap_utf16be_to_le(&payload))
            }
            RuntimeMoveSourceKind::Utf8Literal => OwnedReplacementSource::Utf8Literal(payload),
        };
        self.replacements
            .push(StagedInitReplacement { category, source });
        Ok(())
    }

    /// Decodes `plan_bytes`, expands flattened `OCCURS` repetitions, and executes `INITIALIZE` on `buf`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Mutable target storage slice starting at the initialized item's address.
    /// * `plan_bytes` - Serialized [`crate::desc_codec::DecodedInitPlan`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `plan_bytes` is malformed or any target slice lies out of bounds.
    pub fn execute_plan(&mut self, buf: &mut [u8], plan_bytes: &[u8]) -> Result<()> {
        let plan = decode_init_plan(plan_bytes)?;
        let borrowed_reps: Vec<(DataCategory, MoveSource<'_>)> = self
            .replacements
            .iter()
            .map(|rep| (rep.category, rep.source.as_move_source()))
            .collect();

        let spec = InitializeSpec {
            filler_policy: plan.filler_policy,
            to_value_mask: plan.to_value_mask,
            replacements: &borrowed_reps,
            default_mode: plan.default_mode,
        };

        let mut res = Ok(());
        for entry in &plan.entries {
            if let Err(e) = apply_init_entry_streaming(buf, entry, &spec) {
                res = Err(e);
                break;
            }
        }
        self.replacements.clear();
        res
    }
}

/// Applies one [`crate::desc_codec::RuntimeInitEntry`] across all `entry.dims` occurrences with zero heap allocation
/// (computing the element pattern ONCE and `copy_from_slice`ing across repeated occurrences!).
///
/// # Arguments
///
/// * `buf` - Mutable target buffer.
/// * `entry` - Decoded elementary initialization entry.
/// * `spec` - Active [`InitializeSpec`].
///
/// # Errors
///
/// Returns `CoblangError::PictureCodec` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn apply_init_entry_streaming(
    buf: &mut [u8],
    entry: &crate::desc_codec::RuntimeInitEntry,
    spec: &InitializeSpec<'_>,
) -> Result<()> {
    if buf.is_empty() && entry.dims.iter().any(|&(c, _)| c == u32::MAX) {
        return Ok(());
    }
    let mut elem_len = entry.byte_len as usize;
    let first_off = entry.offset as usize;
    let mut eff_desc = entry.desc.clone();
    if first_off == 0 && entry.dims.is_empty() && !buf.is_empty() && buf.len() < elem_len {
        let clamped = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        match &mut eff_desc.ty {
            HirType::Alphanumeric { byte_len, .. } | HirType::Alphabetic { byte_len, .. } => {
                *byte_len = clamped;
                elem_len = buf.len();
            }
            HirType::Group {
                static_byte_len, ..
            } => {
                *static_byte_len = clamped;
                elem_len = buf.len();
            }
            _ => {}
        }
    }
    let first_end = first_off.saturating_add(elem_len);
    if first_end > buf.len() {
        return Err(CoblangError::PictureCodec {
            picture: String::from("INITIALIZE"),
            message: format!(
                "INITIALIZE target slice {first_off}..{first_end} exceeds buffer length {}",
                buf.len()
            ),
        });
    }
    let is_filler = entry.filler == FillerMembership::FillerField;
    let is_redefined = entry.redefines == RedefinesMembership::RedefinesAlias;
    if is_redefined || (is_filler && spec.filler_policy == coblang_pic::FillerPolicy::SkipFiller) {
        return Ok(());
    }
    let cat = eff_desc.category();
    let has_rep = spec.replacements.iter().any(|(c, _)| *c == cat);
    if !has_rep && !spec.to_value_mask.is_empty() && !spec.to_value_mask.contains(cat) {
        return Ok(());
    }
    if !has_rep
        && entry.value_bytes.is_none()
        && spec.default_mode == coblang_pic::DefaultInitMode::ValueOnlySkipUnvalued
    {
        return Ok(());
    }

    // Initialize the first element in place using `execute_initialize`, then if `entry.dims` repeats
    // AND the element was actually modified (not a skipped pointer/index), memcpy that exact `elem_len`
    // pattern across all remaining occurrences in `O(1)` per occurrence!
    let before_first = buf.get(first_off..first_end).map_or_default(<[u8]>::to_vec);
    let is_index_ty = eff_desc.ty == HirType::Index;
    let single = [InitTargetField {
        offset: first_off,
        byte_len: elem_len,
        desc: eff_desc,
        is_filler,
        is_redefined,
        value_bytes: entry.value_bytes.as_deref(),
    }];
    execute_initialize(buf, &single, spec)?;
    if !has_rep
        && entry.value_bytes.is_none()
        && is_index_ty
        && let coblang_pic::DefaultInitMode::DefaultByteUnvalued(fb) = spec.default_mode
        && elem_len == 8
    {
        let raw_idx = i64::from(i32::from_ne_bytes([fb; 4]));
        for (dst_b, src_b) in buf.iter_mut().skip(first_off).zip(raw_idx.to_ne_bytes()) {
            *dst_b = src_b;
        }
    }

    let Some((&(leaf_cnt, leaf_stride), outer_dims)) = entry.dims.split_last() else {
        return Ok(());
    };
    let pattern = buf.get(first_off..first_end).map_or_default(<[u8]>::to_vec);
    // Skip untouched categories (e.g. `Pointer`/`Index` under `StandardCobol` without `REPLACING`):
    if pattern == before_first
        && matches!(
            entry.desc.category(),
            DataCategory::Pointer | DataCategory::Index | DataCategory::ObjectReference
        )
        && spec.default_mode == coblang_pic::DefaultInitMode::StandardCobol
    {
        return Ok(());
    }
    splat_pattern_across_dims(
        buf,
        first_off,
        outer_dims,
        (leaf_cnt.max(1) as usize, leaf_stride as usize),
        &pattern,
        true,
    )
}

/// Copies `pattern` across every multi-dimensional occurrence in `outer_dims` and innermost `leaf_dim`
/// (skipping the already-written `(0,0,...)` origin).
///
/// # Arguments
///
/// * `buf` - Mutable target buffer.
/// * `base_off` - Current dimension byte offset.
/// * `outer_dims` - Remaining outer `(count, stride)` pairs.
/// * `leaf_dim` - Innermost `(count, stride)` pair.
/// * `pattern` - Pre-formatted elementary byte pattern.
/// * `is_origin` - `true` when all outer indices so far are `0`.
///
/// # Errors
///
/// Returns `CoblangError::PictureCodec` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn splat_pattern_across_dims(
    buf: &mut [u8],
    base_off: usize,
    outer_dims: &[(u32, u32)],
    leaf_dim: (usize, usize),
    pattern: &[u8],
    is_origin: bool,
) -> Result<()> {
    if let Some((&(cnt, stride), rest)) = outer_dims.split_first() {
        let n = cnt.max(1) as usize;
        let st = stride as usize;
        for i in 0..n {
            let off = base_off.saturating_add(i.saturating_mul(st));
            splat_pattern_across_dims(buf, off, rest, leaf_dim, pattern, is_origin && i == 0)?;
        }
    } else {
        let (leaf_n, leaf_st) = leaf_dim;
        let total_len = buf.len();
        let plen = pattern.len();
        let is_unbounded = leaf_n == u32::MAX as usize;
        for i in usize::from(is_origin)..leaf_n {
            let off = base_off.saturating_add(i.saturating_mul(leaf_st));
            let end = off.saturating_add(plen);
            if is_unbounded && end > total_len {
                break;
            }
            let dst = buf
                .get_mut(off..end)
                .ok_or_else(|| CoblangError::PictureCodec {
                    picture: String::from("INITIALIZE"),
                    message: format!(
                        "INITIALIZE table element {off}..{end} exceeds buffer length {total_len}"
                    ),
                })?;
            dst.copy_from_slice(pattern);
        }
    }
    Ok(())
}

/// Formats and classifies a detected runtime `EC-BOUND-*` violation.
///
/// # Arguments
///
/// * `ec_name` - Canonical ISO `EC-BOUND-*` name.
/// * `diag_line` - Formatted diagnostic line (including trailing newline).
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `err_out` - Diagnostic writer used when `mode == RuntimeBoundFailureMode::FatalAbort`.
pub(super) fn report_bound_violation(
    ec_name: &'static str,
    diag_line: &str,
    mode: RuntimeBoundFailureMode,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    match mode {
        RuntimeBoundFailureMode::RecordOnly => BoundCheckDisposition::RecordedNonFatal(ec_name),
        RuntimeBoundFailureMode::FatalAbort => {
            let _ignored = err_out.write_all(diag_line.as_bytes());
            let _ignored = err_out.flush();
            BoundCheckDisposition::FatalAbortExitOne(ec_name)
        }
    }
}

/// Validates an `OCCURS min TO max TIMES DEPENDING ON odo` object value against `min..=max` (`EC-BOUND-ODO`).
///
/// # Arguments
///
/// * `odo_val` - Current runtime integer value of the `DEPENDING ON` item.
/// * `min_val` - Minimum declared occurrence count (`>= 0`).
/// * `max_val` - Maximum declared occurrence count (`>= min_val`).
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `loc_str` - Source `file:line` location prefix.
/// * `err_out` - Diagnostic stream for fatal aborts.
pub fn evaluate_odo_bound(
    odo_val: i64,
    min_val: i64,
    max_val: i64,
    mode: RuntimeBoundFailureMode,
    loc_str: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    if odo_val >= min_val && odo_val <= max_val {
        BoundCheckDisposition::Pass
    } else {
        let mut parts = loc_str.splitn(3, '\t');
        let file_line = parts.next().unwrap_or(loc_str);
        let odo_name = parts.next().unwrap_or("?");
        let table_name = parts.next().unwrap_or(odo_name);
        let line = if odo_val < min_val {
            format!(
                "libcob: {file_line}: error: OCCURS DEPENDING ON '{odo_name}' out of bounds: {odo_val}\nnote: minimum subscript for '{table_name}': {min_val}\n"
            )
        } else {
            format!(
                "libcob: {file_line}: error: OCCURS DEPENDING ON '{odo_name}' out of bounds: {odo_val}\nnote: maximum subscript for '{table_name}': {max_val}\n"
            )
        };
        report_bound_violation("EC-BOUND-ODO", &line, mode, err_out)
    }
}

/// Validates a 1-based table subscript or index occurrence number against `1..=max_val` (`EC-BOUND-SUBSCRIPT`).
///
/// # Arguments
///
/// * `idx_val` - Evaluated 1-based subscript value.
/// * `max_val` - Active upper occurrence bound (`dim.max` or active `DEPENDING ON` count).
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `loc_str` - Source `file:line` location prefix.
/// * `err_out` - Diagnostic stream for fatal aborts.
pub fn evaluate_subscript_bound(
    idx_val: i64,
    max_val: i64,
    mode: RuntimeBoundFailureMode,
    loc_str: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    if idx_val >= 1 && idx_val <= max_val {
        BoundCheckDisposition::Pass
    } else {
        let mut parts = loc_str.splitn(3, '\t');
        let file_line = parts.next().unwrap_or(loc_str);
        let item_name = parts.next().unwrap_or("?");
        let is_odo = parts.next().is_some_and(|tag| tag == "odo");
        let line = if idx_val < 1 {
            format!(
                "libcob: {file_line}: error: subscript of '{item_name}' out of bounds: {idx_val}\n"
            )
        } else if is_odo {
            format!(
                "libcob: {file_line}: error: subscript of '{item_name}' out of bounds: {idx_val}\nnote: current maximum subscript for '{item_name}': {max_val}\n"
            )
        } else {
            format!(
                "libcob: {file_line}: error: subscript of '{item_name}' out of bounds: {idx_val}\nnote: maximum subscript for '{item_name}': {max_val}\n"
            )
        };
        report_bound_violation("EC-BOUND-SUBSCRIPT", &line, mode, err_out)
    }
}

/// Validates a 1-based `(offset : [length])` reference modification slice against `base_len` (`EC-BOUND-REF-MOD`).
///
/// # Arguments
///
/// * `base_len` - Active item size in character units (`>= 0`).
/// * `offset` - 1-based start offset.
/// * `len_arg` - Optional explicit length operand.
/// * `mode` - Non-fatal record vs fatal abort policy.
/// * `loc_str` - Source `file:line` location prefix.
/// * `err_out` - Diagnostic stream for fatal aborts.
pub fn evaluate_refmod_bound(
    base_len: i64,
    offset: i64,
    len_arg: RefModLengthArg,
    mode: RuntimeBoundFailureMode,
    loc_str: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    let offset_bad = offset < 1 || offset > base_len;
    let (len_bad, min_len, req_len) = match len_arg {
        RefModLengthArg::Omitted => (false, 0_i64, 0_i64),
        RefModLengthArg::Explicit(len) => (
            len < 1 || i128::from(offset) - 1 + i128::from(len) > i128::from(base_len),
            1,
            len,
        ),
        RefModLengthArg::ExplicitZeroAllowed(len) => (
            len < 0 || (len > 0 && i128::from(offset) - 1 + i128::from(len) > i128::from(base_len)),
            0,
            len,
        ),
    };
    if !offset_bad && !len_bad {
        BoundCheckDisposition::Pass
    } else {
        let (file_line, item_name) = loc_str.split_once('\t').unwrap_or((loc_str, "?"));
        let line = if offset < 1 {
            format!("libcob: {file_line}: error: offset of '{item_name}' out of bounds: {offset}\n")
        } else if offset > base_len {
            format!(
                "libcob: {file_line}: error: offset of '{item_name}' out of bounds: {offset}, maximum: {base_len}\n"
            )
        } else if req_len < min_len {
            format!(
                "libcob: {file_line}: error: length of '{item_name}' out of bounds: {req_len}\n"
            )
        } else if req_len > base_len {
            format!(
                "libcob: {file_line}: error: length of '{item_name}' out of bounds: {req_len}, maximum: {base_len}\n"
            )
        } else {
            format!(
                "libcob: {file_line}: error: length of '{item_name}' out of bounds: {req_len}, starting at: {offset}, maximum: {base_len}\n"
            )
        };
        report_bound_violation("EC-BOUND-REF-MOD", &line, mode, err_out)
    }
}

/// Validates that a `BASED` or `LINKAGE` base pointer is non-null before dereferencing (`EC-DATA-PTR-NULL`).
///
/// # Arguments
///
/// * `addr` - Base pointer address cast to `usize` (`0` = `NULL`).
/// * `loc_str` - Source `file:line` location text.
/// * `root_name` - Original name of the `01`/`77` `BASED` or `LINKAGE` root item.
/// * `item_name` - Original name of the accessed item (`""` or equal to `root_name` when accessing root directly).
/// * `err_out` - Diagnostic writer receiving the fatal error line.
pub fn evaluate_based_pointer(
    addr: usize,
    loc_str: &str,
    root_name: &str,
    item_name: &str,
    err_out: &mut dyn Write,
) -> BoundCheckDisposition {
    if addr != 0 {
        return BoundCheckDisposition::Pass;
    }
    let line = root_name.strip_prefix("L:").map_or_else(|| if item_name.is_empty() || item_name == root_name {
        format!("libcob: {loc_str}: error: BASED/LINKAGE item '{root_name}' has NULL address\n")
    } else {
        format!(
            "libcob: {loc_str}: error: BASED/LINKAGE item '{root_name}' (accessed by '{item_name}') has NULL address\n"
        )
    }, |lk_root| if item_name.is_empty() || item_name == lk_root {
            format!("libcob: {loc_str}: error: LINKAGE item '{lk_root}' not passed by caller\n")
        } else {
            format!(
                "libcob: {loc_str}: error: LINKAGE item '{lk_root}' (accessed by '{item_name}') not passed by caller\n"
            )
        });
    report_bound_violation(
        "EC-DATA-PTR-NULL",
        &line,
        RuntimeBoundFailureMode::FatalAbort,
        err_out,
    )
}

/// Validates that a `USAGE DISPLAY` or `PACKED-DECIMAL` source field holds valid numeric digits and sign
/// (`EC-DATA-INCOMPATIBLE`, `0030`), returning the formatted `libcob:` fatal diagnostic on violation.
///
/// # Arguments
///
/// * `bytes` - Raw source storage bytes.
/// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`] of the source field.
/// * `loc_str` - Tab-separated `"<file>:<line>\t<field_name>"` location and identifier.
#[must_use]
pub fn format_non_numeric_error(bytes: &[u8], spec_bytes: &[u8], loc_str: &str) -> Option<String> {
    use core::fmt::Write as _;
    let Ok(spec) = decode_field_spec(spec_bytes) else {
        return None;
    };
    let (type_label, is_hex_repr) = match spec.desc.ty {
        HirType::ZonedDecimal { .. } => ("NUMERIC DISPLAY", false),
        HirType::PackedDecimal {
            sign,
            unsigned_comp6,
            ..
        } => {
            let lbl = if unsigned_comp6 == coblang_hir::Comp6Mode::UnsignedComp6 {
                "PACKED-DECIMAL (COMP-6)"
            } else if sign == Signedness::Unsigned {
                "PACKED-DECIMAL (unsigned)"
            } else {
                "PACKED-DECIMAL"
            };
            (lbl, true)
        }
        _ => return None,
    };
    if check_field_is_numeric(bytes, &spec.desc, spec.packed_sign_rule) {
        return None;
    }
    let (file_line, item_name) = loc_str.split_once('\t').unwrap_or((loc_str, "?"));
    let mut val_repr = String::with_capacity(bytes.len() * 4 + 4);
    val_repr.push('\'');
    if is_hex_repr {
        val_repr.push_str("0x");
        for &b in bytes {
            let _ignored = write!(val_repr, "{b:02x}");
        }
    } else {
        for &b in bytes {
            if (0x20..=0x7E).contains(&b) {
                val_repr.push(char::from(b));
            } else {
                let _ignored = write!(val_repr, "\\{b:03o}");
            }
        }
    }
    val_repr.push('\'');
    Some(format!(
        "libcob: {file_line}: error: '{item_name}' (Type: {type_label}) not numeric: {val_repr}\n"
    ))
}

/// Sorts `count` contiguous elements of an in-memory COBOL table in `buf` stably according to `plan_bytes`.
///
/// # Arguments
///
/// * `buf` - Mutable table storage starting at element `1`.
/// * `count` - Active occurrence count (`0..=max`).
/// * `plan_bytes` - Serialized [`DecodedTableSortPlan`].
///
/// # Errors
///
/// Returns [`CoblangError`] if `plan_bytes` is malformed or `count * stride > buf.len()`.
pub fn runtime_sort_table(buf: &mut [u8], count: usize, plan_bytes: &[u8]) -> Result<()> {
    let plan: DecodedTableSortPlan = decode_table_sort_plan(plan_bytes)?;
    let stride = plan.stride.max(1) as usize;
    let required = count.saturating_mul(stride);
    if required > buf.len() {
        return Err(CoblangError::SortMerge {
            message: format!(
                "table SORT range 0..{required} exceeds buffer length {}",
                buf.len()
            ),
        });
    }
    if count <= 1 || plan.keys.is_empty() {
        return Ok(());
    }

    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a_idx, &b_idx| {
        let a_elem = buf.get(a_idx * stride..(a_idx + 1) * stride).unwrap_or(&[]);
        let b_elem = buf.get(b_idx * stride..(b_idx + 1) * stride).unwrap_or(&[]);
        compare_table_elements(a_elem, b_elem, &plan.keys, plan.collating_ranks.as_ref())
    });

    let mut sorted = Vec::with_capacity(required);
    for idx in order {
        sorted.extend_from_slice(buf.get(idx * stride..(idx + 1) * stride).unwrap_or(&[]));
    }
    for (dst_b, src_b) in buf.iter_mut().zip(sorted) {
        *dst_b = src_b;
    }
    Ok(())
}

/// Compares two table element slices across `keys` in lexicographic precedence order.
///
/// # Arguments
///
/// * `a_elem` - Left element byte slice.
/// * `b_elem` - Right element byte slice.
/// * `keys` - Ordered [`RuntimeTableSortKey`] slice.
/// * `collating_ranks` - Optional 256-byte ordinal collation rank table.
pub(super) fn compare_table_elements(
    a_elem: &[u8],
    b_elem: &[u8],
    keys: &[RuntimeTableSortKey],
    collating_ranks: Option<&[u8; 256]>,
) -> Ordering {
    for key in keys {
        let start = key.rel_offset as usize;
        let end = start.saturating_add(key.byte_len as usize);
        let a_slice = a_elem.get(start..end).unwrap_or(&[]);
        let b_slice = b_elem.get(start..end).unwrap_or(&[]);
        let raw_ord = if matches!(
            key.spec.desc.category(),
            DataCategory::Numeric | DataCategory::Index
        ) {
            let av = decode_numeric_field(a_slice, &key.spec.desc).unwrap_or(FixedDecimal::ZERO);
            let bv = decode_numeric_field(b_slice, &key.spec.desc).unwrap_or(FixedDecimal::ZERO);
            av.cmp_numeric(&bv)
        } else {
            compare_equal_len_bytes(a_slice, b_slice, collating_ranks)
        };
        let directed = match key.direction {
            HirSortDirection::Ascending => raw_ord,
            HirSortDirection::Descending => raw_ord.reverse(),
        };
        if directed != Ordering::Equal {
            return directed;
        }
    }
    Ordering::Equal
}

/// Compares two equal-length alphanumeric/group slices using optional `collating_ranks`.
///
/// # Arguments
///
/// * `lhs` - Left key byte slice.
/// * `rhs` - Right key byte slice.
/// * `collating_ranks` - Optional 256-byte ordinal weight table.
pub(super) fn compare_equal_len_bytes(
    lhs: &[u8],
    rhs: &[u8],
    collating_ranks: Option<&[u8; 256]>,
) -> Ordering {
    for (&lb, &rb) in lhs.iter().zip(rhs.iter()) {
        let (lw, rw) = collating_ranks.map_or((lb, rb), |ranks| {
            (
                ranks.get(usize::from(lb)).copied().unwrap_or(lb),
                ranks.get(usize::from(rb)).copied().unwrap_or(rb),
            )
        });
        if lw != rw {
            return lw.cmp(&rw);
        }
    }
    Ordering::Equal
}

/// Formats a `COMP-1` (`-.9(8)E-99`) or `COMP-2` (`-.9(17)E-99`) IEEE float per IBM Enterprise COBOL.
///
/// # Arguments
///
/// * `bytes` - Raw native-endian field storage (`4`, `8`, or `16` bytes).
/// * `width` - IEEE binary floating-point width.
/// * `dec_ch` - Decimal-point separator byte (`b'.'` or `b','`).
///
/// # Errors
///
/// Returns [`CoblangError::DecimalDomain`] if `bytes` has invalid length or encodes `NaN`/`Inf`.
pub(super) fn format_ibm_ieee_float_display(
    bytes: &[u8],
    width: FloatBinaryWidth,
    dec_ch: u8,
) -> Result<Vec<u8>> {
    let val = match width {
        FloatBinaryWidth::Bits32 => {
            let arr: [u8; 4] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 4 bytes, got {}", bytes.len()),
                })?;
            f64::from(f32::from_ne_bytes(arr))
        }
        FloatBinaryWidth::Bits64 => {
            let arr: [u8; 8] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 8 bytes, got {}", bytes.len()),
                })?;
            f64::from_ne_bytes(arr)
        }
        FloatBinaryWidth::Bits128 => {
            let arr: [u8; 16] = bytes
                .try_into()
                .map_err(|_err| CoblangError::DecimalDomain {
                    operation: coblang_common::DecimalOpKind::FormatDisplay,
                    message: format!("expected 16 bytes, got {}", bytes.len()),
                })?;
            FloatBinary128::from_ne_bytes(arr).to_f64()?
        }
    };
    if !val.is_finite() {
        return Err(CoblangError::DecimalDomain {
            operation: coblang_common::DecimalOpKind::FormatDisplay,
            message: format!("non-finite IEEE float `{val}`"),
        });
    }
    let mant_len: usize = match width {
        FloatBinaryWidth::Bits32 => 8,
        FloatBinaryWidth::Bits64 | FloatBinaryWidth::Bits128 => 17,
    };
    let sign_b = if val.is_sign_negative() && val != 0.0 {
        b'-'
    } else {
        b' '
    };
    let mut out = Vec::with_capacity(mant_len + 6);
    out.push(sign_b);
    out.push(dec_ch);
    if val == 0.0 {
        out.resize(out.len() + mant_len, b'0');
        out.extend_from_slice(b"E 00");
        return Ok(out);
    }
    let sci_prec = match width {
        FloatBinaryWidth::Bits32 => 6_usize,
        FloatBinaryWidth::Bits64 | FloatBinaryWidth::Bits128 => 15_usize,
    };
    let sci = format!("{:.*e}", sci_prec, val.abs());
    let (mant_raw, exp_raw) = sci.split_once('e').unwrap_or((&sci, "0"));
    for b in mant_raw.bytes() {
        if b.is_ascii_digit() {
            out.push(b);
        }
    }
    out.resize(mant_len + 2, b'0');
    let ibm_exp = exp_raw.parse::<i32>().unwrap_or(0) + 1;
    out.push(b'E');
    out.push(if ibm_exp < 0 { b'-' } else { b' ' });
    let abs_exp = ibm_exp.unsigned_abs();
    let exp_str = format!("{abs_exp:02}");
    out.extend_from_slice(exp_str.as_bytes());
    Ok(out)
}
