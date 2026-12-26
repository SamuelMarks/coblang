//! Cohesive `locale_and_charset` submodule for `m12_abi`.

use super::dispatch_math_dt_str::{
    bytes_arg_at, bytes_frame_i64_at, bytes_frame_usize_at, bytes_ok_or, dec_arg_at,
    decimal_to_i64, eval_char_intrinsic, eval_content_of_intrinsic, eval_display_of_intrinsic,
    eval_national_of_intrinsic, eval_substitute_intrinsic, eval_trim_intrinsic, str_ok_or,
    try_eval_codec_or_compare_bytes_intrinsic,
};
use super::frame_stack::{lock_m12, pin_arena_bytes, with_m12_tls};
use super::{
    BytesArgTag, M12BytesEvalResult, M12EvalFrame, MAX_CSTR_SCAN_LEN, NationalCharsetMode,
    StagedM12Arg,
};
use coblang_common::Result;
use coblang_decimal::charset::{Codepage, UnmappedCharPolicy};
use coblang_decimal::{FixedDecimal, RoundingMode};
use coblang_intrinsics::IntrinsicId;
use coblang_intrinsics::datetime::{
    ClockSnapshot, dt_current_date, dt_formatted_current_date, dt_formatted_date,
    dt_formatted_datetime, dt_formatted_datetime_iso2023, dt_formatted_time,
    dt_formatted_time_iso2023, dt_locale_date, dt_locale_time, dt_locale_time_from_seconds,
    dt_when_compiled,
};
use coblang_intrinsics::math::math_format_decimal_f128;
use coblang_intrinsics::meta_unicode::{
    ExceptionReflectionState, ModuleNameSelector, ModuleReflectionInfo, NationalByteOrder,
    UnicodeSlice, meta_char_national, meta_currency_symbol, meta_display_of, meta_exception_file,
    meta_exception_file_n, meta_exception_location, meta_exception_location_n,
    meta_exception_statement, meta_exception_statement_trimmed, meta_exception_status,
    meta_exception_status_trimmed, meta_module_caller_id, meta_module_date,
    meta_module_formatted_date, meta_module_id, meta_module_name_selected, meta_module_path,
    meta_module_source, meta_module_time, meta_national_of, meta_usubstr, meta_uuid4,
};
use coblang_intrinsics::stats::{AlphaSeriesArg, NumericSeriesArg};
use coblang_intrinsics::strings::{
    ConvertFormat, ConvertSpec, CurrencyCasePolicy, TrimDirection, str_bit_of, str_concatenate,
    str_convert, str_hex_of, str_hex_to_char, str_lower_case, str_reverse, str_trim,
    str_upper_case,
};
use coblang_pic::DecimalPointKind;
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_rt_core::with_global_runtime;

/// Dispatches date/time and locale-formatted byte-returning intrinsics when `id` matches.
///
/// # Arguments
///
/// * `id` - Resolved [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
pub(super) fn try_eval_datetime_bytes_intrinsic(
    id: IntrinsicId,
    frame: &M12EvalFrame,
) -> Option<M12BytesEvalResult<Vec<u8>>> {
    let bytes_at = |idx: usize| -> &[u8] { bytes_arg_at(frame, idx) };
    let dec_at = |idx: usize| -> FixedDecimal { dec_arg_at(frame, idx) };
    let out = match id {
        IntrinsicId::CurrentDate => {
            let env_ov = lookup_current_date_override();
            bytes_ok_or(
                dt_current_date(ClockSnapshot::now_system_utc(), env_ov.as_deref())
                    .map(|a| a.to_vec()),
                &[b' '; 21],
            )
        }
        IntrinsicId::WhenCompiled => {
            let clk = lock_m12().compile_clock;
            bytes_ok_or(dt_when_compiled(clk).map(|a| a.to_vec()), &[b' '; 21])
        }
        IntrinsicId::FormattedCurrentDate => {
            let fmt = String::from_utf8_lossy(bytes_at(0));
            let env_ov = lookup_current_date_override();
            str_ok_or(
                dt_formatted_current_date(&fmt, ClockSnapshot::now_system_utc(), env_ov.as_deref()),
                b" ",
            )
        }
        IntrinsicId::FormattedDate => {
            let fmt = String::from_utf8_lossy(bytes_at(0));
            bytes_frame_i64_at(frame, 1).and_then(|d| str_ok_or(dt_formatted_date(&fmt, d), b" "))
        }
        IntrinsicId::FormattedTime => (|| {
            let fmt = String::from_utf8_lossy(bytes_at(0));
            let secs = dec_at(1);
            let (mut off_m, mut sys_m) = extract_time_offsets(frame, 2)?;
            let ft = fmt.trim_end_matches(' ');
            if off_m.is_none() && (ft.ends_with("+hhmm") || ft.ends_with("+hh:mm")) {
                off_m = sys_m.take().or(Some(0));
            }
            let res = if frame.iso2023_mode {
                dt_formatted_time_iso2023(&fmt, &secs, off_m, sys_m)
            } else {
                dt_formatted_time(&fmt, &secs, off_m, sys_m)
            };
            str_ok_or(res, b" ")
        })(),
        IntrinsicId::FormattedDatetime => (|| {
            let fmt = String::from_utf8_lossy(bytes_at(0));
            let lil = bytes_frame_i64_at(frame, 1)?;
            let secs = dec_at(2);
            let (mut off_m, mut sys_m) = extract_time_offsets(frame, 3)?;
            let ft = fmt.trim_end_matches(' ');
            if off_m.is_none() && (ft.ends_with("+hhmm") || ft.ends_with("+hh:mm")) {
                off_m = sys_m.take().or(Some(0));
            }
            let res = if frame.iso2023_mode {
                dt_formatted_datetime_iso2023(&fmt, lil, &secs, off_m, sys_m)
            } else {
                dt_formatted_datetime(&fmt, lil, &secs, off_m, sys_m)
            };
            str_ok_or(res, b" ")
        })(),
        IntrinsicId::LocaleDate => {
            let ymd = String::from_utf8_lossy(bytes_at(0));
            let loc_opt = if frame.args.len() >= 2 {
                Some(String::from_utf8_lossy(bytes_at(1)).into_owned())
            } else {
                resolve_active_locale("COBLANG_LOCALE_LC_TIME")
            };
            str_ok_or(dt_locale_date(&ymd, loc_opt.as_deref()), b" ")
        }
        IntrinsicId::LocaleTime => {
            let hms = String::from_utf8_lossy(bytes_at(0));
            let loc_opt = if frame.args.len() >= 2 {
                Some(String::from_utf8_lossy(bytes_at(1)).into_owned())
            } else {
                resolve_active_locale("COBLANG_LOCALE_LC_TIME")
            };
            str_ok_or(dt_locale_time(&hms, loc_opt.as_deref()), b" ")
        }
        IntrinsicId::LocaleTimeFromSeconds => {
            let loc_opt = if frame.args.len() >= 2 {
                Some(String::from_utf8_lossy(bytes_at(1)).into_owned())
            } else {
                resolve_active_locale("COBLANG_LOCALE_LC_TIME")
            };
            str_ok_or(
                dt_locale_time_from_seconds(&dec_at(0), loc_opt.as_deref()),
                b" ",
            )
        }
        _ => return None,
    };
    Some(out)
}

