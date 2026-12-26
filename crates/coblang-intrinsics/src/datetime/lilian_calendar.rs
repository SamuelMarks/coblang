//! Cohesive `lilian_calendar` submodule for `datetime`.

use super::iso8601_formatted::{
    adjust_for_timezone, apply_cob_current_date, check_formatted_against_spec,
    format_21_byte_timestamp, format_hms_for_locale, normalize_locale_tag, parse_2digits,
    parse_iso_format, parse_validated_iso_date, parse_validated_iso_time_seconds, render_iso_date,
    render_iso_time, resolve_sliding_year, validate_clock_snapshot, validate_lilian,
    validate_seconds_range,
};
use super::{
    ClockSnapshot, IsoDatePattern, IsoDelimiterStyle, IsoFormatSpec, IsoTimePattern, IsoTzPattern,
    MAX_LILIAN_DAY, MIN_LILIAN_DAY, SECONDS_PER_DAY, UtcOffsetSpec,
};
use crate::ec_argument_function;
use coblang_common::Result;
use coblang_decimal::{
    DecimalSign, FixedDecimal, RoundingMode, SignedInt256, SizeErrorStatus, Uint256,
};

impl ClockSnapshot {
    /// Constructs a UTC [`ClockSnapshot`] from UNIX epoch seconds (`1970-01-01T00:00:00Z = 0`) and nanoseconds.
    ///
    /// # Arguments
    ///
    /// * `unix_seconds` - Signed seconds since `1970-01-01T00:00:00Z`.
    /// * `subsec_nanos` - Subsecond nanoseconds clamped to `0..=999_999_999`.
    #[must_use]
    pub fn from_unix_utc(unix_seconds: i64, subsec_nanos: u32) -> Self {
        // 1970-01-01 is Lilian day 134,775 (`1601-01-01` = 1).
        let days_from_epoch = unix_seconds.div_euclid(SECONDS_PER_DAY);
        let secs_of_day = unix_seconds.rem_euclid(SECONDS_PER_DAY);
        let lilian = (days_from_epoch + 134_775).clamp(MIN_LILIAN_DAY, MAX_LILIAN_DAY);
        let (year, month, day) = ymd_from_lilian_u32(u32::try_from(lilian).unwrap_or(1));
        let hour = u8::try_from(secs_of_day / 3_600).unwrap_or(0);
        let minute = u8::try_from((secs_of_day % 3_600) / 60).unwrap_or(0);
        let second = u8::try_from(secs_of_day % 60).unwrap_or(0);
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanosecond: subsec_nanos.min(999_999_999),
            offset: UtcOffsetSpec::Minutes(0),
        }
    }

    /// Captures the current system UTC clock as a [`ClockSnapshot`].
    #[must_use]
    pub fn now_system_utc() -> Self {
        let (secs, subsec_nanos) = coblang_common::current_unix_timestamp_utc();
        Self::from_unix_utc(secs, subsec_nanos)
    }
}

impl IsoDatePattern {
    /// Returns the [`IsoDelimiterStyle`] of this date pattern.
    #[must_use]
    pub(super) const fn style(self) -> IsoDelimiterStyle {
        match self {
            Self::BasicCalendar | Self::BasicOrdinal | Self::BasicWeek => IsoDelimiterStyle::Basic,
            Self::ExtendedCalendar | Self::ExtendedOrdinal | Self::ExtendedWeek => {
                IsoDelimiterStyle::Extended
            }
        }
    }

    /// Returns the exact character byte length produced by this date pattern.
    #[must_use]
    pub(super) const fn encoded_len(self) -> usize {
        match self {
            Self::BasicOrdinal => 7,
            Self::BasicCalendar | Self::ExtendedOrdinal | Self::BasicWeek => 8,
            Self::ExtendedCalendar | Self::ExtendedWeek => 10,
        }
    }
}

impl IsoTimePattern {
    /// Returns the exact character byte length produced by this time pattern.
    #[must_use]
    pub(super) const fn encoded_len(self) -> usize {
        let base = match self.style {
            IsoDelimiterStyle::Basic => 6,
            IsoDelimiterStyle::Extended => 8,
        };
        let frac = match self.fraction {
            None => 0,
            Some((_, n)) => 1 + (n as usize),
        };
        let tz = match (self.tz, self.style) {
            (IsoTzPattern::Local, _) => 0,
            (IsoTzPattern::UtcZ, _) => 1,
            (IsoTzPattern::SignedOffset, IsoDelimiterStyle::Basic) => 5,
            (IsoTzPattern::SignedOffset, IsoDelimiterStyle::Extended) => 6,
        };
        base + frac + tz
    }
}

/// Evaluates `FUNCTION CURRENT-DATE` (21-byte `"YYYYMMDDHHMMSShh+HHMM"`), honoring `COB_CURRENT_DATE`.
///
/// # Arguments
///
/// * `clock` - Base [`ClockSnapshot`] before applying any override.
/// * `cob_current_date` - Optional `COB_CURRENT_DATE` environment string override.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `cob_current_date` is malformed or encodes an invalid calendar date/time.
pub fn dt_current_date(clock: ClockSnapshot, cob_current_date: Option<&str>) -> Result<[u8; 21]> {
    let effective = apply_cob_current_date(clock, cob_current_date)?;
    validate_clock_snapshot(&effective, "CURRENT-DATE")?;
    Ok(format_21_byte_timestamp(&effective))
}

