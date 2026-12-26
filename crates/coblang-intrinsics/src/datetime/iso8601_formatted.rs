//! Cohesive `iso8601_formatted` submodule for `datetime`.

use super::lilian_calendar::{
    days_before_year, days_in_month, days_in_year, iso_week1_monday, iso_weekday_of_lilian,
    lilian_from_ymd, ordinal_from_lilian_u32, ymd_from_lilian_u32,
};
use super::{
    ClockSnapshot, DEFAULT_CENTURY_WINDOW, IsoDatePattern, IsoDelimiterStyle, IsoFormatSpec,
    IsoTimePattern, IsoTzPattern, MAX_LILIAN_DAY, MAX_UTC_OFFSET_MINUTES, MIN_LILIAN_DAY,
    SECONDS_PER_DAY, UtcOffsetSpec, dt_test_date_yyyymmdd,
};
use crate::ec_argument_function;
use coblang_common::Result;
use coblang_decimal::{
    DecimalSign, FixedDecimal, RoundingMode, SignedInt256, SizeErrorStatus, Uint256,
};
use core::fmt::Write as _;

/// Returns the number of ISO weeks (`52` or `53`) in `iso_year` (`1601..=9999`).
///
/// # Arguments
///
/// * `iso_year` - ISO week-year (`1601..=9999`).
#[must_use]
pub(super) fn iso_weeks_in_year(iso_year: u16) -> u8 {
    let start = iso_week1_monday(iso_year);
    let next = iso_week1_monday(iso_year + 1);
    u8::try_from((next - start) / 7).unwrap_or(52)
}

/// Decomposes a validated Lilian integer (`1..=3,067,671`) into ISO `(week_year, week, weekday)`.
///
/// # Arguments
///
/// * `lilian` - Validated Lilian day number.
#[must_use]
pub(super) fn iso_week_date_from_lilian(lilian: u32) -> (u16, u8, u8) {
    let (cal_year, _, _) = ymd_from_lilian_u32(lilian);
    let l_i32 = i32::try_from(lilian).unwrap_or(1);
    let iso_year = if l_i32 < iso_week1_monday(cal_year) {
        cal_year - 1
    } else if cal_year < 9999 && l_i32 >= iso_week1_monday(cal_year + 1) {
        cal_year + 1
    } else {
        cal_year
    };
    let w1 = iso_week1_monday(iso_year);
    let week = u8::try_from(((l_i32 - w1) / 7) + 1).unwrap_or(1);
    let weekday = iso_weekday_of_lilian(lilian);
    (iso_year, week, weekday)
}

/// Validates that `lilian` lies in `1..=3,067,671` and converts it to `u32`.
///
/// # Arguments
///
/// * `fn_name` - Intrinsic name for diagnostics.
/// * `lilian` - Candidate Lilian integer.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn validate_lilian(fn_name: &'static str, lilian: i64) -> Result<u32> {
    if !(MIN_LILIAN_DAY..=MAX_LILIAN_DAY).contains(&lilian) {
        return Err(ec_argument_function(
            fn_name,
            lilian.to_string(),
            "Lilian integer must lie in 1..=3,067,671",
        ));
    }
    Ok(u32::try_from(lilian).unwrap_or(1))
}

/// Validates that `seconds` satisfies `0 <= seconds < 86,400`.
///
/// # Arguments
///
/// * `fn_name` - Intrinsic name for diagnostics.
/// * `seconds` - Candidate seconds past midnight.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn validate_seconds_range(fn_name: &'static str, seconds: &FixedDecimal) -> Result<()> {
    let max_sec = FixedDecimal::from_i64(SECONDS_PER_DAY);
    if seconds.is_negative() || seconds.cmp_numeric(&max_sec).is_ge() {
        return Err(ec_argument_function(
            fn_name,
            seconds.to_string(),
            "seconds must satisfy 0 <= seconds < 86,400",
        ));
    }
    Ok(())
}

/// Resolves a 2-digit `yy` into a 4-digit `YYYY` under the ISO COBOL sliding century window.
///
/// # Arguments
///
/// * `fn_name` - Calling intrinsic name.
/// * `yy` - 2-digit year (`0..=99`).
/// * `window_offset` - Optional offset added to `execution_year` (defaults to `50`).
/// * `execution_year` - 4-digit reference year (`1601..=9999`).
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn resolve_sliding_year(
    fn_name: &'static str,
    yy: i64,
    window_offset: Option<i64>,
    execution_year: u16,
) -> Result<i64> {
    if !(0..=99).contains(&yy) {
        return Err(ec_argument_function(
            fn_name,
            yy.to_string(),
            "2-digit year must lie in 0..=99",
        ));
    }
    if !(1601..=9999).contains(&execution_year) {
        return Err(ec_argument_function(
            fn_name,
            execution_year.to_string(),
            "execution year must lie in 1601..=9999",
        ));
    }
    let offset = window_offset.unwrap_or(DEFAULT_CENTURY_WINDOW);
    let max_year = i64::from(execution_year).saturating_add(offset);
    if !(1700..=9999).contains(&max_year) {
        return Err(ec_argument_function(
            fn_name,
            format!("{execution_year}+{offset}"),
            "sliding window ceiling must lie in 1700..=9999",
        ));
    }
    let century = max_year / 100;
    let rem = max_year % 100;
    if rem >= yy {
        Ok(century * 100 + yy)
    } else {
        Ok((century - 1) * 100 + yy)
    }
}

