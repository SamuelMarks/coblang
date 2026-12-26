//! Cohesive `dispatch_math_dt_str` submodule for `m12_abi`.

use super::frame_stack::lock_m12;
use super::locale_and_charset::{
    build_collation_bytes, collect_alpha_series, collect_collated_alpha_vecs,
    collect_numeric_series, effective_runtime_clock, eval_convert_intrinsic,
    extract_numval_c_options, is_alpha_series_frame, resolve_active_locale, scan_cstr_bytes,
    trim_national_utf16, unicode_arg_at, utf16be_to_ibm1140,
};
use super::{BytesArgTag, M12BytesEvalResult, M12EvalFrame, NationalCharsetMode, StagedM12Arg};
use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{FixedDecimal, RoundingMode, SignednessPolicy};
use coblang_intrinsics::datetime::{
    dt_combined_datetime_gcobol, dt_date_of_integer, dt_date_to_yyyymmdd, dt_day_of_integer,
    dt_day_to_yyyyddd, dt_integer_of_date, dt_integer_of_day, dt_integer_of_formatted_date,
    dt_seconds_from_formatted_time, dt_seconds_past_midnight, dt_test_date_yyyymmdd,
    dt_test_day_yyyyddd, dt_test_formatted_datetime, dt_year_to_yyyy,
};
use coblang_intrinsics::math::{
    math_abs, math_acos, math_asin, math_atan, math_cos, math_e, math_exp, math_exp10,
    math_factorial, math_fraction_part, math_highest_algebraic, math_integer, math_integer_part,
    math_log, math_log10, math_lowest_algebraic, math_mod, math_pi, math_rem, math_sign, math_sin,
    math_smallest_algebraic, math_sqrt, math_tan,
};
use coblang_intrinsics::meta_unicode::{
    NationalByteOrder, meta_content_of, meta_ulength, meta_upos, meta_usupplementary, meta_uvalid,
    meta_uwidth,
};
use coblang_intrinsics::stats::{
    AlphaSeriesArg, RandomSeed, expand_numeric_series, stats_annuity, stats_max_alpha,
    stats_max_series, stats_mean, stats_median, stats_midrange, stats_min_alpha, stats_min_series,
    stats_ord_max_alpha, stats_ord_max_series, stats_ord_min_alpha, stats_ord_min_series,
    stats_present_value, stats_random, stats_range, stats_standard_deviation, stats_sum_series,
    stats_variance,
};
use coblang_intrinsics::strings::{
    CaseSensitivity, CollatingTable, FindStringMode, FindStringSpec, MeasuredItem, NumericBase,
    SubstituteOccurrence, SubstituteRule, TrimDirection, str_baseconvert, str_bit_of,
    str_bit_to_char, str_boolean_of_integer, str_byte_length, str_char, str_find_string,
    str_hex_of, str_hex_to_char, str_integer_of_boolean, str_length, str_locale_compare,
    str_numval, str_numval_c, str_numval_f, str_ord, str_standard_compare, str_stored_char_length,
    str_substitute_case, str_substitute_with_rules, str_test_numval, str_test_numval_c,
    str_test_numval_f, str_trim_seq,
};
use coblang_intrinsics::{AlgebraicTargetSpec, IntrinsicId, ec_argument_function};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_rt_core::with_global_runtime;

/// Truncates `dec` toward zero and extracts an `i64` (returning `EC-ARGUMENT-FUNCTION` if out of `i64` range).
///
/// # Arguments
///
/// * `dec` - Input [`FixedDecimal`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] (`EC-ARGUMENT-FUNCTION`) if `dec` cannot fit in `i64`.
pub(super) fn decimal_to_i64(dec: &FixedDecimal) -> Result<i64> {
    let mant = if dec.scale() == 0 {
        dec.mantissa()
    } else {
        dec.rescale_scale_factor(ScaleFactor::ZERO, RoundingMode::Truncation)
            .0
            .mantissa()
    };
    mant.to_i128()
        .and_then(|v| i64::try_from(v).ok())
        .ok_or_else(|| ec_argument_function("INTEGER", dec.to_string(), "value out of i64 range"))
}

/// Extracts `StagedM12Arg::Decimal` at `idx`, parsing ASCII digits if staged as `Bytes` or defaulting to `FixedDecimal::ZERO`.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `idx` - Zero-based argument index.
#[must_use]
pub(super) fn dec_arg_at(frame: &M12EvalFrame, idx: usize) -> FixedDecimal {
    match frame.args.get(idx) {
        Some(StagedM12Arg::Decimal(d)) => *d,
        Some(StagedM12Arg::Bytes(b, _)) => {
            str_numval(b, frame.dec_point).unwrap_or(FixedDecimal::ZERO)
        }
        _ => FixedDecimal::ZERO,
    }
}

/// Extracts `StagedM12Arg::Bytes` at `idx`, defaulting to `&[]`.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `idx` - Zero-based argument index.
#[must_use]
pub(super) fn bytes_arg_at(frame: &M12EvalFrame, idx: usize) -> &[u8] {
    match frame.args.get(idx) {
        Some(StagedM12Arg::Bytes(b, BytesArgTag::Utf8FixedChars(mc))) => {
            coblang_pic::utf8_active_prefix(b.as_slice(), *mc)
        }
        Some(StagedM12Arg::Bytes(b, _)) => b.as_slice(),
        _ => &[],
    }
}