/// Evaluates an alphanumeric/national [`M12EvalFrame`] into `Vec<u8>` (or `Err((ExceptionCode, fallback_bytes))`).
///
/// # Arguments
///
/// * `frame` - Completed [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode, fallback_bytes))` if argument validation or a downstream intrinsic fails.
pub(super) fn evaluate_bytes_frame(frame: &M12EvalFrame) -> M12BytesEvalResult<Vec<u8>> {
    if frame.abi_code < 0 {
        let ch = match (frame.abi_code, frame.dec_point) {
            (-2 | -4, DecimalPointKind::Period) | (-3 | -5, DecimalPointKind::Comma) => b'.',
            _ => b',',
        };
        return Ok(vec![ch]);
    }

    let Some(id) = u16::try_from(frame.abi_code)
        .ok()
        .and_then(|c| IntrinsicId::from_abi_code(c).ok())
    else {
        return Ok(vec![b' ']);
    };

    if let Some(res) = try_eval_codec_or_compare_bytes_intrinsic(id, frame) {
        return res;
    }
    if let Some(res) = try_eval_datetime_bytes_intrinsic(id, frame) {
        return res;
    }

    let bytes_at = |idx: usize| -> &[u8] { bytes_arg_at(frame, idx) };
    match id {
        IntrinsicId::ContentOf => eval_content_of_intrinsic(frame),
        IntrinsicId::Char => eval_char_intrinsic(frame),
        IntrinsicId::CharNational => bytes_ok_or(
            meta_char_national(bytes_frame_i64_at(frame, 0)?, NationalByteOrder::BigEndian),
            &[0, b' '],
        ),
        IntrinsicId::DisplayOf => eval_display_of_intrinsic(frame),
        IntrinsicId::NationalOf => eval_national_of_intrinsic(frame),
        IntrinsicId::Concatenate => {
            let pieces: Vec<&[u8]> = frame
                .args
                .iter()
                .filter_map(|a| match a {
                    StagedM12Arg::Bytes(b, _) => Some(b.as_slice()),
                    _ => None,
                })
                .collect();
            Ok(str_concatenate(&pieces))
        }
        IntrinsicId::Reverse => {
            if matches!(
                frame.args.first(),
                Some(StagedM12Arg::Bytes(_, BytesArgTag::NationalUtf16))
            ) {
                let b = bytes_at(0);
                let mut out = Vec::with_capacity(b.len());
                for chunk in b.as_chunks::<2>().0.iter().rev() {
                    out.extend_from_slice(chunk);
                }
                Ok(out)
            } else {
                Ok(str_reverse(bytes_at(0)))
            }
        }
        IntrinsicId::UpperCase => Ok(str_upper_case(bytes_at(0))),
        IntrinsicId::LowerCase => Ok(str_lower_case(bytes_at(0))),
        IntrinsicId::Trim => eval_trim_intrinsic(frame),
        IntrinsicId::Substitute | IntrinsicId::SubstituteCase => {
            eval_substitute_intrinsic(id, frame)
        }
        IntrinsicId::Usubstr => {
            let start = bytes_frame_usize_at(frame, 1)?;
            let count = bytes_frame_usize_at(frame, 2)?;
            bytes_ok_or(meta_usubstr(unicode_arg_at(frame, 0), start, count), &[])
        }
        IntrinsicId::CurrencySymbol => str_ok_or(meta_currency_symbol(&frame.currency_sign), b"$"),
        IntrinsicId::ModuleCallerId
        | IntrinsicId::ModuleDate
        | IntrinsicId::ModuleFormattedDate
        | IntrinsicId::ModuleId
        | IntrinsicId::ModulePath
        | IntrinsicId::ModuleSource
        | IntrinsicId::ModuleTime => Ok(eval_module_reflection(id, frame)),
        IntrinsicId::ExceptionFile
        | IntrinsicId::ExceptionFileN
        | IntrinsicId::ExceptionLocation
        | IntrinsicId::ExceptionLocationN
        | IntrinsicId::ExceptionStatement
        | IntrinsicId::ExceptionStatus => Ok(eval_exception_reflection(id, frame)),
        IntrinsicId::Uuid4 => {
            let mut st = lock_m12();
            Ok(meta_uuid4(&mut st.uuid_gen).to_vec())
        }
        _ => Ok(vec![b' ']),
    }
}