/// Validates calendar and time bounds of a [`ClockSnapshot`].
///
/// # Arguments
///
/// * `snap` - Candidate snapshot.
/// * `fn_name` - Calling intrinsic name.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn validate_clock_snapshot(snap: &ClockSnapshot, fn_name: &'static str) -> Result<()> {
    let ymd = i64::from(snap.year) * 10_000 + i64::from(snap.month) * 100 + i64::from(snap.day);
    if dt_test_date_yyyymmdd(ymd) != 0
        || snap.hour > 23
        || snap.minute > 59
        || snap.second > 60
        || snap.nanosecond > 999_999_999
    {
        return Err(ec_argument_function(
            fn_name,
            ymd.to_string(),
            "clock snapshot contains out-of-range calendar or time fields",
        ));
    }
    if let UtcOffsetSpec::Minutes(m) = snap.offset
        && i32::from(m).abs() > MAX_UTC_OFFSET_MINUTES
    {
        return Err(ec_argument_function(
            fn_name,
            m.to_string(),
            "UTC offset minutes must lie in -1439..=+1439",
        ));
    }
    Ok(())
}

/// Formats a validated [`ClockSnapshot`] into the 21-byte `"YYYYMMDDHHMMSShh+HHMM"` buffer.
///
/// # Arguments
///
/// * `snap` - Validated snapshot.
#[must_use]
pub(super) fn format_21_byte_timestamp(snap: &ClockSnapshot) -> [u8; 21] {
    let hundredths = u8::try_from(snap.nanosecond / 10_000_000).unwrap_or(0);
    let (y0, y1) = two_ascii_digits(u8::try_from(snap.year / 100).unwrap_or(0));
    let (y2, y3) = two_ascii_digits(u8::try_from(snap.year % 100).unwrap_or(0));
    let (mo0, mo1) = two_ascii_digits(snap.month);
    let (d0, d1) = two_ascii_digits(snap.day);
    let (h0, h1) = two_ascii_digits(snap.hour);
    let (mi0, mi1) = two_ascii_digits(snap.minute);
    let (s0, s1) = two_ascii_digits(snap.second);
    let (c0, c1) = two_ascii_digits(hundredths);
    let (tz0, tz1, tz2, tz3, tz4) = match snap.offset {
        UtcOffsetSpec::Unknown => (b'0', b'0', b'0', b'0', b'0'),
        UtcOffsetSpec::Minutes(m) => {
            let sign_byte = if m < 0 { b'-' } else { b'+' };
            let mag = m.unsigned_abs();
            let (oh0, oh1) = two_ascii_digits(u8::try_from(mag / 60).unwrap_or(0));
            let (om0, om1) = two_ascii_digits(u8::try_from(mag % 60).unwrap_or(0));
            (sign_byte, oh0, oh1, om0, om1)
        }
    };
    [
        y0, y1, y2, y3, mo0, mo1, d0, d1, h0, h1, mi0, mi1, s0, s1, c0, c1, tz0, tz1, tz2, tz3, tz4,
    ]
}

/// Applies an optional `COB_CURRENT_DATE` environment override onto `base`.
///
/// Supports compact `"YYYYMMDD[HHMMSS[hh[(+|-)HHMM]]]"` and delimited ISO
/// `"YYYY-MM-DD[T| ]HH:MM:SS[.hh][Z|(+|-)HH:MM]"` strings.
///
/// # Arguments
///
/// * `base` - Live/base [`ClockSnapshot`].
/// * `override_str` - Optional `COB_CURRENT_DATE` value.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn apply_cob_current_date(
    base: ClockSnapshot,
    override_str: Option<&str>,
) -> Result<ClockSnapshot> {
    let Some(raw) = override_str else {
        return Ok(base);
    };
    let trimmed = raw.split('\0').next().unwrap_or("").trim();
    let mut digits = Vec::with_capacity(20);
    let mut tz_sign: Option<u8> = None;
    let mut tz_digits = Vec::with_capacity(4);
    for &b in trimmed.as_bytes() {
        if tz_sign.is_some() {
            if b.is_ascii_digit() {
                tz_digits.push(b);
            } else if b != b':' {
                return Err(ec_argument_function(
                    "CURRENT-DATE",
                    trimmed,
                    "invalid character in COB_CURRENT_DATE timezone suffix",
                ));
            }
        } else if b.is_ascii_digit() {
            digits.push(b);
        } else if (b == b'+' || b == b'-') && digits.len() >= 14 {
            tz_sign = Some(b);
        } else if b.eq_ignore_ascii_case(&b'Z') {
            tz_sign = Some(b'+');
            tz_digits.extend_from_slice(b"0000");
        } else if !matches!(b, b'-' | b'/' | b':' | b'T' | b't' | b' ' | b'.' | b',') {
            return Err(ec_argument_function(
                "CURRENT-DATE",
                trimmed,
                "invalid character in COB_CURRENT_DATE",
            ));
        }
    }
    if digits.len() < 8 {
        return Err(ec_argument_function(
            "CURRENT-DATE",
            trimmed,
            "COB_CURRENT_DATE must supply at least YYYYMMDD",
        ));
    }
    let mut snap = base;
    snap.year = parse_4digits(&digits, 0);
    snap.month = parse_2digits(&digits, 4);
    snap.day = parse_2digits(&digits, 6);
    if digits.len() >= 14 {
        snap.hour = parse_2digits(&digits, 8);
        snap.minute = parse_2digits(&digits, 10);
        snap.second = parse_2digits(&digits, 12);
        snap.nanosecond = if digits.len() >= 16 {
            u32::from(parse_2digits(&digits, 14)) * 10_000_000
        } else {
            0
        };
    }
    if let Some(sign) = tz_sign {
        if tz_digits.len() != 4 {
            return Err(ec_argument_function(
                "CURRENT-DATE",
                trimmed,
                "COB_CURRENT_DATE timezone offset must have 4 HHMM digits",
            ));
        }
        let hh = i16::from(parse_2digits(&tz_digits, 0));
        let mm = i16::from(parse_2digits(&tz_digits, 2));
        if hh > 23 || mm > 59 {
            return Err(ec_argument_function(
                "CURRENT-DATE",
                trimmed,
                "COB_CURRENT_DATE timezone HHMM out of range",
            ));
        }
        let mins = hh * 60 + mm;
        snap.offset = UtcOffsetSpec::Minutes(if sign == b'-' { -mins } else { mins });
    }
    Ok(snap)
}