/// Converts `Result<Vec<u8>>` into M12 byte evaluation error `(EC-ARGUMENT-FUNCTION, fallback)`.
///
/// # Arguments
///
/// * `res` - Intrinsic evaluation result.
/// * `fallback` - Default byte payload on `EC-ARGUMENT-FUNCTION`.
///
/// # Errors
///
/// Returns `Err((ExceptionCode::EcArgumentFunction, fallback.to_vec()))` when `res` is `Err`.
pub(super) fn bytes_ok_or(
    res: Result<Vec<u8>>,
    fallback: &[u8],
) -> core::result::Result<Vec<u8>, (ExceptionCode, Vec<u8>)> {
    res.map_or_else(
        |_| Err((ExceptionCode::EcArgumentFunction, fallback.to_vec())),
        Ok,
    )
}

/// Converts `Result<String>` into M12 byte evaluation error `(EC-ARGUMENT-FUNCTION, fallback)`.
///
/// # Arguments
///
/// * `res` - Intrinsic evaluation result.
/// * `fallback` - Default byte payload on `EC-ARGUMENT-FUNCTION`.
///
/// # Errors
///
/// Returns `Err((ExceptionCode::EcArgumentFunction, fallback.to_vec()))` when `res` is `Err`.
pub(super) fn str_ok_or(
    res: Result<String>,
    fallback: &[u8],
) -> core::result::Result<Vec<u8>, (ExceptionCode, Vec<u8>)> {
    res.map_or_else(
        |_| Err((ExceptionCode::EcArgumentFunction, fallback.to_vec())),
        |s| Ok(s.into_bytes()),
    )
}

/// Evaluates `FUNCTION ORD-MAX` or `FUNCTION ORD-MIN` across alphanumeric or numeric series arguments.
///
/// # Arguments
///
/// * `is_max` - `true` for `ORD-MAX`, `false` for `ORD-MIN`.
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if the argument series is empty or out of domain.
pub(super) fn eval_ord_extremum_intrinsic(
    is_max: bool,
    frame: &M12EvalFrame,
) -> Result<FixedDecimal> {
    if is_alpha_series_frame(&frame.args) {
        let raw_vecs = collect_collated_alpha_vecs(&frame.args, frame.collating_ranks.as_ref());
        let alpha: Vec<AlphaSeriesArg<'_>> = raw_vecs
            .iter()
            .map(|v| AlphaSeriesArg::Scalar(v.as_slice()))
            .collect();
        let res = if is_max {
            stats_ord_max_alpha(&alpha)
        } else {
            stats_ord_min_alpha(&alpha)
        };
        res.map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
    } else {
        let series = collect_numeric_series(&frame.args, 0);
        let res = if is_max {
            stats_ord_max_series(&series)
        } else {
            stats_ord_min_series(&series)
        };
        res.map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
    }
}

/// Evaluates a statistical intrinsic (`stat_fn`) over the flattened numeric argument series of `frame`.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `stat_fn` - Statistical aggregation function over flattened `FixedDecimal` operands.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `stat_fn` reports an empty or invalid series.
pub(super) fn eval_expanded_series_stat(
    frame: &M12EvalFrame,
    stat_fn: fn(&[FixedDecimal]) -> Result<FixedDecimal>,
) -> Result<FixedDecimal> {
    let flat = expand_numeric_series(&collect_numeric_series(&frame.args, 0));
    stat_fn(&flat)
}

/// Dispatches mathematical, algebraic, financial, statistical, and `RANDOM` numeric intrinsics when `id` matches.
///
/// # Arguments
///
/// * `id` - Resolved [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
pub(super) fn try_eval_math_or_stats_numeric_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> Option<Result<FixedDecimal>> {
    let dec_at = |idx: usize| -> FixedDecimal { dec_arg_at(frame, idx) };
    let out = match id {
        IntrinsicId::Abs => Ok(math_abs(&dec_at(0))),
        IntrinsicId::Acos => math_acos(&dec_at(0)),
        IntrinsicId::Asin => math_asin(&dec_at(0)),
        IntrinsicId::Atan => Ok(math_atan(&dec_at(0))),
        IntrinsicId::Cos => Ok(math_cos(&dec_at(0))),
        IntrinsicId::E => Ok(math_e()),
        IntrinsicId::Exp => math_exp(&dec_at(0)),
        IntrinsicId::Exp10 => math_exp10(&dec_at(0)),
        IntrinsicId::Factorial => math_factorial(&dec_at(0)),
        IntrinsicId::FractionPart => Ok(math_fraction_part(&dec_at(0))),
        IntrinsicId::Integer => Ok(math_integer(&dec_at(0))),
        IntrinsicId::IntegerPart => Ok(math_integer_part(&dec_at(0))),
        IntrinsicId::Log => math_log(&dec_at(0)),
        IntrinsicId::Log10 => math_log10(&dec_at(0)),
        IntrinsicId::Mod => math_mod(&dec_at(0), &dec_at(1)),
        IntrinsicId::Pi => Ok(math_pi()),
        IntrinsicId::Rem => math_rem(&dec_at(0), &dec_at(1)),
        IntrinsicId::Sign => Ok(math_sign(&dec_at(0))),
        IntrinsicId::Sin => Ok(math_sin(&dec_at(0))),
        IntrinsicId::Sqrt => math_sqrt(&dec_at(0)),
        IntrinsicId::Tan => Ok(math_tan(&dec_at(0))),
        IntrinsicId::HighestAlgebraic
        | IntrinsicId::LowestAlgebraic
        | IntrinsicId::SmallestAlgebraic => Ok(eval_algebraic_intrinsic(id, frame)),
        IntrinsicId::Annuity => stats_annuity(&dec_at(0), &dec_at(1)),
        IntrinsicId::PresentValue => {
            let rate = dec_at(0);
            let flat = expand_numeric_series(&collect_numeric_series(&frame.args, 1));
            stats_present_value(&rate, &flat)
        }
        IntrinsicId::Max => stats_max_series(&collect_numeric_series(&frame.args, 0)),
        IntrinsicId::Min => stats_min_series(&collect_numeric_series(&frame.args, 0)),
        IntrinsicId::OrdMax => eval_ord_extremum_intrinsic(true, frame),
        IntrinsicId::OrdMin => eval_ord_extremum_intrinsic(false, frame),
        IntrinsicId::Sum => stats_sum_series(&collect_numeric_series(&frame.args, 0)),
        IntrinsicId::Mean => eval_expanded_series_stat(frame, stats_mean),
        IntrinsicId::Median => eval_expanded_series_stat(frame, stats_median),
        IntrinsicId::Midrange => eval_expanded_series_stat(frame, stats_midrange),
        IntrinsicId::Range => eval_expanded_series_stat(frame, stats_range),
        IntrinsicId::Variance => eval_expanded_series_stat(frame, stats_variance),
        IntrinsicId::StandardDeviation => {
            eval_expanded_series_stat(frame, stats_standard_deviation)
        }
        IntrinsicId::Random => {
            let seed_dec = frame.args.first().and_then(|a| match a {
                StagedM12Arg::Decimal(d) => Some(*d),
                _ => None,
            });
            let seed = seed_dec
                .as_ref()
                .map_or(RandomSeed::Unseeded, RandomSeed::Seeded);
            let mut st = lock_m12();
            stats_random(&mut st.rng, seed)
        }
        _ => return None,
    };
    Some(out)
}