/// Resolves the active COBOL locale for `category_key` set via `SET LOCALE`, falling back to `COBLANG_LOCALE_ALL`.
///
/// # Arguments
///
/// * `category_key` - Category-specific internal environment key (`COBLANG_LOCALE_LC_*`).
#[must_use]
pub(super) fn resolve_active_locale(category_key: &str) -> Option<String> {
    with_global_runtime(|rt| {
        rt.lookup_env(category_key)
            .or_else(|| rt.lookup_env("COBLANG_LOCALE_ALL"))
    })
}

/// Builds `UnicodeSlice` for argument `idx` of `frame`.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `idx` - Argument index.
#[must_use]
pub(super) fn unicode_arg_at(frame: &M12EvalFrame, idx: usize) -> UnicodeSlice<'_> {
    match frame.args.get(idx) {
        Some(StagedM12Arg::Bytes(b, BytesArgTag::NationalUtf16)) => UnicodeSlice::Utf16Be(b),
        Some(StagedM12Arg::Bytes(b, BytesArgTag::Utf8FixedChars(mc))) => {
            UnicodeSlice::Utf8(coblang_pic::utf8_active_prefix(b.as_slice(), *mc))
        }
        Some(StagedM12Arg::Bytes(b, _)) => UnicodeSlice::Utf8(b),
        _ => UnicodeSlice::Utf8(&[]),
    }
}

/// Trims UTF-16BE code units on `USAGE NATIONAL` strings for `FUNCTION TRIM`.
///
/// # Arguments
///
/// * `bytes` - UTF-16BE byte slice.
/// * `dir` - Leading, trailing, or both-sides trim direction.
/// * `pad_arg` - Optional 2-byte UTF-16BE pad character argument.
#[must_use]
pub(super) fn trim_national_utf16(
    bytes: &[u8],
    dir: TrimDirection,
    pad_arg: Option<&StagedM12Arg>,
) -> Vec<u8> {
    let pad_unit: [u8; 2] = match pad_arg {
        Some(StagedM12Arg::Bytes(p, _)) if p.len() >= 2 => [
            p.first().copied().unwrap_or(0),
            p.get(1).copied().unwrap_or(b' '),
        ],
        _ => [0x00, 0x20],
    };
    let units = bytes.as_chunks::<2>().0;
    let start = match dir {
        TrimDirection::Both | TrimDirection::Leading => {
            units.iter().take_while(|&&u| u == pad_unit).count()
        }
        TrimDirection::Trailing => 0,
    };
    let tail = units.get(start..).unwrap_or(&[]);
    let kept = match dir {
        TrimDirection::Both | TrimDirection::Trailing => {
            let trailing = tail.iter().rev().take_while(|&&u| u == pad_unit).count();
            tail.get(..tail.len().saturating_sub(trailing))
                .unwrap_or(&[])
        }
        TrimDirection::Leading => tail,
    };
    let mut out = Vec::with_capacity(kept.len() * 2);
    for u in kept {
        out.extend_from_slice(u);
    }
    out
}

/// Extracts `(explicit_offset_minutes, system_offset_minutes)` from `frame.args[start_idx..]`.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `start_idx` - First optional offset argument index (`2` for `FORMATTED-TIME`, `3` for `FORMATTED-DATETIME`).
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn extract_time_offsets(
    frame: &M12EvalFrame,
    start_idx: usize,
) -> M12BytesEvalResult<(Option<i32>, Option<i32>)> {
    let mut off_m = None;
    let mut sys_m = None;
    for arg in frame.args.iter().skip(start_idx) {
        match arg {
            StagedM12Arg::Keyword(k) if k == "SYSTEM-OFFSET" => {
                sys_m = Some(0);
            }
            StagedM12Arg::Decimal(d) => {
                let v = decimal_to_i64(d)
                    .ok()
                    .and_then(|x| i32::try_from(x).ok())
                    .ok_or_else(|| (ExceptionCode::EcArgumentFunction, vec![b' ']))?;
                off_m = Some(v);
            }
            _ => {}
        }
    }
    Ok((off_m, sys_m))
}

/// Extracts optional currency string and `ANYCASE` policy for `NUMVAL-C` / `TEST-NUMVAL-C`.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
#[must_use]
pub(super) fn extract_numval_c_options(
    frame: &M12EvalFrame,
) -> (Option<Vec<u8>>, CurrencyCasePolicy) {
    let mut curr_bytes: Option<Vec<u8>> = Some(frame.currency_sign.as_bytes().to_vec());
    let mut pol = CurrencyCasePolicy::ExactCase;
    for arg in frame.args.iter().skip(1) {
        match arg {
            StagedM12Arg::Keyword(k) if k == "ANYCASE" => pol = CurrencyCasePolicy::AnyCase,
            StagedM12Arg::Bytes(b, _) => {
                let trimmed = str_trim(b, TrimDirection::Both, Some(b' '));
                curr_bytes = Some(if trimmed.is_empty() {
                    b.clone()
                } else {
                    trimmed
                });
            }
            _ => {}
        }
    }
    (curr_bytes, pol)
}

/// Builds a 256-entry ordinal-to-byte table from `frame.collating_ranks` when custom collation is active.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
#[must_use]
pub(super) fn build_collation_bytes(frame: &M12EvalFrame) -> Option<[u8; 256]> {
    frame
        .collating_ranks
        .as_ref()
        .map(|ranks| rank_table_to_char_order(ranks))
}

