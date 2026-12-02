//! Exact-integer `hyperfine --export-json` v1 and v2 parser built on `coblang-xml-json`.

use coblang_common::{CoblangError, Result};
use coblang_xml_json::{JsonValue, parse_json_document};

use crate::domain::{ByteSize, Microseconds, SampleStats};

/// Parses a non-negative decimal or scientific-notation token into `raw * 10^frac_digits` rounded half-up.
///
/// Uses pure 128-bit integer arithmetic so IEEE-754 floating-point rounding drift and `as` casts
/// never occur.
///
/// # Arguments
///
/// * `raw` - Raw numeric token text (e.g. `"0.012345"`, `"2097152.0"`, or `"4.8e-5"`).
/// * `frac_digits` - Base-10 power shift (`6` for seconds-to-microseconds, `0` for bytes).
/// * `context` - Diagnostic context label attached to [`CoblangError::BenchmarkJsonParse`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkJsonParse`] if `raw` is empty, negative, or syntactically invalid.
pub fn parse_scaled_u64(raw: &str, frac_digits: u32, context: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(CoblangError::BenchmarkJsonParse {
            context: context.to_owned(),
            message: format!("expected non-negative decimal number, got `{raw}`"),
        });
    }

    let (mantissa_raw, exp_val) = match trimmed.split_once(['e', 'E']) {
        Some((mant, exp_str)) => {
            let Ok(parsed_exp) = exp_str.parse::<i32>() else {
                return Err(CoblangError::BenchmarkJsonParse {
                    context: context.to_owned(),
                    message: format!("invalid exponent in number `{raw}`"),
                });
            };
            (mant, parsed_exp)
        }
        None => (trimmed, 0_i32),
    };

    let mantissa = mantissa_raw.strip_prefix('+').unwrap_or(mantissa_raw);
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return Err(CoblangError::BenchmarkJsonParse {
            context: context.to_owned(),
            message: format!("missing digits in number `{raw}`"),
        });
    }

    let mut acc: u128 = 0;
    for byte in int_part.bytes().chain(frac_part.bytes()) {
        if !byte.is_ascii_digit() {
            return Err(CoblangError::BenchmarkJsonParse {
                context: context.to_owned(),
                message: format!("non-digit character in number `{raw}`"),
            });
        }
        acc = acc
            .saturating_mul(10)
            .saturating_add(u128::from(byte.saturating_sub(b'0')));
    }

    let frac_len = i32::try_from(frac_part.len()).unwrap_or(i32::MAX);
    let shift = i32::try_from(frac_digits).unwrap_or(0);
    let net_exp = shift.saturating_add(exp_val).saturating_sub(frac_len);

    if net_exp >= 0 {
        for _ in 0..net_exp {
            acc = acc.saturating_mul(10);
        }
    } else {
        let down = net_exp.unsigned_abs();
        for _ in 1..down {
            acc /= 10;
        }
        acc = acc.saturating_add(5) / 10;
    }

    Ok(u64::try_from(acc).unwrap_or(u64::MAX))
}

/// Looks up a named member inside a [`JsonValue::Object`].
///
/// # Arguments
///
/// * `value` - Candidate JSON object value.
/// * `key` - Property name to retrieve.
fn find_object_field<'a>(value: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    if let JsonValue::Object(entries) = value {
        entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    } else {
        None
    }
}

/// Extracts a required numeric field `key` from `obj` and scales it by `10^frac_digits`.
///
/// # Arguments
///
/// * `obj` - Parent [`JsonValue`] expected to be an object.
/// * `key` - Required numeric field name.
/// * `frac_digits` - Base-10 exponent shift.
/// * `context` - Diagnostic context label.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkJsonParse`] if `key` is absent, non-numeric, or negative.
fn extract_required_scaled(
    obj: &JsonValue,
    key: &str,
    frac_digits: u32,
    context: &str,
) -> Result<u64> {
    let Some(JsonValue::Number(raw)) = find_object_field(obj, key) else {
        return Err(CoblangError::BenchmarkJsonParse {
            context: context.to_owned(),
            message: format!("missing numeric field `{key}`"),
        });
    };
    parse_scaled_u64(raw, frac_digits, context)
}