/// Parses an ISO/IEC 1989:2023 date, time, or combined datetime format pattern.
///
/// # Arguments
///
/// * `fn_name` - Calling intrinsic name.
/// * `fmt` - Candidate format pattern string.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn parse_iso_format(fn_name: &'static str, fmt: &str) -> Result<IsoFormatSpec> {
    let trimmed = fmt.trim_end_matches(' ');
    if let Some(dp) = parse_iso_date_pattern(trimmed) {
        return Ok(IsoFormatSpec::Date(dp));
    }
    if let Some((date_part, time_part)) = trimmed.split_once('T')
        && let (Some(dp), Some(tp)) = (
            parse_iso_date_pattern(date_part),
            parse_iso_time_pattern(time_part),
        )
        && dp.style() == tp.style
    {
        return Ok(IsoFormatSpec::DateTime(dp, tp));
    }
    if let Some(tp) = parse_iso_time_pattern(trimmed) {
        return Ok(IsoFormatSpec::Time(tp));
    }
    Err(ec_argument_function(
        fn_name,
        fmt,
        "unrecognized ISO 8601 date/time format string",
    ))
}

/// Recognizes one of the six ISO 2023 date format patterns.
///
/// # Arguments
///
/// * `pat` - Candidate date pattern slice.
#[must_use]
pub(super) fn parse_iso_date_pattern(pat: &str) -> Option<IsoDatePattern> {
    match pat {
        "YYYYMMDD" => Some(IsoDatePattern::BasicCalendar),
        "YYYY-MM-DD" => Some(IsoDatePattern::ExtendedCalendar),
        "YYYYDDD" => Some(IsoDatePattern::BasicOrdinal),
        "YYYY-DDD" => Some(IsoDatePattern::ExtendedOrdinal),
        "YYYYWwwD" => Some(IsoDatePattern::BasicWeek),
        "YYYY-Www-D" => Some(IsoDatePattern::ExtendedWeek),
        _ => None,
    }
}

/// Recognizes an ISO 2023 time format pattern (`hhmmss` / `hh:mm:ss` + optional fraction + optional tz).
///
/// # Arguments
///
/// * `pat` - Candidate time pattern slice.
#[must_use]
pub(super) fn parse_iso_time_pattern(pat: &str) -> Option<IsoTimePattern> {
    let (style, mut rest) = if let Some(r) = pat.strip_prefix("hh:mm:ss") {
        (IsoDelimiterStyle::Extended, r)
    } else {
        let r = pat.strip_prefix("hhmmss")?;
        (IsoDelimiterStyle::Basic, r)
    };

    let fraction = if let Some(&sep) = rest.as_bytes().first()
        && (sep == b'.' || sep == b',')
    {
        let after_sep = rest.get(1..).unwrap_or("");
        let s_count = after_sep.bytes().take_while(|&b| b == b's').count();
        if !(1..=9).contains(&s_count) {
            return None;
        }
        rest = after_sep.get(s_count..).unwrap_or("");
        Some((sep, u8::try_from(s_count).unwrap_or(1)))
    } else {
        None
    };

    let tz = match (rest, style) {
        ("", _) => IsoTzPattern::Local,
        ("Z", _) => IsoTzPattern::UtcZ,
        ("+hhmm", IsoDelimiterStyle::Basic) | ("+hh:mm", IsoDelimiterStyle::Extended) => {
            IsoTzPattern::SignedOffset
        }
        _ => return None,
    };

    Some(IsoTimePattern {
        style,
        fraction,
        tz,
    })
}