/// Inverts a 256-byte `byte -> rank` table into `ordinal_0_based -> byte` expected by `CollatingTable::Custom`.
///
/// # Arguments
///
/// * `ranks` - 256-entry byte-to-rank weight slice.
#[must_use]
pub(super) fn rank_table_to_char_order(ranks: &[u8]) -> [u8; 256] {
    let mut pairs: Vec<(u8, u8)> = ranks
        .iter()
        .enumerate()
        .map(|(byte_idx, &rk)| (rk, u8::try_from(byte_idx).unwrap_or(0)))
        .collect();
    pairs.sort_by_key(|&(rk, b)| (rk, b));
    let mut out = [0_u8; 256];
    for (dst, (_, byte_val)) in out.iter_mut().zip(pairs) {
        *dst = byte_val;
    }
    out
}

/// Collects [`NumericSeriesArg`] slices starting at `start_idx` in `args`.
///
/// # Arguments
///
/// * `args` - Staged frame arguments.
/// * `start_idx` - Starting index (`0` for `MAX`/`SUM`, `1` for `PRESENT-VALUE`).
#[must_use]
pub(super) fn collect_numeric_series(
    args: &[StagedM12Arg],
    start_idx: usize,
) -> Vec<NumericSeriesArg<'_>> {
    args.iter()
        .skip(start_idx)
        .filter_map(|a| match a {
            StagedM12Arg::Decimal(d) => Some(NumericSeriesArg::Scalar(*d)),
            StagedM12Arg::NumericSlice(s) => Some(NumericSeriesArg::TableAll(s.as_slice())),
            _ => None,
        })
        .collect()
}

/// Returns `true` when `args` starts with an alphanumeric/national scalar or `ALL` slice.
///
/// # Arguments
///
/// * `args` - Staged frame arguments.
#[must_use]
pub(super) const fn is_alpha_series_frame(args: &[StagedM12Arg]) -> bool {
    matches!(
        args.first(),
        Some(StagedM12Arg::Bytes(..) | StagedM12Arg::BytesSlice(_))
    )
}

/// Collects [`AlphaSeriesArg`] slices from `args`.
///
/// # Arguments
///
/// * `args` - Staged frame arguments.
#[must_use]
pub(super) fn collect_alpha_series(args: &[StagedM12Arg]) -> Vec<AlphaSeriesArg<'_>> {
    // Note: `BytesSlice` stores `Vec<Vec<u8>>`; expand each element as scalar in exact table order.
    let mut out = Vec::new();
    for a in args {
        match a {
            StagedM12Arg::Bytes(b, _) => out.push(AlphaSeriesArg::Scalar(b.as_slice())),
            StagedM12Arg::BytesSlice(rows) => {
                for r in rows {
                    out.push(AlphaSeriesArg::Scalar(r.as_slice()));
                }
            }
            _ => {}
        }
    }
    out
}

/// Maps alphanumeric series arguments through `collating_ranks` (when active) so `ORD-MIN` / `ORD-MAX`
/// compare collated character weights (space-padded with `ranks[b' ']`).
///
/// # Arguments
///
/// * `args` - Staged frame arguments.
/// * `collating_ranks` - Optional 256-entry byte-to-rank weight table.
#[must_use]
pub(super) fn collect_collated_alpha_vecs(
    args: &[StagedM12Arg],
    collating_ranks: Option<&[u8; 256]>,
) -> Vec<Vec<u8>> {
    let mut slices: Vec<&[u8]> = Vec::new();
    for a in args {
        match a {
            StagedM12Arg::Bytes(b, _) => slices.push(b.as_slice()),
            StagedM12Arg::BytesSlice(rows) => {
                for r in rows {
                    slices.push(r.as_slice());
                }
            }
            _ => {}
        }
    }
    let max_len = slices.iter().map(|s| s.len()).max().unwrap_or(0);
    let mut out = Vec::with_capacity(slices.len());
    for s in slices {
        let mapped = collating_ranks.map_or_else(
            || s.to_vec(),
            |ranks| {
                let sp_rk = ranks.get(usize::from(b' ')).copied().unwrap_or(b' ');
                let mut v = Vec::with_capacity(max_len);
                for &b in s {
                    v.push(ranks.get(usize::from(b)).copied().unwrap_or(b));
                }
                while v.len() < max_len {
                    v.push(sp_rk);
                }
                v
            },
        );
        out.push(mapped);
    }
    out
}

/// Looks up `COB_CURRENT_DATE` or `GCOBOL_CURRENT_DATE` in the active runtime environment.
#[must_use]
pub(super) fn lookup_current_date_override() -> Option<String> {
    with_global_runtime(|rt| {
        rt.lookup_env("COB_CURRENT_DATE")
            .or_else(|| rt.lookup_env("GCOBOL_CURRENT_DATE"))
    })
}

/// Transcodes UTF-16BE code units to single-byte IBM-1140 EBCDIC (`Codepage::Cp1140`).
///
/// # Arguments
///
/// * `utf16be` - Raw UTF-16BE byte slice.
#[must_use]
pub(super) fn utf16be_to_ibm1140(utf16be: &[u8]) -> Vec<u8> {
    meta_display_of(
        utf16be,
        NationalByteOrder::BigEndian,
        Codepage::Cp1140,
        UnmappedCharPolicy::Substitute('?'),
    )
    .unwrap_or_default()
}