/// Evaluates `FUNCTION WHEN-COMPILED` (21-byte `"YYYYMMDDHHMMSShh+HHMM"`).
///
/// # Arguments
///
/// * `compiled_at` - Compile-time [`ClockSnapshot`] recorded for the compilation unit.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `compiled_at` falls outside valid ISO calendar/time bounds.
pub fn dt_when_compiled(compiled_at: ClockSnapshot) -> Result<[u8; 21]> {
    validate_clock_snapshot(&compiled_at, "WHEN-COMPILED")?;
    Ok(format_21_byte_timestamp(&compiled_at))
}

/// Computes exact nanosecond-scale (`9`) seconds past midnight for an already-validated [`ClockSnapshot`].
///
/// # Arguments
///
/// * `clock` - Pre-validated [`ClockSnapshot`].
#[must_use]
pub(super) fn seconds_past_midnight_unchecked(clock: ClockSnapshot) -> FixedDecimal {
    let whole_secs =
        u64::from(clock.hour) * 3_600 + u64::from(clock.minute) * 60 + u64::from(clock.second);
    let total_nanos = whole_secs * 1_000_000_000 + u64::from(clock.nanosecond);
    FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::from_u64(total_nanos), DecimalSign::Positive),
        9,
    )
    .unwrap_or(FixedDecimal::ZERO)
}

/// Evaluates `FUNCTION SECONDS-PAST-MIDNIGHT` (`0 <= s < 86401`, nanosecond scale `9`).
///
/// # Arguments
///
/// * `clock` - Active [`ClockSnapshot`].
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `clock` contains out-of-bounds time fields.
pub fn dt_seconds_past_midnight(clock: ClockSnapshot) -> Result<FixedDecimal> {
    validate_clock_snapshot(&clock, "SECONDS-PAST-MIDNIGHT")?;
    Ok(seconds_past_midnight_unchecked(clock))
}

/// Evaluates `FUNCTION SECONDS-PAST-MIDNIGHT` honoring an optional `COB_CURRENT_DATE` / `GCOBOL_CURRENT_DATE` override.
///
/// # Arguments
///
/// * `clock` - Base [`ClockSnapshot`].
/// * `cob_current_date` - Optional current-date environment override string.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `cob_current_date` or the resulting clock snapshot is invalid.
pub fn dt_seconds_past_midnight_env(
    clock: ClockSnapshot,
    cob_current_date: Option<&str>,
) -> Result<FixedDecimal> {
    let effective = apply_cob_current_date(clock, cob_current_date)?;
    dt_seconds_past_midnight(effective)
}

/// Evaluates `FUNCTION COMBINED-DATETIME` with `gcobol` `(YYYYMMDD, hhmmss)` calendar extension support.
///
/// # Arguments
///
/// * `lilian` - Lilian date integer in `1..=3,067,671` (or 8-digit `YYYYMMDD` in `gcobol` mode).
/// * `seconds` - Seconds past midnight (`0 <= seconds < 86,400`, or 6-digit `hhmmss` in `gcobol` mode).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if neither standard `(lilian, seconds)` nor `(YYYYMMDD, hhmmss)` is valid.
pub fn dt_combined_datetime_gcobol(lilian: i64, seconds: &FixedDecimal) -> Result<FixedDecimal> {
    if (MIN_LILIAN_DAY..=MAX_LILIAN_DAY).contains(&lilian) {
        return dt_combined_datetime(lilian, seconds);
    }
    if dt_test_date_yyyymmdd(lilian) == 0 && seconds.scale() == 0 {
        let hms = i64::try_from(seconds.mantissa().to_i128_saturating()).unwrap_or(-1);
        let hh = hms / 10_000;
        let mm = (hms / 100) % 100;
        let ss = hms % 100;
        if hms >= 0 && hh <= 23 && mm <= 59 && ss <= 59 {
            let frac = FixedDecimal::try_new(seconds.mantissa(), 6).unwrap_or(FixedDecimal::ZERO);
            let base = FixedDecimal::from_i64(lilian);
            let (combined, _) = base
                .checked_add(&frac)
                .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Exact));
            return Ok(combined);
        }
    }
    dt_combined_datetime(lilian, seconds)
}

/// Evaluates `FUNCTION INTEGER-OF-DATE(yyyymmdd)` (`16010101 -> 1` .. `99991231 -> 3,067,671`).
///
/// # Arguments
///
/// * `yyyymmdd` - 8-digit Gregorian integer `YYYYMMDD`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `yyyymmdd` is not a valid Gregorian date in `1601..=9999`.
pub fn dt_integer_of_date(yyyymmdd: i64) -> Result<i64> {
    if dt_test_date_yyyymmdd(yyyymmdd) != 0 {
        return Err(ec_argument_function(
            "INTEGER-OF-DATE",
            yyyymmdd.to_string(),
            "argument must be a valid Gregorian YYYYMMDD in 16010101..=99991231",
        ));
    }
    let year = u16::try_from(yyyymmdd / 10_000).unwrap_or(1601);
    let month = u8::try_from((yyyymmdd / 100) % 100).unwrap_or(1);
    let day = u8::try_from(yyyymmdd % 100).unwrap_or(1);
    Ok(i64::from(lilian_from_ymd(year, month, day)))
}