/// Adjusts `(lilian, seconds)` for timezone formatting (`Local`, `SignedOffset`, or `UtcZ` conversion).
///
/// # Arguments
///
/// * `fn_name` - Calling intrinsic name.
/// * `tz` - Target [`IsoTzPattern`].
/// * `lilian` - Local Lilian day (`1..=3,067,671`).
/// * `seconds` - Local seconds past midnight (`0 <= seconds < 86,400`).
/// * `offset_minutes` - Optional explicit offset in minutes (`-1439..=+1439`).
/// * `system_offset_minutes` - Optional UTC conversion offset when `tz == UtcZ`.
///
/// # Errors
///
/// Returns `Err(FixedDecimal, i32))` when validation, decoding, or execution fails.
pub(super) fn adjust_for_timezone(
    fn_name: &'static str,
    tz: IsoTzPattern,
    lilian: i64,
    seconds: &FixedDecimal,
    offset_minutes: Option<i32>,
    system_offset_minutes: Option<i32>,
) -> Result<(u32, FixedDecimal, i32)> {
    if let Some(off) = offset_minutes
        && off.abs() > MAX_UTC_OFFSET_MINUTES
    {
        return Err(ec_argument_function(
            fn_name,
            off.to_string(),
            "UTC offset must lie in -1439..=+1439 minutes",
        ));
    }
    if let Some(sys_off) = system_offset_minutes
        && sys_off.abs() > MAX_UTC_OFFSET_MINUTES
    {
        return Err(ec_argument_function(
            fn_name,
            sys_off.to_string(),
            "system UTC offset must lie in -1439..=+1439 minutes",
        ));
    }

    match tz {
        IsoTzPattern::Local => Ok((u32::try_from(lilian).unwrap_or(1), *seconds, 0)),
        IsoTzPattern::SignedOffset => {
            let Some(off) = offset_minutes else {
                return Err(ec_argument_function(
                    fn_name,
                    "missing-offset",
                    "offset argument is required when format specifies +hhmm/+hh:mm",
                ));
            };
            Ok((u32::try_from(lilian).unwrap_or(1), *seconds, off))
        }
        IsoTzPattern::UtcZ => {
            let active_off = system_offset_minutes.or(offset_minutes).unwrap_or(0);
            if active_off == 0 {
                return Ok((u32::try_from(lilian).unwrap_or(1), *seconds, 0));
            }
            let shift_secs = FixedDecimal::from_i64(i64::from(active_off) * 60);
            let (mut utc_secs, _) = seconds
                .checked_sub(&shift_secs)
                .unwrap_or((*seconds, SizeErrorStatus::Exact));
            let day_sec = FixedDecimal::from_i64(SECONDS_PER_DAY);
            let mut utc_lilian = lilian;
            if utc_secs.is_negative() {
                utc_secs = utc_secs
                    .checked_add(&day_sec)
                    .map_or(FixedDecimal::ZERO, |(d, _)| d);
                utc_lilian -= 1;
            } else if utc_secs.cmp_numeric(&day_sec).is_ge() {
                utc_secs = utc_secs
                    .checked_sub(&day_sec)
                    .map_or(FixedDecimal::ZERO, |(d, _)| d);
                utc_lilian += 1;
            }
            let validated_day = validate_lilian(fn_name, utc_lilian)?;
            Ok((validated_day, utc_secs, 0))
        }
    }
}

/// Appends a zero-padded 4-digit ASCII year (`0000`..`9999`) to `out` without `core::fmt`.
///
/// # Arguments
///
/// * `out` - Destination ASCII buffer.
/// * `val` - Four-digit value (`0..=9999`).
#[inline]
pub(super) fn push_u32_pad4(out: &mut String, val: u32) {
    let rem = val % 10_000;
    out.push(char::from(b'0' + u8::try_from(rem / 1_000).unwrap_or(0)));
    out.push(char::from(
        b'0' + u8::try_from((rem / 100) % 10).unwrap_or(0),
    ));
    out.push(char::from(
        b'0' + u8::try_from((rem / 10) % 10).unwrap_or(0),
    ));
    out.push(char::from(b'0' + u8::try_from(rem % 10).unwrap_or(0)));
}

/// Appends a zero-padded 3-digit ASCII ordinal day (`000`..`999`) to `out` without `core::fmt`.
///
/// # Arguments
///
/// * `out` - Destination ASCII buffer.
/// * `val` - Three-digit value (`0..=999`).
#[inline]
pub(super) fn push_u16_pad3(out: &mut String, val: u16) {
    let rem = val % 1_000;
    out.push(char::from(b'0' + u8::try_from(rem / 100).unwrap_or(0)));
    out.push(char::from(
        b'0' + u8::try_from((rem / 10) % 10).unwrap_or(0),
    ));
    out.push(char::from(b'0' + u8::try_from(rem % 10).unwrap_or(0)));
}

/// Appends a zero-padded 2-digit ASCII number (`00`..`99`) to `out` without `core::fmt`.
///
/// # Arguments
///
/// * `out` - Destination ASCII buffer.
/// * `val` - Two-digit value (`0..=99`).
#[inline]
pub(super) fn push_u8_pad2(out: &mut String, val: u8) {
    let rem = val % 100;
    out.push(char::from(b'0' + (rem / 10)));
    out.push(char::from(b'0' + (rem % 10)));
}