/// Evaluates ISO/IEC 1989:2023 / `gcobol` `FUNCTION CONVERT` across 3-arg and 4-arg (`ANY`) forms.
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
///
/// # Errors
///
/// Returns `Err((ExceptionCode::EcArgumentFunction, Vec::new()))` on invalid conversion input or alphabet specs.
pub(super) fn eval_convert_intrinsic(
    frame: &M12EvalFrame,
) -> core::result::Result<Vec<u8>, (ExceptionCode, Vec<u8>)> {
    let raw_in = bytes_arg_at(frame, 0);
    let in_is_nat = matches!(
        frame.args.first(),
        Some(StagedM12Arg::Bytes(_, BytesArgTag::NationalUtf16))
    );
    let kw_pair = match (frame.args.get(1), frame.args.get(2), frame.args.get(3)) {
        (
            Some(StagedM12Arg::Keyword(k1)),
            Some(StagedM12Arg::Keyword(k2)),
            Some(StagedM12Arg::Keyword(k3)),
        ) if k1 == "ANY" => Some((k2.as_str(), k3.as_str())),
        (Some(StagedM12Arg::Keyword(k1)), Some(StagedM12Arg::Keyword(k2)), None) => {
            Some((k1.as_str(), k2.as_str()))
        }
        _ => None,
    };

    if let Some((src_k, dst_k)) = kw_pair {
        return eval_convert_keyword_pair(frame, raw_in, in_is_nat, src_k, dst_k);
    }

    bytes_ok_or(
        str_convert(
            raw_in,
            ConvertSpec::Alphabet {
                from_chars: bytes_arg_at(frame, 1),
                to_chars: bytes_arg_at(frame, 2),
            },
        ),
        &[],
    )
}

/// Evaluates keyword-mode `FUNCTION CONVERT` (`HEX`, `BIT`/`BYTE`, `NAT`/`NATIONAL`, `ANUM`, `BASE64`).
///
/// # Arguments
///
/// * `frame` - Active [`M12EvalFrame`].
/// * `raw_in` - Raw input slice.
/// * `in_is_nat` - Whether `raw_in` is UTF-16BE `NATIONAL`.
/// * `src_k` - Canonical source format keyword.
/// * `dst_k` - Canonical target format keyword.
///
/// # Errors
///
/// Returns `Err((ExceptionCode::EcArgumentFunction, Vec::new()))` if `raw_in` violates the `src_k`/`dst_k` format.
pub(super) fn eval_convert_keyword_pair(
    frame: &M12EvalFrame,
    raw_in: &[u8],
    in_is_nat: bool,
    src_k: &str,
    dst_k: &str,
) -> core::result::Result<Vec<u8>, (ExceptionCode, Vec<u8>)> {
    let ascii_text = if in_is_nat {
        let mut s = Vec::with_capacity(raw_in.len() / 2);
        for &[hi, lo] in raw_in.as_chunks::<2>().0 {
            s.push(u8::try_from(u16::from_be_bytes([hi, lo])).unwrap_or(b'?'));
        }
        s
    } else {
        raw_in.to_vec()
    };

    if matches!(src_k, "HEX" | "HEXADECIMAL") && matches!(dst_k, "BYTE" | "BIT") {
        let decoded = str_hex_to_char(&ascii_text)
            .map_err(|_err| (ExceptionCode::EcArgumentFunction, Vec::new()))?;
        return Ok(str_bit_of(&decoded));
    }

    if matches!(dst_k, "HEX" | "HEXADECIMAL") {
        if matches!(src_k, "NAT" | "NATIONAL") {
            let u16be = if in_is_nat {
                raw_in.to_vec()
            } else {
                meta_national_of(
                    &ascii_text,
                    Codepage::Iso8859_1,
                    NationalByteOrder::BigEndian,
                    UnmappedCharPolicy::Substitute('?'),
                )
                .unwrap_or_default()
            };
            let nat_bytes = if frame.nat_charset == NationalCharsetMode::Ibm1140Ebcdic {
                utf16be_to_ibm1140(&u16be)
            } else {
                u16be
            };
            return Ok(str_hex_of(&nat_bytes));
        }
        if matches!(src_k, "ANUM" | "ALPHANUMERIC") {
            return Ok(str_hex_of(&ascii_text));
        }
    }

    if matches!(dst_k, "NAT" | "NATIONAL") {
        return bytes_ok_or(
            meta_national_of(
                &ascii_text,
                Codepage::Iso8859_1,
                NationalByteOrder::BigEndian,
                UnmappedCharPolicy::Substitute('?'),
            ),
            &[0, b' '],
        );
    }

    if matches!(src_k, "NAT" | "NATIONAL") && matches!(dst_k, "ANUM" | "ALPHANUMERIC") {
        return Ok(ascii_text);
    }

    let map_fmt = |s: &str| match s {
        "HEX" | "HEXADECIMAL" => ConvertFormat::HexUpper,
        "BIT" | "BYTE" => ConvertFormat::BitString,
        "BASE64" => ConvertFormat::Base64,
        _ => ConvertFormat::Alphanumeric,
    };
    bytes_ok_or(
        str_convert(
            &ascii_text,
            ConvertSpec::Format {
                source: map_fmt(src_k),
                target: map_fmt(dst_k),
            },
        ),
        &[],
    )
}