/// Extracts an optional numeric field `key` from `obj` (returning `0` when absent or `null`).
///
/// # Arguments
///
/// * `obj` - Parent [`JsonValue`] expected to be an object.
/// * `key` - Optional numeric field name.
/// * `frac_digits` - Base-10 exponent shift.
/// * `context` - Diagnostic context label.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkJsonParse`] if `key` is present with a non-numeric/non-null type or negative value.
fn extract_optional_scaled(
    obj: &JsonValue,
    key: &str,
    frac_digits: u32,
    context: &str,
) -> Result<u64> {
    match find_object_field(obj, key) {
        None | Some(JsonValue::Null) => Ok(0),
        Some(JsonValue::Number(raw)) => parse_scaled_u64(raw, frac_digits, context),
        Some(
            JsonValue::Bool(_) | JsonValue::Str(_) | JsonValue::Array(_) | JsonValue::Object(_),
        ) => Err(CoblangError::BenchmarkJsonParse {
            context: context.to_owned(),
            message: format!("field `{key}` must be a number or null"),
        }),
    }
}

/// Parses a `hyperfine --export-json` payload supporting both `hyperfine 2.x` and `1.x` schemas.
///
/// # Arguments
///
/// * `context` - File path or diagnostic label for error reporting.
/// * `json_text` - Raw UTF-8 JSON document produced by `hyperfine --export-json`.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkJsonParse`] if `json_text` is invalid JSON or lacks required timing fields.
pub fn parse_hyperfine_json(context: &str, json_text: &str) -> Result<SampleStats> {
    let Ok(doc) = parse_json_document(json_text) else {
        return Err(CoblangError::BenchmarkJsonParse {
            context: context.to_owned(),
            message: String::from("malformed RFC 8259 JSON syntax"),
        });
    };

    let Some(JsonValue::Array(results)) = find_object_field(&doc, "results") else {
        return Err(CoblangError::BenchmarkJsonParse {
            context: context.to_owned(),
            message: String::from("hyperfine JSON missing `results` array"),
        });
    };

    let Some(first) = results.first() else {
        return Err(CoblangError::BenchmarkJsonParse {
            context: context.to_owned(),
            message: String::from("hyperfine JSON `results` array is empty"),
        });
    };

    if let Some(summary) = find_object_field(first, "summary") {
        let Some(wall) = find_object_field(summary, "time_wall_clock") else {
            return Err(CoblangError::BenchmarkJsonParse {
                context: context.to_owned(),
                message: String::from("hyperfine v2 JSON missing `summary.time_wall_clock`"),
            });
        };
        let median_us = extract_required_scaled(wall, "median", 6, context)?;
        let stddev_us = extract_optional_scaled(wall, "stddev", 6, context)?;
        let rss_bytes = match find_object_field(summary, "memory_peak_resident") {
            Some(mem_obj) => extract_optional_scaled(mem_obj, "median", 0, context)?,
            None => 0,
        };
        return Ok(SampleStats {
            median: Microseconds::from_raw(median_us),
            stddev: Microseconds::from_raw(stddev_us),
            peak_rss: ByteSize::from_raw(rss_bytes),
        });
    }

    let median_us = extract_required_scaled(first, "median", 6, context)?;
    let stddev_us = extract_optional_scaled(first, "stddev", 6, context)?;
    let rss_bytes = extract_optional_scaled(first, "memory_bytes", 0, context)?;
    Ok(SampleStats {
        median: Microseconds::from_raw(median_us),
        stddev: Microseconds::from_raw(stddev_us),
        peak_rss: ByteSize::from_raw(rss_bytes),
    })
}