/// Formats `lilian` (`1..=3,067,671`) according to `dp`.
///
/// # Arguments
///
/// * `dp` - Target [`IsoDatePattern`].
/// * `lilian` - Validated Lilian day number.
#[must_use]
pub(super) fn render_iso_date(dp: IsoDatePattern, lilian: u32) -> String {
    let mut out = String::with_capacity(10);
    match dp {
        IsoDatePattern::BasicCalendar => {
            let (y, m, d) = ymd_from_lilian_u32(lilian);
            push_u32_pad4(&mut out, u32::from(y));
            push_u8_pad2(&mut out, m);
            push_u8_pad2(&mut out, d);
        }
        IsoDatePattern::ExtendedCalendar => {
            let (y, m, d) = ymd_from_lilian_u32(lilian);
            push_u32_pad4(&mut out, u32::from(y));
            out.push('-');
            push_u8_pad2(&mut out, m);
            out.push('-');
            push_u8_pad2(&mut out, d);
        }
        IsoDatePattern::BasicOrdinal => {
            let (y, doy) = ordinal_from_lilian_u32(lilian);
            push_u32_pad4(&mut out, u32::from(y));
            push_u16_pad3(&mut out, doy);
        }
        IsoDatePattern::ExtendedOrdinal => {
            let (y, doy) = ordinal_from_lilian_u32(lilian);
            push_u32_pad4(&mut out, u32::from(y));
            out.push('-');
            push_u16_pad3(&mut out, doy);
        }
        IsoDatePattern::BasicWeek => {
            let (wy, w, wd) = iso_week_date_from_lilian(lilian);
            push_u32_pad4(&mut out, u32::from(wy));
            out.push('W');
            push_u8_pad2(&mut out, w);
            out.push(char::from(b'0' + (wd % 10)));
        }
        IsoDatePattern::ExtendedWeek => {
            let (wy, w, wd) = iso_week_date_from_lilian(lilian);
            push_u32_pad4(&mut out, u32::from(wy));
            out.push_str("-W");
            push_u8_pad2(&mut out, w);
            out.push('-');
            out.push(char::from(b'0' + (wd % 10)));
        }
    }
    out
}

/// Formats `seconds` (`0 <= seconds < 86,400`) and `offset_minutes` according to `tp`.
///
/// # Arguments
///
/// * `tp` - Target [`IsoTimePattern`].
/// * `seconds` - Validated seconds past midnight.
/// * `offset_minutes` - Signed UTC offset in minutes (`-1439..=+1439`).
#[must_use]
pub(super) fn render_iso_time(
    tp: IsoTimePattern,
    seconds: &FixedDecimal,
    offset_minutes: i32,
) -> String {
    let frac_digits = tp.fraction.map_or(0_i16, |(_, n)| i16::from(n));
    let (quantized, _) = seconds
        .rescale(frac_digits, RoundingMode::Truncation)
        .unwrap_or((*seconds, SizeErrorStatus::Exact));
    let scale_pow = 10_u128.pow(u32::try_from(frac_digits).unwrap_or(0));
    let raw_units = quantized
        .mantissa()
        .to_i128()
        .map_or(0_u128, i128::unsigned_abs);
    let whole_secs = raw_units / scale_pow;
    let frac_val = raw_units % scale_pow;
    let hh = whole_secs / 3_600;
    let mm = (whole_secs % 3_600) / 60;
    let ss = whole_secs % 60;

    let mut out = match tp.style {
        IsoDelimiterStyle::Basic => format!("{hh:02}{mm:02}{ss:02}"),
        IsoDelimiterStyle::Extended => format!("{hh:02}:{mm:02}:{ss:02}"),
    };
    if let Some((sep, width)) = tp.fraction {
        out.push(char::from(sep));
        let w = usize::from(width);
        let _ignored = write!(out, "{frac_val:0w$}");
    }
    match tp.tz {
        IsoTzPattern::Local => {}
        IsoTzPattern::UtcZ => out.push('Z'),
        IsoTzPattern::SignedOffset => {
            let sign = if offset_minutes < 0 { '-' } else { '+' };
            let mag = offset_minutes.unsigned_abs();
            let oh = mag / 60;
            let om = mag % 60;
            match tp.style {
                IsoDelimiterStyle::Basic => {
                    let _ignored = write!(out, "{sign}{oh:02}{om:02}");
                }
                IsoDelimiterStyle::Extended => {
                    let _ignored = write!(out, "{sign}{oh:02}:{om:02}");
                }
            }
        }
    }
    out
}

/// Validates `bytes` against `spec`, returning `0` when valid or the 1-based position of the first invalid byte.
///
/// # Arguments
///
/// * `spec` - Parsed [`IsoFormatSpec`].
/// * `bytes` - Candidate formatted byte slice.
#[must_use]
pub(super) fn check_formatted_against_spec(spec: IsoFormatSpec, bytes: &[u8]) -> usize {
    let expected_len = match spec {
        IsoFormatSpec::Date(dp) => {
            let err = check_iso_date_prefix(dp, bytes);
            if err != 0 {
                return err;
            }
            dp.encoded_len()
        }
        IsoFormatSpec::Time(tp) => {
            let err = check_iso_time_at(tp, bytes, 0);
            if err != 0 {
                return err;
            }
            tp.encoded_len()
        }
        IsoFormatSpec::DateTime(dp, tp) => {
            let d_err = check_iso_date_prefix(dp, bytes);
            if d_err != 0 {
                return d_err;
            }
            let t_sep_idx = dp.encoded_len();
            let Some(&sep) = bytes.get(t_sep_idx) else {
                return t_sep_idx + 1;
            };
            if sep != b'T' {
                return t_sep_idx + 1;
            }
            let time_start = t_sep_idx + 1;
            let t_err = check_iso_time_at(tp, bytes, time_start);
            if t_err != 0 {
                return t_err;
            }
            time_start + tp.encoded_len()
        }
    };
    for (idx, &b) in bytes.iter().enumerate().skip(expected_len) {
        if b != b' ' {
            return idx + 1;
        }
    }
    0
}