/// Evaluates `FUNCTION DATE-OF-INTEGER(lilian)` (`1 -> 16010101` .. `3,067,671 -> 99991231`).
///
/// # Arguments
///
/// * `lilian` - Lilian day number in `1..=3,067,671`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `lilian` lies outside `1..=3,067,671`.
pub fn dt_date_of_integer(lilian: i64) -> Result<i64> {
    let lilian_u32 = validate_lilian("DATE-OF-INTEGER", lilian)?;
    let (year, month, day) = ymd_from_lilian_u32(lilian_u32);
    Ok(i64::from(year) * 10_000 + i64::from(month) * 100 + i64::from(day))
}

/// Evaluates `FUNCTION INTEGER-OF-DAY(yyyyddd)` (`1601001 -> 1` .. `9999365 -> 3,067,671`).
///
/// # Arguments
///
/// * `yyyyddd` - 7-digit Julian/ordinal integer `YYYYDDD`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `yyyyddd` is not a valid ordinal date in `1601..=9999`.
pub fn dt_integer_of_day(yyyyddd: i64) -> Result<i64> {
    if dt_test_day_yyyyddd(yyyyddd) != 0 {
        return Err(ec_argument_function(
            "INTEGER-OF-DAY",
            yyyyddd.to_string(),
            "argument must be a valid ordinal YYYYDDD in 1601001..=9999365",
        ));
    }
    let year = u16::try_from(yyyyddd / 1_000).unwrap_or(1601);
    let doy = u16::try_from(yyyyddd % 1_000).unwrap_or(1);
    Ok(i64::from(days_before_year(year) + u32::from(doy)))
}

/// Evaluates `FUNCTION DAY-OF-INTEGER(lilian)` (`1 -> 1601001` .. `3,067,671 -> 9999365`).
///
/// # Arguments
///
/// * `lilian` - Lilian day number in `1..=3,067,671`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `lilian` lies outside `1..=3,067,671`.
pub fn dt_day_of_integer(lilian: i64) -> Result<i64> {
    let lilian_u32 = validate_lilian("DAY-OF-INTEGER", lilian)?;
    let (year, doy) = ordinal_from_lilian_u32(lilian_u32);
    Ok(i64::from(year) * 1_000 + i64::from(doy))
}

/// Evaluates `FUNCTION YEAR-TO-YYYY(yy [, window_offset [, execution_year]])`.
///
/// # Arguments
///
/// * `yy` - 2-digit year in `0..=99`.
/// * `window_offset` - Sliding window upper offset (defaults to `50` when `None`).
/// * `execution_year` - Reference 4-digit year (`1601..=9999`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `yy` is outside `0..=99`, `execution_year` is outside
/// `1601..=9999`, or `execution_year + window_offset` lies outside `1700..=9999`.
pub fn dt_year_to_yyyy(yy: i64, window_offset: Option<i64>, execution_year: u16) -> Result<i64> {
    resolve_sliding_year("YEAR-TO-YYYY", yy, window_offset, execution_year)
}

/// Evaluates `FUNCTION DATE-TO-YYYYMMDD(yymmdd [, window_offset [, execution_year]])`.
///
/// # Arguments
///
/// * `yymmdd` - 6-digit date `YYMMDD` (`000101..=991231`).
/// * `window_offset` - Sliding window upper offset (defaults to `50` when `None`).
/// * `execution_year` - Reference 4-digit year (`1601..=9999`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `yymmdd` or the resulting 4-digit calendar date is invalid.
pub fn dt_date_to_yyyymmdd(
    yymmdd: i64,
    window_offset: Option<i64>,
    execution_year: u16,
) -> Result<i64> {
    if !(101..=991_231).contains(&yymmdd) {
        return Err(ec_argument_function(
            "DATE-TO-YYYYMMDD",
            yymmdd.to_string(),
            "argument must lie in 000101..=991231",
        ));
    }
    let yy = yymmdd / 10_000;
    let mmdd = yymmdd % 10_000;
    let yyyy = resolve_sliding_year("DATE-TO-YYYYMMDD", yy, window_offset, execution_year)?;
    let full = yyyy * 10_000 + mmdd;
    if dt_test_date_yyyymmdd(full) != 0 {
        return Err(ec_argument_function(
            "DATE-TO-YYYYMMDD",
            yymmdd.to_string(),
            "resolved YYYYMMDD is not a valid calendar date",
        ));
    }
    Ok(full)
}

/// Evaluates `FUNCTION DAY-TO-YYYYDDD(yyddd [, window_offset [, execution_year]])`.
///
/// # Arguments
///
/// * `yyddd` - 5-digit ordinal date `YYDDD` (`00001..=99366`).
/// * `window_offset` - Sliding window upper offset (defaults to `50` when `None`).
/// * `execution_year` - Reference 4-digit year (`1601..=9999`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `yyddd` or the resulting 4-digit ordinal date is invalid.
pub fn dt_day_to_yyyyddd(
    yyddd: i64,
    window_offset: Option<i64>,
    execution_year: u16,
) -> Result<i64> {
    if !(1..=99_366).contains(&yyddd) {
        return Err(ec_argument_function(
            "DAY-TO-YYYYDDD",
            yyddd.to_string(),
            "argument must lie in 00001..=99366",
        ));
    }
    let yy = yyddd / 1_000;
    let ddd = yyddd % 1_000;
    let yyyy = resolve_sliding_year("DAY-TO-YYYYDDD", yy, window_offset, execution_year)?;
    let full = yyyy * 1_000 + ddd;
    if dt_test_day_yyyyddd(full) != 0 {
        return Err(ec_argument_function(
            "DAY-TO-YYYYDDD",
            yyddd.to_string(),
            "resolved YYYYDDD is not a valid ordinal date",
        ));
    }
    Ok(full)
}