/// Computes the effective [`ClockSnapshot`] honoring `COB_CURRENT_DATE` / `GCOBOL_CURRENT_DATE` when set.
///
/// # Errors
///
/// Returns an error if `COB_CURRENT_DATE` / `GCOBOL_CURRENT_DATE` contains a malformed timestamp override.
pub(super) fn effective_runtime_clock() -> Result<ClockSnapshot> {
    let env_ov = lookup_current_date_override();
    let raw_21 = dt_current_date(ClockSnapshot::now_system_utc(), env_ov.as_deref())?;
    let s = core::str::from_utf8(&raw_21).unwrap_or("2026010100000000+0000");
    let parse_u = |lo: usize, hi: usize| -> u32 {
        s.get(lo..hi)
            .and_then(|sub| sub.parse::<u32>().ok())
            .unwrap_or(0)
    };
    Ok(ClockSnapshot {
        year: u16::try_from(parse_u(0, 4)).unwrap_or(2026),
        month: u8::try_from(parse_u(4, 6)).unwrap_or(1),
        day: u8::try_from(parse_u(6, 8)).unwrap_or(1),
        hour: u8::try_from(parse_u(8, 10)).unwrap_or(0),
        minute: u8::try_from(parse_u(10, 12)).unwrap_or(0),
        second: u8::try_from(parse_u(12, 14)).unwrap_or(0),
        nanosecond: parse_u(14, 16) * 10_000_000,
        offset: coblang_intrinsics::datetime::UtcOffsetSpec::Minutes(0),
    })
}

/// Resolves `FUNCTION MODULE-PATH` from `arg0` and optional `cwd` when `std::env::current_exe()` is unavailable.
///
/// # Arguments
///
/// * `arg0` - Optional first CLI argument (`argv[0]`).
/// * `cwd` - Optional current working directory fallback (`"/"` when `None`).
#[doc(hidden)]
#[must_use]
pub fn resolve_module_path_from_arg0_with_cwd(
    arg0: Option<&str>,
    cwd: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let raw = arg0?;
    if raw.is_empty() {
        return None;
    }
    let p = std::path::Path::new(raw);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        let base = cwd.unwrap_or_else(|| std::path::Path::new("/"));
        Some(base.join(p))
    }
}

/// Resolves `FUNCTION MODULE-PATH` from active runtime `args()[0]` and [`crate::rt_pal::rt_current_dir`].
#[doc(hidden)]
#[must_use]
pub fn resolve_module_path_from_runtime_arg0() -> Option<std::path::PathBuf> {
    let arg0 = with_global_runtime(|rt| rt.args().first().cloned());
    let cwd = crate::rt_pal::rt_current_dir().ok();
    resolve_module_path_from_arg0_with_cwd(arg0.as_deref(), cwd.as_deref())
}

/// Evaluates `MODULE-*` reflection intrinsics from per-thread `module_stack` and `compile_clock`.
///
/// # Arguments
///
/// * `id` - `MODULE-*` [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
#[must_use]
pub(super) fn eval_module_reflection(id: IntrinsicId, frame: &M12EvalFrame) -> Vec<u8> {
    if id == IntrinsicId::ModuleId
        && let Some(StagedM12Arg::Keyword(kw)) = frame.args.first()
    {
        let selector = match kw.as_str() {
            "NESTED" => ModuleNameSelector::Nested,
            "ACTIVATING" => ModuleNameSelector::Activating,
            "TOP-LEVEL" => ModuleNameSelector::TopLevel,
            "STACK" => ModuleNameSelector::Stack,
            _ => ModuleNameSelector::Current,
        };
        return with_m12_tls(|tls| {
            let pairs: Vec<(&str, &str)> = tls
                .module_stack
                .iter()
                .map(|e| (e.module_id.as_str(), e.root_module_id.as_str()))
                .collect();
            meta_module_name_selected(selector, &pairs).into_bytes()
        });
    }

    let clk = lock_m12().compile_clock;
    let (cur_id, caller_id, src_file) = with_m12_tls(|tls| {
        let len = tls.module_stack.len();
        let cur = tls
            .module_stack
            .last()
            .map_or_else(String::new, |m| m.module_id.clone());
        let caller = len
            .checked_sub(2)
            .and_then(|i| tls.module_stack.get(i))
            .map_or_else(String::new, |m| m.module_id.clone());
        let src = tls
            .module_stack
            .last()
            .map_or_else(String::new, |m| m.source_file.clone());
        (cur, caller, src)
    });
    let ts21 = dt_when_compiled(clk).unwrap_or(*b"2026010100000000+0000");
    let [d0, d1, d2, d3, d4, d5, d6, d7, t0, t1, t2, t3, t4, t5, ..] = ts21;
    let date8 = [d0, d1, d2, d3, d4, d5, d6, d7];
    let time6 = [t0, t1, t2, t3, t4, t5];
    let fmt_compile =
        dt_formatted_current_date("YYYY-MM-DDThh:mm:ss+hh:mm", clk, None).unwrap_or_default();
    let exe_path = std::env::current_exe()
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(resolve_module_path_from_runtime_arg0)
        .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
    let info = ModuleReflectionInfo {
        module_id: cur_id,
        caller_id,
        compile_date_yyyymmdd: date8,
        compile_time_hhmmss: time6,
        formatted_compile_date: fmt_compile,
        module_path: exe_path,
        module_source: src_file,
    };
    match id {
        IntrinsicId::ModuleCallerId => meta_module_caller_id(&info).into_bytes(),
        IntrinsicId::ModuleDate => meta_module_date(&info).to_vec(),
        IntrinsicId::ModuleFormattedDate => meta_module_formatted_date(&info).into_bytes(),
        IntrinsicId::ModuleId => meta_module_id(&info).into_bytes(),
        IntrinsicId::ModulePath => meta_module_path(&info).into_bytes(),
        IntrinsicId::ModuleSource => meta_module_source(&info).into_bytes(),
        _ => meta_module_time(&info).to_vec(),
    }
}