/// Validates the date prefix of `bytes` against `dp`, returning `0` or the 1-based offending index.
///
/// # Arguments
///
/// * `dp` - Expected [`IsoDatePattern`].
/// * `bytes` - Input byte slice starting at offset `0`.
#[must_use]
pub(super) fn check_iso_date_prefix(dp: IsoDatePattern, bytes: &[u8]) -> usize {
    let y_err = check_bounded_digits(bytes, 0, 4, 1601, 9999);
    if y_err != 0 {
        return y_err;
    }
    let year = parse_4digits(bytes, 0);
    match dp {
        IsoDatePattern::BasicCalendar => {
            let m_err = check_bounded_digits(bytes, 4, 2, 1, 12);
            if m_err != 0 {
                return m_err;
            }
            let month = parse_2digits(bytes, 4);
            check_bounded_digits(bytes, 6, 2, 1, u32::from(days_in_month(year, month)))
        }
        IsoDatePattern::ExtendedCalendar => {
            if bytes.get(4).copied() != Some(b'-') {
                return 5;
            }
            let m_err = check_bounded_digits(bytes, 5, 2, 1, 12);
            if m_err != 0 {
                return m_err;
            }
            if bytes.get(7).copied() != Some(b'-') {
                return 8;
            }
            let month = parse_2digits(bytes, 5);
            check_bounded_digits(bytes, 8, 2, 1, u32::from(days_in_month(year, month)))
        }
        IsoDatePattern::BasicOrdinal => {
            check_bounded_digits(bytes, 4, 3, 1, u32::from(days_in_year(year)))
        }
        IsoDatePattern::ExtendedOrdinal => {
            if bytes.get(4).copied() != Some(b'-') {
                return 5;
            }
            check_bounded_digits(bytes, 5, 3, 1, u32::from(days_in_year(year)))
        }
        IsoDatePattern::BasicWeek => check_iso_week_tail(bytes, year, 4, false),
        IsoDatePattern::ExtendedWeek => {
            if bytes.get(4).copied() != Some(b'-') {
                return 5;
            }
            check_iso_week_tail(bytes, year, 5, true)
        }
    }
}

/// Validates the `Www[-]D` tail of an ISO week-date string, including Lilian bounds `1..=3,067,671`.
///
/// # Arguments
///
/// * `bytes` - Input byte slice.
/// * `year` - Validated 4-digit ISO week-year (`1601..=9999`).
/// * `w_pos` - 0-based index of literal `'W'`.
/// * `has_dash` - `true` for `"Www-D"`, `false` for `"WwwD"`.
#[must_use]
pub(super) fn check_iso_week_tail(bytes: &[u8], year: u16, w_pos: usize, has_dash: bool) -> usize {
    if bytes.get(w_pos).copied() != Some(b'W') {
        return w_pos + 1;
    }
    let max_w = u32::from(iso_weeks_in_year(year));
    let w_err = check_bounded_digits(bytes, w_pos + 1, 2, 1, max_w);
    if w_err != 0 {
        return w_err;
    }
    let d_pos = if has_dash {
        let dash_idx = w_pos + 3;
        if bytes.get(dash_idx).copied() != Some(b'-') {
            return dash_idx + 1;
        }
        w_pos + 4
    } else {
        w_pos + 3
    };
    let d_err = check_bounded_digits(bytes, d_pos, 1, 1, 7);
    if d_err != 0 {
        return d_err;
    }
    let week = i32::from(parse_2digits(bytes, w_pos + 1));
    let wd = i32::from(bytes.get(d_pos).copied().unwrap_or(b'1') - b'0');
    let lilian = i64::from(iso_week1_monday(year) + (week - 1) * 7 + (wd - 1));
    if !(MIN_LILIAN_DAY..=MAX_LILIAN_DAY).contains(&lilian) {
        return d_pos + 1;
    }
    0
}

/// Validates the time substring starting at `base_idx` against `tp`, returning `0` or 1-based error index.
///
/// # Arguments
///
/// * `tp` - Expected [`IsoTimePattern`].
/// * `bytes` - Full input byte slice.
/// * `base_idx` - 0-based starting index of the time portion.
#[must_use]
pub(super) fn check_iso_time_at(tp: IsoTimePattern, bytes: &[u8], base_idx: usize) -> usize {
    let mut pos = base_idx;
    let h_err = check_bounded_digits(bytes, pos, 2, 0, 23);
    if h_err != 0 {
        return h_err;
    }
    pos += 2;
    if tp.style == IsoDelimiterStyle::Extended {
        if bytes.get(pos).copied() != Some(b':') {
            return pos + 1;
        }
        pos += 1;
    }
    let m_err = check_bounded_digits(bytes, pos, 2, 0, 59);
    if m_err != 0 {
        return m_err;
    }
    pos += 2;
    if tp.style == IsoDelimiterStyle::Extended {
        if bytes.get(pos).copied() != Some(b':') {
            return pos + 1;
        }
        pos += 1;
    }
    let s_err = check_bounded_digits(bytes, pos, 2, 0, 59);
    if s_err != 0 {
        return s_err;
    }
    pos += 2;

    if let Some((sep, frac_count)) = tp.fraction {
        if bytes.get(pos).copied() != Some(sep) {
            return pos + 1;
        }
        pos += 1;
        for _ in 0..frac_count {
            let Some(&b) = bytes.get(pos) else {
                return pos + 1;
            };
            if !b.is_ascii_digit() {
                return pos + 1;
            }
            pos += 1;
        }
    }

    match tp.tz {
        IsoTzPattern::Local => 0,
        IsoTzPattern::UtcZ => {
            if bytes.get(pos).copied() == Some(b'Z') {
                0
            } else {
                pos + 1
            }
        }
        IsoTzPattern::SignedOffset => check_tz_offset_at(tp.style, bytes, pos),
    }
}