/// Evaluates `FUNCTION COMBINED-DATETIME(lilian, seconds)` (`lilian + seconds / 100,000`).
///
/// # Arguments
///
/// * `lilian` - Lilian date integer in `1..=3,067,671`.
/// * `seconds` - Seconds past midnight satisfying `0 <= seconds < 86,400`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `lilian` or `seconds` is out of bounds.
pub fn dt_combined_datetime(lilian: i64, seconds: &FixedDecimal) -> Result<FixedDecimal> {
    let _ignored = validate_lilian("COMBINED-DATETIME", lilian)?;
    validate_seconds_range("COMBINED-DATETIME", seconds)?;
    let shifted_scale = seconds.scale().saturating_add(5);
    if shifted_scale > FixedDecimal::MAX_INTERMEDIATE_SCALE {
        return Err(ec_argument_function(
            "COMBINED-DATETIME",
            seconds.to_string(),
            "seconds fractional precision exceeds decimal capacity",
        ));
    }
    let frac =
        FixedDecimal::try_new(seconds.mantissa(), shifted_scale).unwrap_or(FixedDecimal::ZERO);
    let base = FixedDecimal::from_i64(lilian);
    let (combined, _) = base
        .checked_add(&frac)
        .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Exact));
    Ok(combined)
}

/// Evaluates `FUNCTION FORMATTED-CURRENT-DATE(format_str)` honoring `COB_CURRENT_DATE`.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 date, time, or combined datetime format literal.
/// * `clock` - Base [`ClockSnapshot`].
/// * `cob_current_date` - Optional `COB_CURRENT_DATE` override.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `format_str` or the effective clock is invalid.
pub fn dt_formatted_current_date(
    format_str: &str,
    clock: ClockSnapshot,
    cob_current_date: Option<&str>,
) -> Result<String> {
    let effective = apply_cob_current_date(clock, cob_current_date)?;
    validate_clock_snapshot(&effective, "FORMATTED-CURRENT-DATE")?;
    let spec = parse_iso_format("FORMATTED-CURRENT-DATE", format_str)?;
    let lilian = i64::from(lilian_from_ymd(
        effective.year,
        effective.month,
        effective.day,
    ));
    let secs = seconds_past_midnight_unchecked(effective);
    let offset_min = match effective.offset {
        UtcOffsetSpec::Unknown => 0,
        UtcOffsetSpec::Minutes(m) => i32::from(m),
    };
    match spec {
        IsoFormatSpec::Date(dp) => Ok(render_iso_date(dp, u32::try_from(lilian).unwrap_or(1))),
        IsoFormatSpec::Time(tp) => {
            let (_, adj_secs, eff_off) = adjust_for_timezone(
                "FORMATTED-CURRENT-DATE",
                tp.tz,
                lilian,
                &secs,
                Some(offset_min),
                None,
            )?;
            Ok(render_iso_time(tp, &adj_secs, eff_off))
        }
        IsoFormatSpec::DateTime(dp, tp) => {
            let (adj_lilian, adj_secs, eff_off) = adjust_for_timezone(
                "FORMATTED-CURRENT-DATE",
                tp.tz,
                lilian,
                &secs,
                Some(offset_min),
                None,
            )?;
            let mut out = render_iso_date(dp, adj_lilian);
            out.push('T');
            out.push_str(&render_iso_time(tp, &adj_secs, eff_off));
            Ok(out)
        }
    }
}

/// Evaluates `FUNCTION FORMATTED-DATE(format_str, lilian)`.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 date format pattern (`YYYYMMDD`, `YYYY-MM-DD`, `YYYYDDD`, `YYYY-DDD`, `YYYYWwwD`, `YYYY-Www-D`).
/// * `lilian` - Lilian date integer in `1..=3,067,671`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `format_str` is not a date-only format or `lilian` is out of bounds.
pub fn dt_formatted_date(format_str: &str, lilian: i64) -> Result<String> {
    let spec = parse_iso_format("FORMATTED-DATE", format_str)?;
    let IsoFormatSpec::Date(dp) = spec else {
        return Err(ec_argument_function(
            "FORMATTED-DATE",
            format_str,
            "format must be an ISO date pattern without time components",
        ));
    };
    let lilian_u32 = validate_lilian("FORMATTED-DATE", lilian)?;
    Ok(render_iso_date(dp, lilian_u32))
}