/// Evaluates `EXCEPTION-*` reflection intrinsics from the run-unit [`coblang_rt_core::exceptions::ExceptionRuntimeState`].
///
/// # Arguments
///
/// * `id` - `EXCEPTION-*` [`IntrinsicId`].
/// * `frame` - Active [`M12EvalFrame`].
#[must_use]
pub(super) fn eval_exception_reflection(id: IntrinsicId, frame: &M12EvalFrame) -> Vec<u8> {
    let refl = with_global_runtime(|rt| {
        let ex = rt.exceptions();
        ex.last_record()
            .map_or_else(ExceptionReflectionState::cleared, |rec| {
                ExceptionReflectionState {
                    status_name: Some(String::from(rec.code.cobol_name())),
                    statement_verb: (!rec.statement.is_empty()).then(|| rec.statement.clone()),
                    location: (!rec.location.is_empty()).then(|| rec.location.clone()),
                    io_status: ex.last_io_status(),
                    file_name: rec.file_name.clone(),
                }
            })
    });
    match id {
        IntrinsicId::ExceptionFile => meta_exception_file(&refl).into_bytes(),
        IntrinsicId::ExceptionFileN => meta_exception_file_n(&refl, NationalByteOrder::BigEndian),
        IntrinsicId::ExceptionLocation => meta_exception_location(&refl).into_bytes(),
        IntrinsicId::ExceptionLocationN => {
            meta_exception_location_n(&refl, NationalByteOrder::BigEndian)
        }
        IntrinsicId::ExceptionStatement => {
            if frame.iso2023_mode {
                meta_exception_statement_trimmed(&refl).into_bytes()
            } else {
                meta_exception_statement(&refl).to_vec()
            }
        }
        _ => {
            if frame.iso2023_mode {
                meta_exception_status_trimmed(&refl).into_bytes()
            } else {
                meta_exception_status(&refl).to_vec()
            }
        }
    }
}

/// Scans a non-null raw C pointer `addr` for either `explicit_len` bytes or up to the first NUL byte (`0x00`),
/// bounded by [`MAX_CSTR_SCAN_LEN`].
///
/// # Arguments
///
/// * `addr` - Non-zero pointer address.
/// * `explicit_len` - Optional explicit byte count (`Some(n)` reads `n` bytes directly).
#[expect(
    unsafe_code,
    reason = "Scans C-ABI pointer passed to `FUNCTION CONTENT-OF` / `CONTENT-LENGTH`."
)]
pub(super) fn scan_cstr_bytes(addr: usize, explicit_len: Option<usize>) -> Vec<u8> {
    let ptr = std::ptr::with_exposed_provenance::<u8>(addr);
    if let Some(n) = explicit_len {
        let bounded = n.min(MAX_CSTR_SCAN_LEN);
        // SAFETY: Caller supplied explicit `CONTENT-OF(ptr, len)` length on valid `USAGE POINTER`.
        let slice = unsafe { core::slice::from_raw_parts(ptr, bounded) };
        return slice.to_vec();
    }
    let mut out = Vec::new();
    for off in 0..MAX_CSTR_SCAN_LEN {
        // SAFETY: Scans NUL-terminated C buffer addressed by `USAGE POINTER` up to first `0x00`.
        let b = unsafe { *ptr.add(off) };
        if b == 0 {
            break;
        }
        out.push(b);
    }
    out
}

/// Pops and formats the top [`FixedDecimal`] from `rt.decimal_stack_mut()` into `(*out_ptr, *out_len)`.
///
/// Formats into pinned `arena_ring` ASCII bytes (`mode == 0` for lossless `DecimalAscii` `MOVE`,
/// `mode == 1` for `DISPLAY FUNCTION`).
///
/// # Arguments
///
/// * `mode` - `0` = canonical decimal ASCII (`FixedDecimal::to_string`), `1` = `DISPLAY` presentation.
/// * `abi_code` - Originating intrinsic `abi_code` (`> 0` = `IntrinsicId`, `-1` = `CONTENT-LENGTH`).
/// * `digits` - Target display digit count from `c.return_ty` (`0` if unscaled/dynamic).
/// * `scale` - Target display scale from `c.return_ty`.
/// * `signed_flag` - Non-zero when `c.return_ty` is signed.
/// * `dec_is_comma` - Non-zero when `DECIMAL-POINT IS COMMA` is active (applied when `mode == 1`).
/// * `out_ptr` - Output `*const u8` slot.
/// * `out_len` - Output `i64` byte-length slot.
///
/// # Safety
///
/// `out_ptr` and `out_len` must be non-null writable pointers.
#[expect(
    unsafe_code,
    reason = "Audited clean-room numeric intrinsic ASCII/DISPLAY formatter C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m12_format_display_dec(
    mode: i32,
    abi_code: i32,
    digits: i32,
    scale: i32,
    signed_flag: i32,
    dec_is_comma: i32,
    out_ptr: *mut *const u8,
    out_len: *mut i64,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() {
        return -1;
    }
    let val = with_global_runtime(|rt| {
        rt.decimal_stack_mut()
            .pop_decimal()
            .unwrap_or(FixedDecimal::ZERO)
    });
    let formatted = if mode == 0 {
        val.to_string().into_bytes()
    } else if (mode & 2) != 0 {
        let id_opt = u16::try_from(abi_code)
            .ok()
            .and_then(|c| IntrinsicId::from_abi_code(c).ok());
        let mut s = if id_opt == Some(IntrinsicId::Numval) {
            math_format_decimal_f128(&val)
        } else {
            strip_trailing_frac_zeros(&val.to_string())
        };
        if dec_is_comma != 0 {
            s = s.replace('.', ",");
        }
        s.into_bytes()
    } else {
        let mut s = format_intrinsic_for_display(&val, abi_code, digits, scale, signed_flag != 0);
        if dec_is_comma != 0 {
            s = s.replace('.', ",");
        }
        s.into_bytes()
    };
    let (p, l) = with_m12_tls(|tls| pin_arena_bytes(tls, formatted));
    // SAFETY: Validated non-null `out_ptr` and `out_len` above.
    unsafe {
        *out_ptr = p;
        *out_len = l;
    }
    0
}