/// Evaluates `YEAR-TO-YYYY`, `DATE-TO-YYYYMMDD`, or `DAY-TO-YYYYDDD` with optional window offset and execution year.
///
/// # Arguments
///
/// * `id` - Windowed date [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns an `EC-ARGUMENT-FUNCTION` error if the year argument or window range is invalid.
pub(super) fn eval_windowed_date_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> Result<FixedDecimal> {
    let i64_at = |idx: usize| -> Result<i64> { decimal_to_i64(&dec_arg_at(frame, idx)) };
    let arg0 = i64_at(0)?;
    let win_off =
        if frame.args.len() >= 2 && !matches!(frame.args.get(1), Some(StagedM12Arg::Omitted)) {
            Some(i64_at(1)?)
        } else {
            None
        };
    let exec_yr =
        if frame.args.len() >= 3 && !matches!(frame.args.get(2), Some(StagedM12Arg::Omitted)) {
            let yr_i64 = i64_at(2)?;
            if !(1601..=9999).contains(&yr_i64) {
                return Err(ec_argument_function(
                    "YEAR-TO-YYYY",
                    yr_i64.to_string(),
                    "execution year out of 1601..=9999",
                ));
            }
            u16::try_from(yr_i64).unwrap_or(2026)
        } else {
            effective_runtime_clock()?.year
        };
    let v = match id {
        IntrinsicId::YearToYyyy => dt_year_to_yyyy(arg0, win_off, exec_yr)?,
        IntrinsicId::DateToYyyymmdd => dt_date_to_yyyymmdd(arg0, win_off, exec_yr)?,
        _ => dt_day_to_yyyyddd(arg0, win_off, exec_yr)?,
    };
    Ok(FixedDecimal::from_i64(v))
}

/// Dispatches date/time numeric and integer intrinsics when `id` matches.
///
/// # Arguments
///
/// * `id` - Resolved [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
pub(super) fn try_eval_datetime_numeric_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> Option<Result<FixedDecimal>> {
    let dec_at = |idx: usize| -> FixedDecimal { dec_arg_at(frame, idx) };
    let i64_at = |idx: usize| -> Result<i64> { decimal_to_i64(&dec_arg_at(frame, idx)) };
    let bytes_at = |idx: usize| -> &[u8] { bytes_arg_at(frame, idx) };
    let out = match id {
        IntrinsicId::SecondsPastMidnight => {
            effective_runtime_clock().and_then(dt_seconds_past_midnight)
        }
        IntrinsicId::IntegerOfDate => i64_at(0)
            .and_then(dt_integer_of_date)
            .map(FixedDecimal::from_i64),
        IntrinsicId::DateOfInteger => i64_at(0)
            .and_then(dt_date_of_integer)
            .map(FixedDecimal::from_i64),
        IntrinsicId::IntegerOfDay => i64_at(0)
            .and_then(dt_integer_of_day)
            .map(FixedDecimal::from_i64),
        IntrinsicId::DayOfInteger => i64_at(0)
            .and_then(dt_day_of_integer)
            .map(FixedDecimal::from_i64),
        IntrinsicId::YearToYyyy | IntrinsicId::DateToYyyymmdd | IntrinsicId::DayToYyyyddd => {
            eval_windowed_date_intrinsic(id, frame)
        }
        IntrinsicId::CombinedDatetime => {
            i64_at(0).and_then(|d| dt_combined_datetime_gcobol(d, &dec_at(1)))
        }
        IntrinsicId::IntegerOfFormattedDate => {
            let fmt = String::from_utf8_lossy(bytes_at(0));
            let val = String::from_utf8_lossy(bytes_at(1));
            dt_integer_of_formatted_date(&fmt, &val).map(FixedDecimal::from_i64)
        }
        IntrinsicId::SecondsFromFormattedTime => {
            let fmt = String::from_utf8_lossy(bytes_at(0));
            let val = String::from_utf8_lossy(bytes_at(1));
            dt_seconds_from_formatted_time(&fmt, &val)
        }
        IntrinsicId::TestDateYyyymmdd => {
            i64_at(0).map(|v| FixedDecimal::from_i64(i64::from(dt_test_date_yyyymmdd(v))))
        }
        IntrinsicId::TestDayYyyyddd => {
            i64_at(0).map(|v| FixedDecimal::from_i64(i64::from(dt_test_day_yyyyddd(v))))
        }
        IntrinsicId::TestFormattedDatetime => {
            let fmt = String::from_utf8_lossy(bytes_at(0));
            let val = String::from_utf8_lossy(bytes_at(1));
            dt_test_formatted_datetime(&fmt, &val)
                .map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
        }
        _ => return None,
    };
    Some(out)
}