/// Validates a `+hhmm` or `+hh:mm` timezone suffix starting at `pos` (`-00:00` rejected per ISO 8601).
///
/// # Arguments
///
/// * `style` - Basic vs extended delimiter style.
/// * `bytes` - Full input byte slice.
/// * `pos` - 0-based index of `+` or `-`.
#[must_use]
pub(super) fn check_tz_offset_at(style: IsoDelimiterStyle, bytes: &[u8], pos: usize) -> usize {
    let Some(&sign) = bytes.get(pos) else {
        return pos + 1;
    };
    if sign != b'+' && sign != b'-' && sign != b'0' {
        return pos + 1;
    }
    let h_err = check_bounded_digits(bytes, pos + 1, 2, 0, 23);
    if h_err != 0 {
        return h_err;
    }
    let m_pos = if style == IsoDelimiterStyle::Extended {
        if bytes.get(pos + 3).copied() != Some(b':') {
            return pos + 4;
        }
        pos + 4
    } else {
        pos + 3
    };
    let m_err = check_bounded_digits(bytes, m_pos, 2, 0, 59);
    if m_err != 0 {
        return m_err;
    }
    let oh = parse_2digits(bytes, pos + 1);
    let om = parse_2digits(bytes, m_pos);
    if sign == b'0'
        && let Some(idx) = [pos + 1, pos + 2, m_pos, m_pos + 1]
            .into_iter()
            .find(|&idx| bytes.get(idx).copied() != Some(b'0'))
    {
        return idx + 1;
    }
    // ISO 8601 / ISO COBOL forbids `-0000` / `-00:00`.
    if sign == b'-' && oh == 0 && om == 0 {
        return m_pos + 2;
    }
    0
}

/// Checks `width` ASCII digits starting at `start` against `[min_val, max_val]` character-by-character,
/// pinpointing the exact 1-based position where no completion in `[min_val, max_val]` remains possible.
///
/// # Arguments
///
/// * `bytes` - Input byte slice.
/// * `start` - 0-based start offset.
/// * `width` - Expected digit width (`1..=4`).
/// * `min_val` - Minimum valid integer value.
/// * `max_val` - Maximum valid integer value.
#[must_use]
pub(super) fn check_bounded_digits(
    bytes: &[u8],
    start: usize,
    width: usize,
    min_val: u32,
    max_val: u32,
) -> usize {
    let mut prefix = 0_u32;
    for i in 0..width {
        let idx = start + i;
        let Some(&b) = bytes.get(idx) else {
            return idx + 1;
        };
        if !b.is_ascii_digit() {
            return idx + 1;
        }
        prefix = prefix * 10 + u32::from(b - b'0');
        let rem_digits = u32::try_from(width - 1 - i).unwrap_or(0);
        let span = 10_u32.pow(rem_digits);
        let lowest_completion = prefix * span;
        let highest_completion = prefix * span + (span - 1);
        if highest_completion < min_val || lowest_completion > max_val {
            return idx + 1;
        }
    }
    0
}

/// Parses an already-validated ISO date slice into a 1-based Lilian day number.
///
/// # Arguments
///
/// * `dp` - Validated [`IsoDatePattern`].
/// * `date_bytes` - Validated date bytes.
#[must_use]
pub(super) fn parse_validated_iso_date(dp: IsoDatePattern, date_bytes: &[u8]) -> u32 {
    let year = parse_4digits(date_bytes, 0);
    match dp {
        IsoDatePattern::BasicCalendar => {
            let m = parse_2digits(date_bytes, 4);
            let d = parse_2digits(date_bytes, 6);
            lilian_from_ymd(year, m, d)
        }
        IsoDatePattern::ExtendedCalendar => {
            let m = parse_2digits(date_bytes, 5);
            let d = parse_2digits(date_bytes, 8);
            lilian_from_ymd(year, m, d)
        }
        IsoDatePattern::BasicOrdinal => {
            let doy = parse_3digits(date_bytes, 4);
            days_before_year(year) + u32::from(doy)
        }
        IsoDatePattern::ExtendedOrdinal => {
            let doy = parse_3digits(date_bytes, 5);
            days_before_year(year) + u32::from(doy)
        }
        IsoDatePattern::BasicWeek => {
            let w = i32::from(parse_2digits(date_bytes, 5));
            let wd = i32::from(date_bytes.get(7).copied().unwrap_or(b'1') - b'0');
            u32::try_from(iso_week1_monday(year) + (w - 1) * 7 + (wd - 1)).unwrap_or(1)
        }
        IsoDatePattern::ExtendedWeek => {
            let w = i32::from(parse_2digits(date_bytes, 6));
            let wd = i32::from(date_bytes.get(9).copied().unwrap_or(b'1') - b'0');
            u32::try_from(iso_week1_monday(year) + (w - 1) * 7 + (wd - 1)).unwrap_or(1)
        }
    }
}