/// Evaluates `FUNCTION FORMATTED-TIME(format_str, seconds [, offset_minutes [, system_offset_minutes]])`.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 time format pattern (`hhmmss`, `hh:mm:ss`, optional `.s..s`/`,s..s` and `Z`/`+hhmm`/`+hh:mm`).
/// * `seconds` - Seconds past midnight (`0 <= seconds < 86,400`).
/// * `offset_minutes` - Optional explicit UTC offset in minutes (`-1439..=+1439`).
/// * `system_offset_minutes` - Optional UTC conversion offset when `format_str` ends with `Z`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `format_str` is not a time-only format, `seconds` is invalid,
/// or required offset arguments are missing/out of range.
pub fn dt_formatted_time(
    format_str: &str,
    seconds: &FixedDecimal,
    offset_minutes: Option<i32>,
    system_offset_minutes: Option<i32>,
) -> Result<String> {
    let spec = parse_iso_format("FORMATTED-TIME", format_str)?;
    let IsoFormatSpec::Time(tp) = spec else {
        return Err(ec_argument_function(
            "FORMATTED-TIME",
            format_str,
            "format must be an ISO time pattern without date components",
        ));
    };
    validate_seconds_range("FORMATTED-TIME", seconds)?;
    let (_, adj_secs, eff_off) = adjust_for_timezone(
        "FORMATTED-TIME",
        tp.tz,
        2,
        seconds,
        offset_minutes,
        system_offset_minutes,
    )?;
    Ok(render_iso_time(tp, &adj_secs, eff_off))
}

/// Evaluates `FUNCTION FORMATTED-TIME` under `gcobol`/`cobol2023` whole-second `time_t` UTC `Z` shift rules.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 time format pattern.
/// * `seconds` - Seconds past midnight (`0 <= seconds < 86,400`).
/// * `offset_minutes` - Optional explicit UTC offset in minutes (`-1439..=+1439`).
/// * `system_offset_minutes` - Optional UTC conversion offset when `format_str` ends with `Z`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `format_str` is not a time-only format, `seconds` is invalid,
/// or required offset arguments are missing/out of range.
pub fn dt_formatted_time_iso2023(
    format_str: &str,
    seconds: &FixedDecimal,
    offset_minutes: Option<i32>,
    system_offset_minutes: Option<i32>,
) -> Result<String> {
    let spec = parse_iso_format("FORMATTED-TIME", format_str)?;
    let IsoFormatSpec::Time(tp) = spec else {
        return Err(ec_argument_function(
            "FORMATTED-TIME",
            format_str,
            "format must be an ISO time pattern without date components",
        ));
    };
    validate_seconds_range("FORMATTED-TIME", seconds)?;
    let eff_input = if tp.tz == IsoTzPattern::UtcZ
        && system_offset_minutes.or(offset_minutes).unwrap_or(0) != 0
    {
        seconds
            .rescale(0, RoundingMode::Truncation)
            .map_or(*seconds, |(s, _)| s)
    } else {
        *seconds
    };
    let (_, adj_secs, eff_off) = adjust_for_timezone(
        "FORMATTED-TIME",
        tp.tz,
        2,
        &eff_input,
        offset_minutes,
        system_offset_minutes,
    )?;
    Ok(render_iso_time(tp, &adj_secs, eff_off))
}

/// Evaluates `FUNCTION FORMATTED-DATETIME(format_str, lilian, seconds [, offset_minutes [, system_offset_minutes]])`.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 combined `<date>T<time>` format pattern.
/// * `lilian` - Lilian date integer in `1..=3,067,671`.
/// * `seconds` - Seconds past midnight (`0 <= seconds < 86,400`).
/// * `offset_minutes` - Optional UTC offset in minutes (`-1439..=+1439`).
/// * `system_offset_minutes` - Optional system offset when converting to `Z`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` on invalid format, date/time bounds, or rolled UTC date overflow.
pub fn dt_formatted_datetime(
    format_str: &str,
    lilian: i64,
    seconds: &FixedDecimal,
    offset_minutes: Option<i32>,
    system_offset_minutes: Option<i32>,
) -> Result<String> {
    let spec = parse_iso_format("FORMATTED-DATETIME", format_str)?;
    let IsoFormatSpec::DateTime(dp, tp) = spec else {
        return Err(ec_argument_function(
            "FORMATTED-DATETIME",
            format_str,
            "format must be a combined ISO <date>T<time> pattern",
        ));
    };
    let _ignored = validate_lilian("FORMATTED-DATETIME", lilian)?;
    validate_seconds_range("FORMATTED-DATETIME", seconds)?;
    let (adj_lilian, adj_secs, eff_off) = adjust_for_timezone(
        "FORMATTED-DATETIME",
        tp.tz,
        lilian,
        seconds,
        offset_minutes,
        system_offset_minutes,
    )?;
    let mut out = render_iso_date(dp, adj_lilian);
    out.push('T');
    out.push_str(&render_iso_time(tp, &adj_secs, eff_off));
    Ok(out)
}