/// Evaluates `FUNCTION FIND-STRING` across optional `LAST`, `ANYCASE`, `__EBCDIC_EXEC__`, and `AFTER` modifiers.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `str_find_string` rejects out-of-range occurrence or position operands.
pub(super) fn eval_find_string_intrinsic(frame: &M12EvalFrame) -> Result<FixedDecimal> {
    let mut spec = FindStringSpec::first_sensitive();
    let mut is_last = false;
    let mut saw_anycase = false;
    let mut is_ebcdic = false;
    let mut saw_after_kw = false;
    let mut skip_count = None;
    let mut idx = 2_usize;
    while let Some(arg) = frame.args.get(idx) {
        match arg {
            StagedM12Arg::Keyword(k) if k == "LAST" => is_last = true,
            StagedM12Arg::Keyword(k) if k == "ANYCASE" => saw_anycase = true,
            StagedM12Arg::Keyword(k) if k == "__EBCDIC_EXEC__" => is_ebcdic = true,
            StagedM12Arg::Keyword(k) if k == "AFTER" => saw_after_kw = true,
            StagedM12Arg::Decimal(d) => {
                let pos = decimal_to_i64(d)
                    .ok()
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                if saw_after_kw {
                    skip_count = Some(pos);
                    saw_after_kw = false;
                } else {
                    spec.after_pos = pos;
                }
            }
            _ => {}
        }
        idx += 1;
    }
    if saw_anycase {
        spec.case_mode = if is_ebcdic {
            CaseSensitivity::InsensitiveEbcdic
        } else {
            CaseSensitivity::Insensitive
        };
    }
    if let Some(k) = skip_count {
        spec.mode = if is_last {
            FindStringMode::LastOccurrence(k.saturating_add(1))
        } else {
            FindStringMode::Occurrence(k.saturating_add(1))
        };
    } else if is_last {
        spec.mode = FindStringMode::Last;
    }
    str_find_string(bytes_arg_at(frame, 0), bytes_arg_at(frame, 1), spec)
        .map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
}

/// Evaluates `BYTE-LENGTH`, `LENGTH`, `LENGTH-AN`, `STORED-CHAR-LENGTH`, or `ORD` numeric intrinsics.
///
/// # Arguments
///
/// * `id` - Length or ordinal [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `str_ord` rejects an empty or multi-character operand.
pub(super) fn eval_length_or_ord_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> Result<FixedDecimal> {
    let bytes_at = |idx: usize| -> &[u8] { bytes_arg_at(frame, idx) };
    match id {
        IntrinsicId::ByteLength => {
            if let Some(StagedM12Arg::Decimal(d)) = frame.args.first() {
                return Ok(*d);
            }
            let n = match frame.args.first() {
                Some(StagedM12Arg::Bytes(b, _)) => str_byte_length(b.as_slice()),
                _ => 0,
            };
            Ok(FixedDecimal::from_i64(i64::try_from(n).unwrap_or(0)))
        }
        IntrinsicId::StoredCharLength => {
            let n = str_stored_char_length(bytes_at(0));
            Ok(FixedDecimal::from_i64(i64::try_from(n).unwrap_or(0)))
        }
        IntrinsicId::Ord => {
            let ranks_opt = frame
                .args
                .get(1)
                .and_then(|a| match a {
                    StagedM12Arg::Bytes(b, _) if b.len() == 256 => Some(b.as_slice()),
                    _ => None,
                })
                .or_else(|| frame.collating_ranks.as_ref().map(<[u8; 256]>::as_slice));
            if let Some(ranks) = ranks_opt
                && let &[ch] = bytes_at(0)
            {
                let ord_1_based = i64::from(ranks.get(usize::from(ch)).copied().unwrap_or(ch)) + 1;
                return Ok(FixedDecimal::from_i64(ord_1_based));
            }
            let coll_table = build_collation_bytes(frame);
            let coll_ref = coll_table
                .as_ref()
                .map_or(CollatingTable::NativeAscii, CollatingTable::Custom);
            str_ord(bytes_at(0), coll_ref).map(|u| FixedDecimal::from_i64(i64::from(u)))
        }
        _ => {
            if let Some(StagedM12Arg::Decimal(d)) = frame.args.first() {
                return Ok(*d);
            }
            let has_physical = frame
                .args
                .get(1)
                .is_some_and(|a| matches!(a, StagedM12Arg::Keyword(k) if k == "PHYSICAL"));
            let n = match frame.args.first() {
                Some(StagedM12Arg::Bytes(b, _)) if has_physical => b.len(),
                Some(StagedM12Arg::Bytes(b, BytesArgTag::NationalUtf16)) => {
                    str_length(MeasuredItem::NationalUtf16(b))
                }
                Some(StagedM12Arg::Bytes(_, BytesArgTag::Utf8FixedChars(mc))) => *mc as usize,
                Some(StagedM12Arg::Bytes(b, BytesArgTag::Utf8)) => {
                    core::str::from_utf8(b).map_or(b.len(), |s| str_length(MeasuredItem::Utf8(s)))
                }
                Some(StagedM12Arg::Bytes(b, _)) => str_length(MeasuredItem::Alphanumeric(b)),
                _ => 0,
            };
            Ok(FixedDecimal::from_i64(i64::try_from(n).unwrap_or(0)))
        }
    }
}