/// Parses an already-validated ISO time slice into exact `FixedDecimal` seconds past midnight.
///
/// # Arguments
///
/// * `tp` - Validated [`IsoTimePattern`].
/// * `time_bytes` - Validated time bytes.
#[must_use]
pub(super) fn parse_validated_iso_time_seconds(
    tp: IsoTimePattern,
    time_bytes: &[u8],
) -> FixedDecimal {
    let (hh, mm, ss, frac_start) = match tp.style {
        IsoDelimiterStyle::Basic => (
            u64::from(parse_2digits(time_bytes, 0)),
            u64::from(parse_2digits(time_bytes, 2)),
            u64::from(parse_2digits(time_bytes, 4)),
            6_usize,
        ),
        IsoDelimiterStyle::Extended => (
            u64::from(parse_2digits(time_bytes, 0)),
            u64::from(parse_2digits(time_bytes, 3)),
            u64::from(parse_2digits(time_bytes, 6)),
            8_usize,
        ),
    };
    let whole_secs = hh * 3_600 + mm * 60 + ss;
    let Some((_, frac_digits)) = tp.fraction else {
        return FixedDecimal::try_new(
            SignedInt256::from_parts(Uint256::from_u64(whole_secs), DecimalSign::Positive),
            0,
        )
        .unwrap_or(FixedDecimal::ZERO);
    };
    let mut mant = whole_secs;
    for i in 0..usize::from(frac_digits) {
        let d = u64::from(time_bytes.get(frac_start + 1 + i).copied().unwrap_or(b'0') - b'0');
        mant = mant * 10 + d;
    }
    FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::from_u64(mant), DecimalSign::Positive),
        i16::from(frac_digits),
    )
    .unwrap_or(FixedDecimal::ZERO)
}

/// Normalizes an optional locale tag, rejecting explicitly empty/whitespace-only locale strings.
///
/// # Arguments
///
/// * `fn_name` - Calling intrinsic name.
/// * `locale` - Optional locale parameter.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn normalize_locale_tag(fn_name: &'static str, locale: Option<&str>) -> Result<String> {
    let Some(raw) = locale else {
        return Ok(String::from("iso"));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ec_argument_function(
            fn_name,
            raw,
            "explicit locale name must not be empty",
        ));
    }
    let base = trimmed
        .split(['.', '@'])
        .next()
        .unwrap_or(trimmed)
        .replace('-', "_")
        .to_ascii_lowercase();
    Ok(base)
}

/// Formats `(hh, mm, ss)` according to a normalized locale tag (`en_us` 12-hour vs ISO 24-hour).
///
/// # Arguments
///
/// * `hh` - Hour (`0..=23`).
/// * `mm` - Minute (`0..=59`).
/// * `ss` - Second (`0..=60`).
/// * `locale_tag` - Normalized lowercase locale tag.
#[must_use]
pub(super) fn format_hms_for_locale(hh: u8, mm: u8, ss: u8, locale_tag: &str) -> String {
    if locale_tag == "en_us" {
        let (h12, mer) = match hh {
            0 => (12, "AM"),
            1..=11 => (hh, "AM"),
            12 => (12, "PM"),
            _ => (hh - 12, "PM"),
        };
        return format!("{h12:02}:{mm:02}:{ss:02} {mer}");
    }
    format!("{hh:02}:{mm:02}:{ss:02}")
}

/// Encodes a two-digit `0..=99` value into ASCII tens and ones bytes.
///
/// # Arguments
///
/// * `val` - Unsigned byte value in `0..=99`.
#[must_use]
pub(super) const fn two_ascii_digits(val: u8) -> (u8, u8) {
    (b'0' + (val / 10) % 10, b'0' + val % 10)
}

/// Reads a 2-digit ASCII number at `offset`.
///
/// # Arguments
///
/// * `bytes` - Digit buffer.
/// * `offset` - Starting index.
#[must_use]
pub(super) fn parse_2digits(bytes: &[u8], offset: usize) -> u8 {
    let d0 = bytes
        .get(offset)
        .copied()
        .unwrap_or(b'0')
        .wrapping_sub(b'0');
    let d1 = bytes
        .get(offset + 1)
        .copied()
        .unwrap_or(b'0')
        .wrapping_sub(b'0');
    d0.saturating_mul(10).saturating_add(d1)
}

/// Reads a 3-digit ASCII number at `offset`.
///
/// # Arguments
///
/// * `bytes` - Digit buffer.
/// * `offset` - Starting index.
#[must_use]
pub(super) fn parse_3digits(bytes: &[u8], offset: usize) -> u16 {
    let d0 = u16::from(
        bytes
            .get(offset)
            .copied()
            .unwrap_or(b'0')
            .wrapping_sub(b'0'),
    );
    let d12 = u16::from(parse_2digits(bytes, offset + 1));
    d0 * 100 + d12
}

/// Reads a 4-digit ASCII number at `offset`.
///
/// # Arguments
///
/// * `bytes` - Digit buffer.
/// * `offset` - Starting index.
#[must_use]
pub(super) fn parse_4digits(bytes: &[u8], offset: usize) -> u16 {
    let hi = u16::from(parse_2digits(bytes, offset));
    let lo = u16::from(parse_2digits(bytes, offset + 2));
    hi * 100 + lo
}