/// Evaluates `FUNCTION FORMATTED-DATETIME` under `gcobol`/`cobol2023` whole-second `time_t` UTC `Z` shift rules.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 combined `<date>T<time>` format pattern.
/// * `lilian` - Lilian date integer in `1..=3,067,671`.
/// * `seconds` - Seconds past midnight (`0 <= seconds < 86,400`).
/// * `offset_minutes` - Optional UTC offset in minutes (`-1439..=+1439`).
/// * `system_offset_minutes` - Optional system offset when converting to `Z`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` on invalid format, date/time bounds, or rolled UTC date overflow.
pub fn dt_formatted_datetime_iso2023(
    format_str: &str,
    lilian: i64,
    seconds: &FixedDecimal,
    offset_minutes: Option<i32>,
    system_offset_minutes: Option<i32>,
) -> Result<String> {
    let spec = parse_iso_format("FORMATTED-DATETIME", format_str)?;
    let IsoFormatSpec::DateTime(dp, tp) = spec else {
        return Err(ec_argument_function(
            "FORMATTED-DATETIME",
            format_str,
            "format must be a combined ISO <date>T<time> pattern",
        ));
    };
    let _ignored = validate_lilian("FORMATTED-DATETIME", lilian)?;
    validate_seconds_range("FORMATTED-DATETIME", seconds)?;
    let eff_input = if tp.tz == IsoTzPattern::UtcZ
        && system_offset_minutes.or(offset_minutes).unwrap_or(0) != 0
    {
        seconds
            .rescale(0, RoundingMode::Truncation)
            .map_or(*seconds, |(s, _)| s)
    } else {
        *seconds
    };
    let (adj_lilian, adj_secs, eff_off) = adjust_for_timezone(
        "FORMATTED-DATETIME",
        tp.tz,
        lilian,
        &eff_input,
        offset_minutes,
        system_offset_minutes,
    )?;
    let mut out = render_iso_date(dp, adj_lilian);
    out.push('T');
    out.push_str(&render_iso_time(tp, &adj_secs, eff_off));
    Ok(out)
}

/// Evaluates `FUNCTION INTEGER-OF-FORMATTED-DATE(format_str, formatted_value)`.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 date or combined datetime format pattern.
/// * `formatted_value` - Formatted date or datetime string matching `format_str`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `format_str` has no date part or `formatted_value` does not conform.
pub fn dt_integer_of_formatted_date(format_str: &str, formatted_value: &str) -> Result<i64> {
    let spec = parse_iso_format("INTEGER-OF-FORMATTED-DATE", format_str)?;
    let dp = match spec {
        IsoFormatSpec::Date(d) | IsoFormatSpec::DateTime(d, _) => d,
        IsoFormatSpec::Time(_) => {
            return Err(ec_argument_function(
                "INTEGER-OF-FORMATTED-DATE",
                format_str,
                "format must include a date pattern",
            ));
        }
    };
    if check_formatted_against_spec(spec, formatted_value.as_bytes()) != 0 {
        return Err(ec_argument_function(
            "INTEGER-OF-FORMATTED-DATE",
            formatted_value,
            "value does not match ISO date/datetime format",
        ));
    }
    let date_bytes = formatted_value
        .as_bytes()
        .get(..dp.encoded_len())
        .unwrap_or(&[]);
    Ok(i64::from(parse_validated_iso_date(dp, date_bytes)))
}

/// Evaluates `FUNCTION SECONDS-FROM-FORMATTED-TIME(format_str, formatted_value)`.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 time or combined datetime format pattern.
/// * `formatted_value` - Formatted time or datetime string matching `format_str`.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `format_str` has no time part or `formatted_value` does not conform.
pub fn dt_seconds_from_formatted_time(
    format_str: &str,
    formatted_value: &str,
) -> Result<FixedDecimal> {
    let spec = parse_iso_format("SECONDS-FROM-FORMATTED-TIME", format_str)?;
    let (tp, start_idx) = match spec {
        IsoFormatSpec::Time(t) => (t, 0),
        IsoFormatSpec::DateTime(d, t) => (t, d.encoded_len() + 1),
        IsoFormatSpec::Date(_) => {
            return Err(ec_argument_function(
                "SECONDS-FROM-FORMATTED-TIME",
                format_str,
                "format must include a time pattern",
            ));
        }
    };
    if check_formatted_against_spec(spec, formatted_value.as_bytes()) != 0 {
        return Err(ec_argument_function(
            "SECONDS-FROM-FORMATTED-TIME",
            formatted_value,
            "value does not match ISO time/datetime format",
        ));
    }
    let time_bytes = formatted_value
        .as_bytes()
        .get(start_idx..start_idx + tp.encoded_len())
        .unwrap_or(&[]);
    Ok(parse_validated_iso_time_seconds(tp, time_bytes))
}

/// Evaluates `FUNCTION TEST-DATE-YYYYMMDD(candidate)`.
///
/// Returns `0` when valid, `1` for invalid year, `2` for invalid month, or `3` for invalid day.
///
/// # Arguments
///
/// * `candidate` - Integer candidate `YYYYMMDD`.
#[must_use]
pub fn dt_test_date_yyyymmdd(candidate: i64) -> u8 {
    if !(16_010_000..=99_999_999).contains(&candidate) {
        return 1;
    }
    let year = u16::try_from(candidate / 10_000).unwrap_or(0);
    let month = u8::try_from((candidate / 100) % 100).unwrap_or(0);
    if !(1..=12).contains(&month) {
        return 2;
    }
    let day = u8::try_from(candidate % 100).unwrap_or(0);
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return 3;
    }
    0
}

/// Evaluates `FUNCTION TEST-DAY-YYYYDDD(candidate)`.
///
/// Returns `0` when valid, `1` for invalid year, or `2` for invalid day-of-year.
///
/// # Arguments
///
/// * `candidate` - Integer candidate `YYYYDDD`.
#[must_use]
pub fn dt_test_day_yyyyddd(candidate: i64) -> u8 {
    if !(1_601_000..=9_999_999).contains(&candidate) {
        return 1;
    }
    let year = u16::try_from(candidate / 1_000).unwrap_or(0);
    let doy = u16::try_from(candidate % 1_000).unwrap_or(0);
    if doy < 1 || doy > days_in_year(year) {
        return 2;
    }
    0
}