/// Dispatches all numeric and integer [`IntrinsicId`] variants to `coblang-intrinsics`.
///
/// # Arguments
///
/// * `id` - Resolved [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns an `EC-ARGUMENT-FUNCTION` error if any intrinsic domain or range invariant is violated.
pub(super) fn eval_core_numeric_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> Result<FixedDecimal> {
    if let Some(res) = try_eval_math_or_stats_numeric_intrinsic(id, frame) {
        return res;
    }
    if let Some(res) = try_eval_datetime_numeric_intrinsic(id, frame) {
        return res;
    }
    let i64_at = |idx: usize| -> Result<i64> { decimal_to_i64(&dec_arg_at(frame, idx)) };
    let bytes_at = |idx: usize| -> &[u8] { bytes_arg_at(frame, idx) };

    match id {
        IntrinsicId::ByteLength
        | IntrinsicId::Length
        | IntrinsicId::LengthAn
        | IntrinsicId::StoredCharLength
        | IntrinsicId::Ord => eval_length_or_ord_intrinsic(id, frame),
        IntrinsicId::FindString => eval_find_string_intrinsic(frame),
        IntrinsicId::TestNumval => {
            let r = str_test_numval(bytes_at(0), frame.dec_point);
            Ok(FixedDecimal::from_i64(i64::try_from(r).unwrap_or(0)))
        }
        IntrinsicId::Numval => str_numval(bytes_at(0), frame.dec_point),
        IntrinsicId::TestNumvalC | IntrinsicId::NumvalC => {
            let (curr_opt, case_pol) = extract_numval_c_options(frame);
            let curr_slice = curr_opt.as_deref();
            if id == IntrinsicId::TestNumvalC {
                str_test_numval_c(bytes_at(0), curr_slice, case_pol, frame.dec_point)
                    .map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
            } else {
                str_numval_c(bytes_at(0), curr_slice, case_pol, frame.dec_point)
            }
        }
        IntrinsicId::TestNumvalF => {
            let r = str_test_numval_f(bytes_at(0), frame.dec_point);
            Ok(FixedDecimal::from_i64(i64::try_from(r).unwrap_or(0)))
        }
        IntrinsicId::NumvalF => str_numval_f(bytes_at(0), frame.dec_point),
        IntrinsicId::IntegerOfBoolean => str_integer_of_boolean(bytes_at(0)),
        IntrinsicId::Ulength => meta_ulength(unicode_arg_at(frame, 0))
            .map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0))),
        IntrinsicId::Upos => {
            let idx = usize::try_from(i64_at(1)?)
                .map_err(|_err| ec_argument_function("UPOS", "neg", "index must be >= 1"))?;
            meta_upos(unicode_arg_at(frame, 0), idx)
                .map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
        }
        IntrinsicId::Usupplementary => meta_usupplementary(unicode_arg_at(frame, 0))
            .map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0))),
        IntrinsicId::Uvalid => {
            let u = meta_uvalid(unicode_arg_at(frame, 0));
            Ok(FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
        }
        IntrinsicId::Uwidth => {
            let idx = usize::try_from(i64_at(1)?)
                .map_err(|_err| ec_argument_function("UWIDTH", "neg", "index must be >= 1"))?;
            meta_uwidth(unicode_arg_at(frame, 0), idx)
                .map(|u| FixedDecimal::from_i64(i64::try_from(u).unwrap_or(0)))
        }
        _ => Ok(FixedDecimal::ZERO),
    }
}

