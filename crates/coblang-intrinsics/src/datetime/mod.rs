//! Calendar, Lilian date (`1601-01-01 = 1`), and ISO 8601 formatted date/time intrinsics (`Milestone M12`).

/// Submodule `iso8601_formatted` of `datetime`.
mod iso8601_formatted;
/// Submodule `lilian_calendar` of `datetime`.
mod lilian_calendar;

pub use self::lilian_calendar::{
    dt_combined_datetime, dt_combined_datetime_gcobol, dt_current_date, dt_date_of_integer,
    dt_date_to_yyyymmdd, dt_day_of_integer, dt_day_to_yyyyddd, dt_formatted_current_date,
    dt_formatted_date, dt_formatted_datetime, dt_formatted_datetime_iso2023, dt_formatted_time,
    dt_formatted_time_iso2023, dt_integer_of_date, dt_integer_of_day, dt_integer_of_formatted_date,
    dt_locale_date, dt_locale_time, dt_locale_time_from_seconds, dt_seconds_from_formatted_time,
    dt_seconds_past_midnight, dt_seconds_past_midnight_env, dt_test_date_yyyymmdd,
    dt_test_day_yyyyddd, dt_test_formatted_datetime, dt_when_compiled, dt_year_to_yyyy,
};

/// Minimum valid ISO COBOL Lilian integer (`1601-01-01`).
pub const MIN_LILIAN_DAY: i64 = 1;

/// Maximum valid ISO COBOL Lilian integer (`9999-12-31`).
pub const MAX_LILIAN_DAY: i64 = 3_067_671;

/// Number of seconds in a standard 24-hour calendar day (`86,400`).
const SECONDS_PER_DAY: i64 = 86_400;

/// Maximum valid UTC offset magnitude in minutes (`23 * 60 + 59 = 1439`).
const MAX_UTC_OFFSET_MINUTES: i32 = 1_439;

/// Default sliding-century window offset for `YEAR-TO-YYYY`, `DATE-TO-YYYYMMDD`, and `DAY-TO-YYYYDDD`.
const DEFAULT_CENTURY_WINDOW: i64 = 50;

/// UTC offset state carried by [`ClockSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UtcOffsetSpec {
    /// Local offset unknown (`"00000"` in `CURRENT-DATE` positions `17..=21`).
    Unknown,
    /// Signed offset from UTC in minutes (`-1439..=+1439`).
    Minutes(i16),
}

/// Deterministic wall-clock snapshot used by `CURRENT-DATE`, `WHEN-COMPILED`,
/// `SECONDS-PAST-MIDNIGHT`, and `FORMATTED-CURRENT-DATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClockSnapshot {
    /// Gregorian year (`1601..=9999`).
    pub year: u16,
    /// Calendar month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=31`).
    pub day: u8,
    /// Hour of day (`0..=23`).
    pub hour: u8,
    /// Minute of hour (`0..=59`).
    pub minute: u8,
    /// Second of minute (`0..=60`).
    pub second: u8,
    /// Subsecond nanoseconds (`0..=999_999_999`).
    pub nanosecond: u32,
    /// UTC offset metadata.
    pub offset: UtcOffsetSpec,
}

/// Separator style of an ISO 8601 date or time format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum IsoDelimiterStyle {
    /// Basic compact format without `-` or `:` separators.
    Basic,
    /// Extended format with `-` and `:` separators.
    Extended,
}

/// Supported ISO/IEC 1989:2023 date format patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum IsoDatePattern {
    /// `"YYYYMMDD"`
    BasicCalendar,
    /// `"YYYY-MM-DD"`
    ExtendedCalendar,
    /// `"YYYYDDD"`
    BasicOrdinal,
    /// `"YYYY-DDD"`
    ExtendedOrdinal,
    /// `"YYYYWwwD"`
    BasicWeek,
    /// `"YYYY-Www-D"`
    ExtendedWeek,
}

/// Timezone suffix mode in an ISO 8601 time format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum IsoTzPattern {
    /// Local / unzoned time without suffix.
    Local,
    /// Literal `'Z'` UTC designator.
    UtcZ,
    /// Signed offset `"+hhmm"` (basic) or `"+hh:mm"` (extended).
    SignedOffset,
}

/// Parsed ISO/IEC 1989:2023 time format specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct IsoTimePattern {
    /// Basic (`"hhmmss"`) vs extended (`"hh:mm:ss"`).
    style: IsoDelimiterStyle,
    /// Optional `(decimal_sep, fractional_digit_count)` where count is `1..=9`.
    fraction: Option<(u8, u8)>,
    /// Timezone suffix mode.
    tz: IsoTzPattern,
}

/// Parsed ISO/IEC 1989:2023 date, time, or combined datetime format pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum IsoFormatSpec {
    /// Date-only format.
    Date(IsoDatePattern),
    /// Time-only format.
    Time(IsoTimePattern),
    /// Combined `<date>T<time>` format with matching delimiter style.
    DateTime(IsoDatePattern, IsoTimePattern),
}