/// Evaluates `FUNCTION TEST-FORMATTED-DATETIME(format_str, candidate_value)`.
///
/// Returns `0` when `candidate_value` strictly conforms to `format_str`, or the 1-based character
/// position of the first invalid character.
///
/// # Arguments
///
/// * `format_str` - ISO 2023 date, time, or combined datetime format pattern.
/// * `candidate_value` - Candidate formatted character string.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `format_str` itself is not a valid ISO format pattern.
pub fn dt_test_formatted_datetime(format_str: &str, candidate_value: &str) -> Result<usize> {
    let spec = parse_iso_format("TEST-FORMATTED-DATETIME", format_str)?;
    Ok(check_formatted_against_spec(
        spec,
        candidate_value.as_bytes(),
    ))
}

/// Evaluates `FUNCTION LOCALE-DATE(yyyymmdd_str [, locale])`.
///
/// # Arguments
///
/// * `yyyymmdd_str` - 8-character `"YYYYMMDD"` calendar date string.
/// * `locale` - Optional POSIX/ISO locale identifier (e.g. `"en_US"`, `"en_GB"`, `"de_DE"`, `"ja_JP"`).
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `yyyymmdd_str` is not a valid 8-digit calendar date in `1601..=9999`.
pub fn dt_locale_date(yyyymmdd_str: &str, locale: Option<&str>) -> Result<String> {
    let raw = yyyymmdd_str.trim();
    if raw.len() != 8 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ec_argument_function(
            "LOCALE-DATE",
            yyyymmdd_str,
            "argument must be an 8-digit YYYYMMDD string",
        ));
    }
    let num = raw.parse::<i64>().unwrap_or(0);
    if dt_test_date_yyyymmdd(num) != 0 {
        return Err(ec_argument_function(
            "LOCALE-DATE",
            yyyymmdd_str,
            "argument is not a valid calendar date",
        ));
    }
    let yyyy = raw.get(0..4).unwrap_or("");
    let mm = raw.get(4..6).unwrap_or("");
    let dd = raw.get(6..8).unwrap_or("");
    let tag = normalize_locale_tag("LOCALE-DATE", locale)?;
    Ok(match tag.as_str() {
        "en_us" => format!("{mm}/{dd}/{yyyy}"),
        "en_gb" | "fr_fr" | "es_es" => format!("{dd}/{mm}/{yyyy}"),
        "de_de" => format!("{dd}.{mm}.{yyyy}"),
        "ja_jp" => format!("{yyyy}/{mm}/{dd}"),
        _ => format!("{yyyy}-{mm}-{dd}"),
    })
}

/// Evaluates `FUNCTION LOCALE-TIME(hhmmss_str [, locale])`.
///
/// # Arguments
///
/// * `hhmmss_str` - `"HHMMSS"` (6+ digit) time string (`00..=23`, `00..=59`, `00..=60`).
/// * `locale` - Optional POSIX/ISO locale identifier.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `hhmmss_str` does not begin with a valid 6-digit `HHMMSS` prefix.
pub fn dt_locale_time(hhmmss_str: &str, locale: Option<&str>) -> Result<String> {
    let trimmed = hhmmss_str.trim_end_matches(' ');
    let Some(prefix) = trimmed.get(0..6) else {
        return Err(ec_argument_function(
            "LOCALE-TIME",
            hhmmss_str,
            "argument must contain at least 6 HHMMSS digits",
        ));
    };
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ec_argument_function(
            "LOCALE-TIME",
            hhmmss_str,
            "HHMMSS prefix must be numeric digits",
        ));
    }
    let hh = parse_2digits(prefix.as_bytes(), 0);
    let mm = parse_2digits(prefix.as_bytes(), 2);
    let ss = parse_2digits(prefix.as_bytes(), 4);
    if hh > 23 || mm > 59 || ss > 60 {
        return Err(ec_argument_function(
            "LOCALE-TIME",
            hhmmss_str,
            "HHMMSS values out of range",
        ));
    }
    let tag = normalize_locale_tag("LOCALE-TIME", locale)?;
    Ok(format_hms_for_locale(hh, mm, ss, &tag))
}

/// Evaluates `FUNCTION LOCALE-TIME-FROM-SECONDS(seconds [, locale])`.
///
/// # Arguments
///
/// * `seconds` - Seconds past midnight (`0 <= seconds < 86,400`).
/// * `locale` - Optional POSIX/ISO locale identifier.
///
/// # Errors
///
/// Returns `EC-ARGUMENT-FUNCTION` if `seconds` lies outside `[0, 86400)` or `locale` is invalid.
pub fn dt_locale_time_from_seconds(seconds: &FixedDecimal, locale: Option<&str>) -> Result<String> {
    validate_seconds_range("LOCALE-TIME-FROM-SECONDS", seconds)?;
    let whole = seconds
        .rescale(0, RoundingMode::Truncation)
        .map_or(0_i32, |(d, _)| d.to_exact_i32().unwrap_or(0));
    let hh = u8::try_from(whole / 3_600).unwrap_or(0);
    let mm = u8::try_from((whole % 3_600) / 60).unwrap_or(0);
    let ss = u8::try_from(whole % 60).unwrap_or(0);
    let tag = normalize_locale_tag("LOCALE-TIME-FROM-SECONDS", locale)?;
    Ok(format_hms_for_locale(hh, mm, ss, &tag))
}