/// Evaluates `HIGHEST-ALGEBRAIC` / `LOWEST-ALGEBRAIC` / `SMALLEST-ALGEBRAIC`.
///
/// # Arguments
///
/// * `id` - Algebraic intrinsic ID.
/// * `frame` - Active [`M12EvalFrame`].
pub(super) fn eval_algebraic_intrinsic(id: IntrinsicId, frame: &M12EvalFrame) -> FixedDecimal {
    let Some(&StagedM12Arg::AlgProbe {
        digits,
        scale,
        signed,
    }) = frame.args.first()
    else {
        return FixedDecimal::ZERO;
    };
    if digits == 0 && scale >= 10 {
        let bw = scale - 10;
        return match (id, bw, signed) {
            (IntrinsicId::HighestAlgebraic, 1, true) => FixedDecimal::from_i64(i64::from(i8::MAX)),
            (IntrinsicId::HighestAlgebraic, 1, false) => FixedDecimal::from_i64(i64::from(u8::MAX)),
            (IntrinsicId::HighestAlgebraic, 2, true) => FixedDecimal::from_i64(i64::from(i16::MAX)),
            (IntrinsicId::HighestAlgebraic, 2, false) => {
                FixedDecimal::from_i64(i64::from(u16::MAX))
            }
            (IntrinsicId::HighestAlgebraic, 4, true) => FixedDecimal::from_i64(i64::from(i32::MAX)),
            (IntrinsicId::HighestAlgebraic, 4, false) => {
                FixedDecimal::from_i64(i64::from(u32::MAX))
            }
            (IntrinsicId::HighestAlgebraic, _, true) => FixedDecimal::from_i64(i64::MAX),
            (IntrinsicId::HighestAlgebraic, _, false) => {
                FixedDecimal::parse_str("18446744073709551615").unwrap_or(FixedDecimal::ZERO)
            }
            (IntrinsicId::LowestAlgebraic, _, false) => FixedDecimal::ZERO,
            (IntrinsicId::LowestAlgebraic, 1, true) => FixedDecimal::from_i64(i64::from(i8::MIN)),
            (IntrinsicId::LowestAlgebraic, 2, true) => FixedDecimal::from_i64(i64::from(i16::MIN)),
            (IntrinsicId::LowestAlgebraic, 4, true) => FixedDecimal::from_i64(i64::from(i32::MIN)),
            (IntrinsicId::LowestAlgebraic, _, true) => FixedDecimal::from_i64(i64::MIN),
            _ => FixedDecimal::from_i64(1),
        };
    }
    if digits == 0 {
        // IEEE binary floating-point target (`COMP-1` / `COMP-2` / `FLOAT-EXTENDED`).
        let d_cap = if scale == 1 { 7 } else { 15 };
        let spec = AlgebraicTargetSpec::new(
            DigitCount::try_new(d_cap).unwrap_or(DigitCount::ONE),
            ScaleFactor::ZERO,
            SignednessPolicy::Signed,
        );
        return match id {
            IntrinsicId::HighestAlgebraic => math_highest_algebraic(spec),
            IntrinsicId::LowestAlgebraic => math_lowest_algebraic(spec),
            _ => math_smallest_algebraic(spec),
        };
    }
    let d_u8 = u8::try_from(digits.clamp(1, 38)).unwrap_or(1);
    let s_i16 = i16::try_from(scale.clamp(-38, 38)).unwrap_or(0);
    let pol = if signed {
        SignednessPolicy::Signed
    } else {
        SignednessPolicy::Unsigned
    };
    let spec = AlgebraicTargetSpec::new(
        DigitCount::try_new(d_u8).unwrap_or(DigitCount::ONE),
        ScaleFactor::try_new(s_i16).unwrap_or(ScaleFactor::ZERO),
        pol,
    );
    match id {
        IntrinsicId::HighestAlgebraic => math_highest_algebraic(spec),
        IntrinsicId::LowestAlgebraic => math_lowest_algebraic(spec),
        _ => math_smallest_algebraic(spec),
    }
}

/// Parses argument `idx` of `frame` as a signed 64-bit integer for byte-returning intrinsics.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `idx` - 0-based argument index.
///
/// # Errors
///
/// Returns `Err((ExceptionCode::EcArgumentFunction, vec![b' ']))` if decimal-to-`i64` conversion fails.
pub(super) fn bytes_frame_i64_at(frame: &M12EvalFrame, idx: usize) -> M12BytesEvalResult<i64> {
    decimal_to_i64(&dec_arg_at(frame, idx))
        .map_or_else(|_| Err((ExceptionCode::EcArgumentFunction, vec![b' '])), Ok)
}

/// Parses argument `idx` of `frame` as a non-negative `usize` for byte-returning intrinsics.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `idx` - 0-based argument index.
///
/// # Errors
///
/// Returns `Err((ExceptionCode::EcArgumentFunction, ...))` if argument `idx` is negative or out of range.
pub(super) fn bytes_frame_usize_at(frame: &M12EvalFrame, idx: usize) -> M12BytesEvalResult<usize> {
    let v = bytes_frame_i64_at(frame, idx)?;
    usize::try_from(v).map_or_else(|_| Err((ExceptionCode::EcArgumentFunction, Vec::new())), Ok)
}

/// Evaluates `FUNCTION CONTENT-OF` across raw C-string pointers and staged byte slices.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode, Vec::new()))` on null pointer or non-positive length.
pub(super) fn eval_content_of_intrinsic(frame: &M12EvalFrame) -> M12BytesEvalResult<Vec<u8>> {
    with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
    let opt_len =
        if frame.args.len() >= 2 && !matches!(frame.args.get(1), Some(StagedM12Arg::Omitted)) {
            let ul = bytes_frame_usize_at(frame, 1)?;
            if ul == 0 {
                return Err((ExceptionCode::EcArgumentFunction, Vec::new()));
            }
            Some(ul)
        } else {
            None
        };
    match frame.args.first() {
        Some(StagedM12Arg::RawPointer(0) | StagedM12Arg::Omitted) | None => {
            Err((ExceptionCode::EcDataPtrNull, Vec::new()))
        }
        Some(StagedM12Arg::RawPointer(addr)) => {
            let scanned = scan_cstr_bytes(*addr, opt_len);
            bytes_ok_or(meta_content_of(Some(scanned.as_slice()), opt_len), &[])
        }
        Some(StagedM12Arg::Bytes(b, _)) => {
            let nul_cut = if opt_len.is_none() {
                b.split(|&c| c == 0).next().unwrap_or(b.as_slice())
            } else {
                b.as_slice()
            };
            bytes_ok_or(meta_content_of(Some(nul_cut), opt_len), &[])
        }
        _ => Err((ExceptionCode::EcDataPtrNull, Vec::new())),
    }
}

/// Evaluates `FUNCTION CHAR` honoring active or explicit 256-byte collating rank tables.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode, ...))` if the 1-based ordinal is outside `1..=256`.
pub(super) fn eval_char_intrinsic(frame: &M12EvalFrame) -> M12BytesEvalResult<Vec<u8>> {
    let ord_1_based = bytes_frame_i64_at(frame, 0)?;
    let ranks_opt = frame
        .args
        .get(1)
        .and_then(|a| match a {
            StagedM12Arg::Bytes(b, _) if b.len() == 256 => Some(b.as_slice()),
            _ => None,
        })
        .or_else(|| frame.collating_ranks.as_ref().map(<[u8; 256]>::as_slice));
    if let Some(ranks) = ranks_opt
        && (1..=256).contains(&ord_1_based)
    {
        let target_rk = u8::try_from(ord_1_based - 1).unwrap_or(0);
        if let Some(byte_idx) = ranks.iter().position(|&r| r == target_rk) {
            return Ok(vec![u8::try_from(byte_idx).unwrap_or(0)]);
        }
    }
    let coll_table = build_collation_bytes(frame);
    let coll_ref = coll_table
        .as_ref()
        .map_or(CollatingTable::NativeAscii, CollatingTable::Custom);
    bytes_ok_or(str_char(ord_1_based, coll_ref).map(|b| vec![b]), &[0])
}