/// Formats `val` according to `GnuCOBOL` / ISO `DISPLAY FUNCTION` conventions.
///
/// # Arguments
///
/// * `val` - Evaluated [`FixedDecimal`].
/// * `abi_code` - Intrinsic ABI code.
/// * `digits` - Inferred HIR digit count.
/// * `scale` - Inferred HIR scale.
/// * `signed` - Whether the inferred HIR type is signed.
#[must_use]
pub(super) fn format_intrinsic_for_display(
    val: &FixedDecimal,
    abi_code: i32,
    digits: i32,
    scale: i32,
    signed: bool,
) -> String {
    let id_opt = u16::try_from(abi_code)
        .ok()
        .and_then(|c| IntrinsicId::from_abi_code(c).ok());

    if (abi_code == -1
        || id_opt.is_some_and(|id| {
            matches!(
                id,
                IntrinsicId::ByteLength
                    | IntrinsicId::Length
                    | IntrinsicId::LengthAn
                    | IntrinsicId::StoredCharLength
                    | IntrinsicId::Ord
                    | IntrinsicId::OrdMax
                    | IntrinsicId::OrdMin
                    | IntrinsicId::IntegerOfDate
                    | IntrinsicId::DateOfInteger
                    | IntrinsicId::IntegerOfDay
                    | IntrinsicId::DayOfInteger
                    | IntrinsicId::YearToYyyy
                    | IntrinsicId::DateToYyyymmdd
                    | IntrinsicId::DayToYyyyddd
                    | IntrinsicId::TestDateYyyymmdd
                    | IntrinsicId::TestDayYyyyddd
                    | IntrinsicId::TestFormattedDatetime
                    | IntrinsicId::TestNumval
                    | IntrinsicId::TestNumvalC
                    | IntrinsicId::TestNumvalF
                    | IntrinsicId::FindString
                    | IntrinsicId::Ulength
                    | IntrinsicId::Upos
                    | IntrinsicId::Usupplementary
                    | IntrinsicId::Uvalid
                    | IntrinsicId::Uwidth
            )
        }))
        && let Ok(iv) = decimal_to_i64(val)
        && iv >= 0
    {
        return format!("{iv:010}");
    }

    if id_opt == Some(IntrinsicId::Abs)
        && let Ok(d_usize) = usize::try_from(digits)
        && d_usize > 0
        && let Ok(s_usize) = usize::try_from(scale)
    {
        return format_fixed_pic_display(val, d_usize, s_usize, signed);
    }

    if id_opt == Some(IntrinsicId::Mean) {
        return format_padded_int_trimmed_frac(val, 8);
    }
    if matches!(id_opt, Some(IntrinsicId::Midrange | IntrinsicId::Mod)) {
        return format_padded_int_trimmed_frac(val, 9);
    }
    if id_opt == Some(IntrinsicId::PresentValue) {
        return format_padded_int_trimmed_frac(val, 5);
    }

    strip_trailing_frac_zeros(&val.to_string())
}

/// Formats `val` with fixed `digits` and `scale` (leading `'+'`/`'-'` when `signed`).
///
/// # Arguments
///
/// * `val` - Decimal value.
/// * `digits` - Total decimal digits.
/// * `scale` - Fractional digits (`<= digits`).
/// * `signed` - Emit `'+'` / `'-'` prefix.
#[must_use]
pub(super) fn format_fixed_pic_display(
    val: &FixedDecimal,
    digits: usize,
    scale: usize,
    signed: bool,
) -> String {
    let sc_i16 = i16::try_from(scale).unwrap_or(0);
    let rescaled = val
        .rescale(sc_i16, RoundingMode::NearestAwayFromZero)
        .map_or(*val, |(d, _)| d);
    let raw = rescaled.abs().to_string();
    let (int_p, frac_p) = raw.split_once('.').unwrap_or((raw.as_str(), ""));
    let int_width = digits.saturating_sub(scale);
    let sign_prefix = if val.is_negative() {
        "-"
    } else if signed {
        "+"
    } else {
        ""
    };
    if scale == 0 {
        format!("{sign_prefix}{int_p:0>int_width$}")
    } else {
        format!("{sign_prefix}{int_p:0>int_width$}.{frac_p:0<scale$}")
    }
}

/// Formats `val` with `int_width` zero-padded integer digits and trimmed fractional zeros.
///
/// # Arguments
///
/// * `val` - Decimal value.
/// * `int_width` - Zero-padded integer digit count.
#[must_use]
pub(super) fn format_padded_int_trimmed_frac(val: &FixedDecimal, int_width: usize) -> String {
    let norm = strip_trailing_frac_zeros(&val.abs().to_string());
    let sign_prefix = if val.is_negative() { "-" } else { "" };
    if let Some((ip, fp)) = norm.split_once('.') {
        format!("{sign_prefix}{ip:0>int_width$}.{fp}")
    } else {
        format!("{sign_prefix}{norm:0>int_width$}")
    }
}

/// Strips redundant trailing `'0'` digits after `'.'` (and trailing `'.'` if all fractional digits were zero).
///
/// # Arguments
///
/// * `s` - Raw `FixedDecimal::to_string()` text.
#[must_use]
pub(super) fn strip_trailing_frac_zeros(s: &str) -> String {
    let Some((ip, fp)) = s.split_once('.') else {
        return String::from(s);
    };
    let trimmed = fp.trim_end_matches('0');
    if trimmed.is_empty() {
        String::from(ip)
    } else {
        format!("{ip}.{trimmed}")
    }
}