/// Returns `true` when `year` is a Gregorian leap year.
///
/// # Arguments
///
/// * `year` - 4-digit Gregorian year.
#[must_use]
pub(super) const fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

/// Returns the number of days (`28..=31`) in `(year, month)`.
///
/// # Arguments
///
/// * `year` - 4-digit Gregorian year.
/// * `month` - 1-based month (`1..=12`).
#[must_use]
pub(super) const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 31,
    }
}

/// Returns `366` for leap years and `365` otherwise.
///
/// # Arguments
///
/// * `year` - 4-digit Gregorian year.
#[must_use]
pub(super) const fn days_in_year(year: u16) -> u16 {
    if is_leap_year(year) { 366 } else { 365 }
}

/// Computes elapsed days between `1601-01-01` and `year-01-01` (`year >= 1601`).
///
/// # Arguments
///
/// * `year` - Gregorian year `>= 1601`.
#[must_use]
pub(super) const fn days_before_year(year: u16) -> u32 {
    let y = (year - 1601) as u32;
    y * 365 + y / 4 - y / 100 + y / 400
}

/// Converts validated `(year, month, day)` in `1601..=9999` into a 1-based Lilian integer.
///
/// # Arguments
///
/// * `year` - Validated Gregorian year (`1601..=9999`).
/// * `month` - Validated month (`1..=12`).
/// * `day` - Validated day of month (`1..=31`).
#[must_use]
pub(super) const fn lilian_from_ymd(year: u16, month: u8, day: u8) -> u32 {
    /// Cumulative non-leap day offsets preceding months `1..=12`.
    const CUM_MONTH_DAYS: [u16; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let idx = (month - 1) as usize;
    let base_doy = match idx {
        0 => CUM_MONTH_DAYS[0],
        1 => CUM_MONTH_DAYS[1],
        2 => CUM_MONTH_DAYS[2],
        3 => CUM_MONTH_DAYS[3],
        4 => CUM_MONTH_DAYS[4],
        5 => CUM_MONTH_DAYS[5],
        6 => CUM_MONTH_DAYS[6],
        7 => CUM_MONTH_DAYS[7],
        8 => CUM_MONTH_DAYS[8],
        9 => CUM_MONTH_DAYS[9],
        10 => CUM_MONTH_DAYS[10],
        _ => CUM_MONTH_DAYS[11],
    };
    let leap_extra = if month > 2 && is_leap_year(year) {
        1
    } else {
        0
    };
    days_before_year(year) + (base_doy + leap_extra + (day as u16)) as u32
}

/// Decomposes a validated Lilian integer (`1..=3,067,671`) into `(year, day_of_year)`.
///
/// # Arguments
///
/// * `lilian` - Validated Lilian day number.
#[must_use]
pub(super) fn ordinal_from_lilian_u32(lilian: u32) -> (u16, u16) {
    let mut d = lilian - 1;
    let c400 = d / 146_097;
    d %= 146_097;
    let c100 = (d / 36_524).min(3);
    d -= c100 * 36_524;
    let c4 = d / 1_461;
    d %= 1_461;
    let c1 = (d / 365).min(3);
    d -= c1 * 365;
    let year_u32 = 1601 + c400 * 400 + c100 * 100 + c4 * 4 + c1;
    let year = u16::try_from(year_u32).unwrap_or(9999);
    let doy = u16::try_from(d + 1).unwrap_or(1);
    (year, doy)
}

/// Decomposes a validated Lilian integer (`1..=3,067,671`) into `(year, month, day)`.
///
/// # Arguments
///
/// * `lilian` - Validated Lilian day number.
#[must_use]
pub(super) fn ymd_from_lilian_u32(lilian: u32) -> (u16, u8, u8) {
    let (year, mut rem_doy) = ordinal_from_lilian_u32(lilian);
    let mut month = 1_u8;
    while month < 12 {
        let dim = u16::from(days_in_month(year, month));
        if rem_doy <= dim {
            break;
        }
        rem_doy -= dim;
        month += 1;
    }
    let day = u8::try_from(rem_doy).unwrap_or(1);
    (year, month, day)
}

/// Returns the ISO 8601 weekday (`1 = Monday` .. `7 = Sunday`) of a Lilian day (`1601-01-01 = Monday`).
///
/// # Arguments
///
/// * `lilian` - Validated Lilian day number.
#[must_use]
pub(super) const fn iso_weekday_of_lilian(lilian: u32) -> u8 {
    match (lilian - 1) % 7 {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 4,
        4 => 5,
        5 => 6,
        _ => 7,
    }
}

/// Returns the signed Lilian day number of Monday of ISO week 1 of `iso_year` (`1601..=10000`).
///
/// # Arguments
///
/// * `iso_year` - Gregorian/ISO week-year.
#[must_use]
pub(super) fn iso_week1_monday(iso_year: u16) -> i32 {
    let jan4 = lilian_from_ymd(iso_year, 1, 4);
    let wd = i32::from(iso_weekday_of_lilian(jan4));
    i32::try_from(jan4).unwrap_or(0) - (wd - 1)
}