/// Evaluates `FUNCTION DISPLAY-OF` with optional CCSID, codepage alias, or single-byte substitute argument.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode, ...))` if UTF-16BE decoding or codepage conversion fails.
pub(super) fn eval_display_of_intrinsic(frame: &M12EvalFrame) -> M12BytesEvalResult<Vec<u8>> {
    let (target_cp, pad_ch) = match frame.args.get(1) {
        Some(StagedM12Arg::Decimal(d)) => {
            let ccsid = decimal_to_i64(d)
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .and_then(coblang_common::CodepageId::from_ccsid)
                .unwrap_or(coblang_common::CodepageId::Iso8859_1);
            (ccsid, '?')
        }
        Some(StagedM12Arg::Bytes(b, _)) if b.len() >= 2 => {
            let cp = std::str::from_utf8(b)
                .ok()
                .and_then(coblang_common::CodepageId::from_alias)
                .unwrap_or(coblang_common::CodepageId::Iso8859_1);
            (cp, '?')
        }
        Some(StagedM12Arg::Bytes(b, _)) if !b.is_empty() => (
            coblang_common::CodepageId::Iso8859_1,
            char::from(b.first().copied().unwrap_or(b'?')),
        ),
        _ => (coblang_common::CodepageId::Iso8859_1, '?'),
    };
    bytes_ok_or(
        coblang_intrinsics::meta_unicode::meta_display_of_codepage(
            bytes_arg_at(frame, 0),
            NationalByteOrder::BigEndian,
            target_cp,
            coblang_intrinsics::meta_unicode::UnmappedCodepagePolicy::Substitute(pad_ch),
        ),
        b" ",
    )
}

/// Evaluates `FUNCTION NATIONAL-OF` with optional CCSID, national pad character, or codepage alias.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode, ...))` if source codepage transcoding into UTF-16BE fails.
pub(super) fn eval_national_of_intrinsic(frame: &M12EvalFrame) -> M12BytesEvalResult<Vec<u8>> {
    let (src_cp, pad_ch) = match frame.args.get(1) {
        Some(StagedM12Arg::Decimal(d)) => {
            let ccsid = decimal_to_i64(d)
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .and_then(coblang_common::CodepageId::from_ccsid)
                .unwrap_or(coblang_common::CodepageId::Iso8859_1);
            (ccsid, '?')
        }
        Some(StagedM12Arg::Bytes(b, BytesArgTag::NationalUtf16)) if b.len() >= 2 => {
            let cp = u16::from_be_bytes([
                b.first().copied().unwrap_or(0),
                b.get(1).copied().unwrap_or(b'?'),
            ]);
            (
                coblang_common::CodepageId::Iso8859_1,
                char::from_u32(u32::from(cp)).unwrap_or('?'),
            )
        }
        Some(StagedM12Arg::Bytes(b, _)) if b.len() >= 2 => {
            let cp = std::str::from_utf8(b)
                .ok()
                .and_then(coblang_common::CodepageId::from_alias)
                .unwrap_or(coblang_common::CodepageId::Iso8859_1);
            (cp, '?')
        }
        _ => (coblang_common::CodepageId::Iso8859_1, '?'),
    };
    bytes_ok_or(
        coblang_intrinsics::meta_unicode::meta_national_of_codepage(
            bytes_arg_at(frame, 0),
            src_cp,
            NationalByteOrder::BigEndian,
            coblang_intrinsics::meta_unicode::UnmappedCodepagePolicy::Substitute(pad_ch),
        ),
        &[0, b' '],
    )
}

/// Evaluates `FUNCTION TRIM` for national UTF-16BE or alphanumeric operands.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode::EcArgumentFunction, Vec::new()))` if an explicit alphanumeric trim character has length `!= 1`.
pub(super) fn eval_trim_intrinsic(frame: &M12EvalFrame) -> M12BytesEvalResult<Vec<u8>> {
    let is_nat = matches!(
        frame.args.first(),
        Some(StagedM12Arg::Bytes(_, BytesArgTag::NationalUtf16))
    );
    let (dir, pad_idx) = if let Some(StagedM12Arg::Keyword(kw)) = frame.args.get(1) {
        let d = match kw.as_str() {
            "LEADING" => TrimDirection::Leading,
            "TRAILING" => TrimDirection::Trailing,
            _ => TrimDirection::Both,
        };
        (d, 2_usize)
    } else {
        (TrimDirection::Both, 1_usize)
    };
    if is_nat {
        Ok(trim_national_utf16(
            bytes_arg_at(frame, 0),
            dir,
            frame.args.get(pad_idx),
        ))
    } else {
        let mut trim_chars = Vec::new();
        for extra in frame.args.get(pad_idx..).unwrap_or(&[]) {
            match extra {
                StagedM12Arg::Bytes(b, _) if !b.is_empty() => {
                    if b.len() != 1 {
                        return Err((ExceptionCode::EcArgumentFunction, Vec::new()));
                    }
                    trim_chars.extend_from_slice(b);
                }
                StagedM12Arg::Decimal(d) => {
                    let s = d.to_string();
                    if s.len() == 1 {
                        trim_chars.extend_from_slice(s.as_bytes());
                    }
                }
                _ => {}
            }
        }
        Ok(str_trim_seq(bytes_arg_at(frame, 0), dir, &trim_chars))
    }
}

/// Evaluates `FUNCTION SUBSTITUTE` and `FUNCTION SUBSTITUTE-CASE`.
///
/// # Arguments
///
/// * `id` - `IntrinsicId::Substitute` or `IntrinsicId::SubstituteCase`.
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode, ...))` if any search pattern is empty.
pub(super) fn eval_substitute_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> M12BytesEvalResult<Vec<u8>> {
    let bytes_at = |idx: usize| -> &[u8] { bytes_arg_at(frame, idx) };
    let subj = bytes_at(0);
    if id == IntrinsicId::SubstituteCase {
        let mut pairs = Vec::new();
        let mut idx = 1_usize;
        while idx + 1 < frame.args.len() {
            pairs.push((bytes_at(idx), bytes_at(idx + 1)));
            idx += 2;
        }
        bytes_ok_or(str_substitute_case(subj, &pairs), subj)
    } else {
        let mut rules = Vec::new();
        let mut idx = 1_usize;
        while idx < frame.args.len() {
            let mut case_mode = CaseSensitivity::Sensitive;
            let mut occ = SubstituteOccurrence::All;
            while let Some(StagedM12Arg::Keyword(kw)) = frame.args.get(idx) {
                match kw.as_str() {
                    "ANYCASE" => case_mode = CaseSensitivity::Insensitive,
                    "FIRST" => occ = SubstituteOccurrence::First,
                    "LAST" => occ = SubstituteOccurrence::Last,
                    _ => {}
                }
                idx += 1;
            }
            if idx + 1 < frame.args.len() {
                rules.push(SubstituteRule {
                    search: bytes_at(idx),
                    replacement: bytes_at(idx + 1),
                    case_mode,
                    occurrence: occ,
                });
                idx += 2;
            } else {
                break;
            }
        }
        bytes_ok_or(str_substitute_with_rules(subj, &rules), subj)
    }
}

/// Dispatches radix/bit/hex codec, comparison, and alphanumeric extremum intrinsics when `id` matches.
///
/// # Arguments
///
/// * `id` - Resolved [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
pub(super) fn try_eval_codec_or_compare_bytes_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> Option<M12BytesEvalResult<Vec<u8>>> {
    let bytes_at = |idx: usize| -> &[u8] { bytes_arg_at(frame, idx) };
    let out = match id {
        IntrinsicId::BaseConvert => (|| {
            let r_src = u8::try_from(bytes_frame_i64_at(frame, 1)?).unwrap_or(0);
            let r_dst = u8::try_from(bytes_frame_i64_at(frame, 2)?).unwrap_or(0);
            let res = NumericBase::try_new(r_src).and_then(|sb| {
                NumericBase::try_new(r_dst).and_then(|db| str_baseconvert(bytes_at(0), sb, db))
            });
            bytes_ok_or(res, b"0")
        })(),
        IntrinsicId::BooleanOfInteger => bytes_frame_usize_at(frame, 1).and_then(|bit_len| {
            bytes_ok_or(str_boolean_of_integer(&dec_arg_at(frame, 0), bit_len), &[])
        }),
        IntrinsicId::BitOf => Ok(str_bit_of(bytes_at(0))),
        IntrinsicId::BitToChar => bytes_ok_or(str_bit_to_char(bytes_at(0)), &[]),
        IntrinsicId::HexOf => {
            if frame.nat_charset == NationalCharsetMode::Ibm1140Ebcdic
                && matches!(
                    frame.args.first(),
                    Some(StagedM12Arg::Bytes(_, BytesArgTag::NationalUtf16))
                )
            {
                Ok(str_hex_of(&utf16be_to_ibm1140(bytes_at(0))))
            } else {
                Ok(str_hex_of(bytes_at(0)))
            }
        }
        IntrinsicId::HexToChar => bytes_ok_or(str_hex_to_char(bytes_at(0)), &[]),
        IntrinsicId::Convert => eval_convert_intrinsic(frame),
        IntrinsicId::StandardCompare => (|| {
            let lvl = if frame.args.len() >= 4 {
                u8::try_from(bytes_frame_i64_at(frame, 3)?).ok()
            } else {
                None
            };
            let coll_table = build_collation_bytes(frame);
            let coll_ref = coll_table
                .as_ref()
                .map_or(CollatingTable::NativeAscii, CollatingTable::Custom);
            bytes_ok_or(
                str_standard_compare(bytes_at(0), bytes_at(1), coll_ref, lvl)
                    .map(|c| vec![c.as_byte()]),
                b"=",
            )
        })(),
        IntrinsicId::LocaleCompare => {
            let loc_opt = if frame.args.len() >= 3 {
                Some(String::from_utf8_lossy(bytes_at(2)).into_owned())
            } else {
                resolve_active_locale("COBLANG_LOCALE_LC_COLLATE")
            };
            bytes_ok_or(
                str_locale_compare(bytes_at(0), bytes_at(1), loc_opt.as_deref())
                    .map(|c| vec![c.as_byte()]),
                b"=",
            )
        }
        IntrinsicId::Max | IntrinsicId::Min => {
            let alpha = collect_alpha_series(&frame.args);
            let res = if id == IntrinsicId::Max {
                stats_max_alpha(&alpha)
            } else {
                stats_min_alpha(&alpha)
            };
            bytes_ok_or(res.map(<[u8]>::to_vec), b" ")
        }
        _ => return None,
    };
    Some(out)
}
