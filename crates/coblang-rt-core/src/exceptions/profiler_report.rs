//! Cohesive `profiler_report` submodule for `exceptions`.

use super::variable_dump::dump_level_indent;
use super::{
    DumpItemRow, DumpSectionKind, ProfileFrameId, format_dump_raw_bytes, format_dump_section,
};

/// Captured call-stack frame rendered by `COB_STACKTRACE` and `-fdump` module headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpStackFrame {
    /// Active module / `PROGRAM-ID` name (e.g. `"sub1"`).
    pub module_name: String,
    /// Entry label name (e.g. `"sub1"`).
    pub entry_name: String,
    /// Source file of the entry point (e.g. `"prog.cob"`).
    pub entry_file: String,
    /// 1-based line number of the entry point.
    pub entry_line: u32,
    /// Last executed COBOL verb in this frame (e.g. `"MOVE"`, `"CALL"`).
    pub last_verb: String,
    /// Inner-to-outer `(procedure_label, source_file, line)` chain inside this frame.
    pub locations: Vec<(String, String, u32)>,
}

/// Pre-rendered section rows for a single module in a `-fdump` report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedModuleDump {
    /// Module `PROGRAM-ID` / `ENTRY` identifier.
    pub program_id: String,
    /// Source filename (e.g. `"prog.cob"`).
    pub source_file: String,
    /// Compile timestamp label (e.g. `"Jan 25 2002 12:00:00"`).
    pub compile_time: String,
    /// Ordered `(section_kind, rows)` pairs to render.
    pub sections: Vec<(DumpSectionKind, Vec<DumpItemRow>)>,
}

/// Formats `frames` (ordered outer-to-inner, printed inner-to-outer) into a `GnuCOBOL` stack trace block.
///
/// # Arguments
///
/// * `frames` - Outer-to-inner active call frames.
/// * `started_by` - Root program name for `" Started by <name>"`.
#[must_use]
pub fn format_cob_stacktrace(frames: &[DumpStackFrame], started_by: &str) -> String {
    use core::fmt::Write as _;
    if frames.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for frame in frames.iter().rev() {
        let verb = if frame.last_verb.is_empty() {
            "STATEMENT"
        } else {
            frame.last_verb.as_str()
        };
        if let [(proc_lbl, file, line)] = frame.locations.as_slice()
            && proc_lbl.is_empty()
        {
            let _ignored = writeln!(
                out,
                " Last statement of \"{}\" was {verb} at line {line} of {file}",
                frame.module_name
            );
        } else {
            let _ignored = writeln!(
                out,
                " Last statement of \"{}\" was {verb}",
                frame.module_name
            );
            for (proc_lbl, file, line) in &frame.locations {
                if file.is_empty() {
                    continue;
                }
                if proc_lbl.is_empty() {
                    let _ignored = writeln!(out, "\tat {file}:{line}");
                } else {
                    let _ignored = writeln!(out, "\t{proc_lbl} at {file}:{line}");
                }
            }
        }
        let ent = if frame.entry_name.is_empty() {
            frame.module_name.as_str()
        } else {
            frame.entry_name.as_str()
        };
        let _ignored = writeln!(
            out,
            "\tENTRY {ent} at {}:{}",
            frame.entry_file, frame.entry_line
        );
    }
    let root = if started_by.is_empty() {
        frames.first().map_or("prog", |f| f.module_name.as_str())
    } else {
        started_by
    };
    let _ignored = writeln!(out, " Started by {root}");
    out
}

/// Formats a complete `-fdump` module report combining `reason`, `stacktrace`, and module variable sections.
///
/// # Arguments
///
/// * `reason` - Human-readable abort cause (`"unhandled fatal exception code: ..."`).
/// * `stacktrace` - Pre-formatted [`format_cob_stacktrace`] text.
/// * `modules` - Inner-to-outer [`RenderedModuleDump`] slice.
#[must_use]
pub fn format_module_dump_report(
    reason: &str,
    stacktrace: &str,
    modules: &[RenderedModuleDump],
) -> String {
    use core::fmt::Write as _;
    let mut out = format!("\nModule dump due to {reason}\n\n");
    if !stacktrace.is_empty() {
        out.push_str(stacktrace);
        out.push('\n');
    }
    for m in modules {
        let _ignored = writeln!(
            out,
            "Dump Program-Id {} from {} compiled {}\n",
            m.program_id, m.source_file, m.compile_time
        );
        for (sec_kind, rows) in &m.sections {
            let rendered = format_dump_section(*sec_kind, rows);
            if !rendered.is_empty() {
                out.push_str(&rendered);
                out.push('\n');
            }
        }
        let _ignored = writeln!(
            out,
            "END OF DUMP - {}\n**********************\n",
            m.program_id
        );
    }
    out
}

/// Typed storage formatting descriptor for `GnuCOBOL`-compatible `-fdump` variable output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpValueSpec {
    /// Legacy raw `0x...` hex fallback (`kind_tag == 0` for unannotated callers).
    LegacyRaw {
        /// Whether this entry is a group header.
        is_group: bool,
    },
    /// Group header (`"."` when non-null, `"."` + `<NULL> address` when null).
    Group,
    /// Elementary alphanumeric / edited / raw item.
    Alphanumeric,
    /// Elementary `USAGE DISPLAY` zoned decimal item.
    ZonedDecimal {
        /// Total declared decimal digits (`1..=38`).
        digits: u8,
        /// Fractional decimal digits (`0..=digits`).
        scale: u8,
        /// Whether declared `SIGNED` (`PIC S9...`).
        signed: bool,
        /// `SIGN IS LEADING` flag.
        leading_sign: bool,
        /// `SIGN IS SEPARATE` flag.
        separate_sign: bool,
    },
    /// Elementary `COMP-3` / `COMP-6` packed BCD item.
    PackedDecimal {
        /// Total declared decimal digits (`1..=38`).
        digits: u8,
        /// Fractional decimal digits (`0..=digits`).
        scale: u8,
        /// Whether declared `SIGNED` (`PIC S9...`).
        signed: bool,
        /// `true` for unsigned nibble-only `COMP-6`.
        comp6: bool,
    },
    /// Elementary `BINARY` / `COMP` / `COMP-4` / `COMP-5` / `COMP-X` integer item.
    BinaryInt {
        /// Declared display digit width (`1..=38`).
        digits: u8,
        /// Fractional decimal digits (`0..=digits`).
        scale: u8,
        /// Whether declared `SIGNED` (`PIC S9...`).
        signed: bool,
        /// `true` when stored big-endian (`COMP` / `COMP-4` / `COMP-X`).
        big_endian: bool,
    },
    /// Native pointer / `PROGRAM-POINTER` / `INDEX` slot (`4` bytes = `0x00000000` on `wasm32`, `8` bytes = `0x0000000000000000` on 64-bit).
    Pointer,
}

impl DumpValueSpec {
    /// Returns `true` when `self` represents a group header.
    #[must_use]
    pub const fn is_group(self) -> bool {
        match self {
            Self::LegacyRaw { is_group } => is_group,
            Self::Group => true,
            Self::Alphanumeric
            | Self::ZonedDecimal { .. }
            | Self::PackedDecimal { .. }
            | Self::BinaryInt { .. }
            | Self::Pointer => false,
        }
    }

    /// Packs `(level, self)` into the 64-bit `s2` word of `__M13_RT__:DUMP:VAR`.
    ///
    /// # Arguments
    ///
    /// * `level` - COBOL hierarchy level (`1..=49` or `77`).
    #[must_use]
    pub const fn to_packed_bits(self, level: u8) -> i64 {
        let base = (level as i64) & 0x7F;
        match self {
            Self::LegacyRaw { is_group } => base | ((is_group as i64) << 8),
            Self::Group => base | (1 << 8) | (1 << 9),
            Self::Alphanumeric => base | (2 << 9),
            Self::ZonedDecimal {
                digits,
                scale,
                signed,
                leading_sign,
                separate_sign,
            } => {
                base | (3 << 9)
                    | ((digits as i64) << 12)
                    | ((scale as i64) << 20)
                    | ((signed as i64) << 28)
                    | ((leading_sign as i64) << 29)
                    | ((separate_sign as i64) << 30)
            }
            Self::PackedDecimal {
                digits,
                scale,
                signed,
                comp6,
            } => {
                base | (4 << 9)
                    | ((digits as i64) << 12)
                    | ((scale as i64) << 20)
                    | ((signed as i64) << 28)
                    | ((comp6 as i64) << 29)
            }
            Self::BinaryInt {
                digits,
                scale,
                signed,
                big_endian,
            } => {
                base | (5 << 9)
                    | ((digits as i64) << 12)
                    | ((scale as i64) << 20)
                    | ((signed as i64) << 28)
                    | ((big_endian as i64) << 29)
            }
            Self::Pointer => base | (6 << 9),
        }
    }

    /// Unpacks `(level, DumpValueSpec)` from a 64-bit `s2` word produced by [`Self::to_packed_bits`].
    ///
    /// # Arguments
    ///
    /// * `bits` - Packed 64-bit `s2` descriptor word.
    #[must_use]
    pub fn from_packed_bits(bits: i64) -> (u8, Self) {
        let level = u8::try_from(bits & 0x7F).unwrap_or(1);
        let is_grp = (bits & 0x100) != 0;
        let tag = (bits >> 9) & 0x7;
        let digits = u8::try_from((bits >> 12) & 0xFF).unwrap_or(1);
        let scale = u8::try_from((bits >> 20) & 0xFF).unwrap_or(0);
        let signed = ((bits >> 28) & 1) != 0;
        let flag_a = ((bits >> 29) & 1) != 0;
        let flag_b = ((bits >> 30) & 1) != 0;
        let spec = match tag {
            1 => Self::Group,
            2 => Self::Alphanumeric,
            3 => Self::ZonedDecimal {
                digits,
                scale,
                signed,
                leading_sign: flag_a,
                separate_sign: flag_b,
            },
            4 => Self::PackedDecimal {
                digits,
                scale,
                signed,
                comp6: flag_a,
            },
            5 => Self::BinaryInt {
                digits,
                scale,
                signed,
                big_endian: flag_a,
            },
            6 => Self::Pointer,
            _ => Self::LegacyRaw { is_group: is_grp },
        };
        (level, spec)
    }
}

/// Multi-dimensional `-fdump` row supporting group vs elementary `<NULL> address` punctuation and N-D `same as (...)` compression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpRichRow {
    /// COBOL hierarchy level (`1..=49` or `77`).
    pub level: u8,
    /// Data-item display name (`"FILLER"` when unnamed).
    pub name: String,
    /// Whether this item is a group header (`"."` suffix).
    pub is_group: bool,
    /// 1-based `OCCURS` subscripts from outermost to innermost (`[]`, `[1]`, `[1, 2]`).
    pub subscripts: Vec<u32>,
    /// Formatted value (`None` for non-null groups, `Some("<NULL> address")`, `Some("<ABORTED>")`, or display text).
    pub formatted_value: Option<String>,
}

/// Named `-fdump` section block (`FD <name>`, `WORKING-STORAGE`, `LOCAL-STORAGE`, or `LINKAGE`) inside [`RenderedRichModuleDump`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpSectionBlock {
    /// Banner title (`"FD FLATFILE"`, `"WORKING-STORAGE"`, `"LOCAL-STORAGE"`, `"LINKAGE"`).
    pub header_title: String,
    /// Optional status preamble printed immediately after `**********************\n` (e.g. `FD` open/status lines).
    pub preamble: String,
    /// Ordered item rows for this section block.
    pub rows: Vec<DumpRichRow>,
}

/// Pre-rendered module blocks for [`format_rich_module_dump_report`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedRichModuleDump {
    /// Module `PROGRAM-ID` / `ENTRY` identifier.
    pub program_id: String,
    /// Source filename (e.g. `"prog.cob"`).
    pub source_file: String,
    /// Compile timestamp label.
    pub compile_time: String,
    /// Ordered [`DumpSectionBlock`]s (`FD`s, `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`).
    pub blocks: Vec<DumpSectionBlock>,
}

/// Formats `bytes` according to `spec` using `GnuCOBOL` `-fdump` numeric, figurative, quoted, escaped, and hex-ruler rules.
///
/// # Arguments
///
/// * `bytes` - Live storage bytes of the item.
/// * `spec` - [`DumpValueSpec`] describing the item's storage representation.
#[must_use]
pub fn format_dump_typed_bytes(bytes: &[u8], spec: DumpValueSpec) -> Option<String> {
    match spec {
        DumpValueSpec::LegacyRaw { is_group: true } | DumpValueSpec::Group => None,
        DumpValueSpec::LegacyRaw { is_group: false } => Some(format_dump_raw_bytes(bytes)),
        DumpValueSpec::Alphanumeric => Some(format_gnu_dump_alphanumeric(bytes)),
        DumpValueSpec::ZonedDecimal {
            digits,
            scale,
            signed,
            leading_sign,
            separate_sign,
        } => Some(
            try_format_dump_zoned(
                bytes,
                digits,
                scale,
                DumpSignedness::from_signed(signed),
                ZonedSignPosition::from_leading(leading_sign),
                separate_sign,
            )
            .unwrap_or_else(|| format_gnu_dump_alphanumeric(bytes)),
        ),
        DumpValueSpec::PackedDecimal {
            digits,
            scale,
            signed,
            comp6,
        } => Some(
            try_format_dump_packed(
                bytes,
                digits,
                scale,
                DumpSignedness::from_signed(signed),
                comp6,
            )
            .unwrap_or_else(|| format_gnu_dump_alphanumeric(bytes)),
        ),
        DumpValueSpec::BinaryInt {
            digits,
            scale,
            signed,
            big_endian,
        } => Some(format_dump_binary(
            bytes,
            digits,
            scale,
            DumpSignedness::from_signed(signed),
            big_endian,
        )),
        DumpValueSpec::Pointer => Some(format_dump_pointer_bytes(bytes)),
    }
}

/// Formats a `4`-byte (`wasm32` `ILP32`) or `8`-byte (`64`-bit) little/big-endian pointer buffer as `0x...` hex.
///
/// # Arguments
///
/// * `bytes` - Live `4`-byte or `8`-byte pointer storage slice.
#[must_use]
pub(super) fn format_dump_pointer_bytes(bytes: &[u8]) -> String {
    <[u8; 4]>::try_from(bytes).map_or_else(
        |_| {
            <[u8; 8]>::try_from(bytes).map_or_else(
                |_| format_dump_raw_bytes(bytes),
                |arr8| format!(" 0x{:016x}", u64::from_ne_bytes(arr8)),
            )
        },
        |arr4| format!(" 0x{:08x}", u32::from_ne_bytes(arr4)),
    )
}

/// Whether a `-fdump` numeric item was declared with a signed `PICTURE` (`S`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DumpSignedness {
    /// Unsigned numeric item (`PIC 9(...)`).
    Unsigned,
    /// Signed numeric item (`PIC S9(...)`).
    Signed,
}

impl DumpSignedness {
    /// Classifies a boolean `signed` descriptor flag into [`DumpSignedness`].
    ///
    /// # Arguments
    ///
    /// * `signed` - `true` when the item is declared `SIGNED`.
    #[must_use]
    pub(super) const fn from_signed(signed: bool) -> Self {
        if signed { Self::Signed } else { Self::Unsigned }
    }

    /// Returns `true` when [`Self::Signed`].
    #[must_use]
    pub(super) const fn is_signed(self) -> bool {
        matches!(self, Self::Signed)
    }
}

/// Sign position (`LEADING` vs `TRAILING`) on a zoned `USAGE DISPLAY` `-fdump` item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ZonedSignPosition {
    /// `SIGN IS TRAILING` (default).
    Trailing,
    /// `SIGN IS LEADING`.
    Leading,
}

impl ZonedSignPosition {
    /// Classifies a boolean `leading_sign` descriptor flag into [`ZonedSignPosition`].
    ///
    /// # Arguments
    ///
    /// * `leading_sign` - `true` when `SIGN IS LEADING`.
    #[must_use]
    pub(super) const fn from_leading(leading_sign: bool) -> Self {
        if leading_sign {
            Self::Leading
        } else {
            Self::Trailing
        }
    }

    /// Returns `true` when [`Self::Leading`].
    #[must_use]
    pub(super) const fn is_leading(self) -> bool {
        matches!(self, Self::Leading)
    }
}

/// Formats a decimal digit string with `GnuCOBOL` `-fdump` sign column (`'-'`, `'+'`, or `' '`) and optional `'.'` scale point.
///
/// # Arguments
///
/// * `digits_ascii` - Zero-padded ASCII digit slice of length `digits`.
/// * `scale` - Fractional digit count (`0..=digits.len()`).
/// * `signedness` - Whether the field is declared `SIGNED`.
/// * `is_neg` - Whether the decoded value is strictly negative (`< 0`).
#[must_use]
pub(super) fn format_dump_fixed_digits(
    digits_ascii: &[u8],
    scale: usize,
    signedness: DumpSignedness,
    is_neg: bool,
) -> String {
    let any_nonzero = digits_ascii.iter().any(|&d| d != b'0');
    let eff_scale = scale.min(digits_ascii.len());
    let split_at = digits_ascii.len() - eff_scale;
    let mut out = String::with_capacity(digits_ascii.len() + 3);
    out.push(' ');
    if signedness.is_signed() {
        out.push(if is_neg && any_nonzero { '-' } else { '+' });
    }
    for &b in digits_ascii.get(..split_at).unwrap_or(&[]) {
        out.push(char::from(b));
    }
    if eff_scale > 0 {
        out.push('.');
        for &b in digits_ascii.get(split_at..).unwrap_or(&[]) {
            out.push(char::from(b));
        }
    }
    out
}

/// Decodes a single ASCII/overpunch sign byte into `(ascii_digit, is_negative)`.
///
/// # Arguments
///
/// * `b` - Raw sign-bearing byte in a `USAGE DISPLAY` field.
#[must_use]
pub(super) const fn decode_zoned_sign_byte(b: u8) -> Option<(u8, bool)> {
    match b {
        b'0'..=b'9' => Some((b, false)),
        b'{' | b'@' => Some((b'0', false)),
        b'A'..=b'I' => Some((b'1' + (b - b'A'), false)),
        b'}' => Some((b'0', true)),
        b'J'..=b'R' => Some((b'1' + (b - b'J'), true)),
        b'p'..=b'y' => Some((b'0' + (b - b'p'), true)),
        _ => None,
    }
}

/// Attempts to format a `USAGE DISPLAY` zoned decimal field, returning `None` when bytes contain non-numeric data.
///
/// # Arguments
///
/// * `bytes` - Raw storage slice.
/// * `digits` - Declared decimal digit count.
/// * `scale` - Fractional digit count.
/// * `signedness` - Whether declared `SIGNED`.
/// * `sign_pos` - `SIGN IS LEADING` vs `SIGN IS TRAILING`.
/// * `separate_sign` - `SIGN IS SEPARATE` flag.
#[must_use]
pub(super) fn try_format_dump_zoned(
    bytes: &[u8],
    digits: u8,
    scale: u8,
    signedness: DumpSignedness,
    sign_pos: ZonedSignPosition,
    separate_sign: bool,
) -> Option<String> {
    let signed = signedness.is_signed();
    let leading_sign = sign_pos.is_leading();
    let mut out_digits = Vec::with_capacity(bytes.len());
    let mut is_neg = false;
    if signed && separate_sign {
        let (sign_b, body) = if leading_sign {
            let (&first, rest) = bytes.split_first()?;
            (first, rest)
        } else {
            let (&last, rest) = bytes.split_last()?;
            (last, rest)
        };
        is_neg = match sign_b {
            b'-' => true,
            b'+' | b' ' => false,
            _ => return None,
        };
        if body.is_empty() {
            return None;
        }
        for &b in body {
            if !b.is_ascii_digit() {
                return None;
            }
            out_digits.push(b);
        }
    } else {
        if bytes.is_empty() {
            return None;
        }
        let sign_idx = if leading_sign { 0 } else { bytes.len() - 1 };
        for (i, &b) in bytes.iter().enumerate() {
            if signed && i == sign_idx {
                let (d, neg) = decode_zoned_sign_byte(b)?;
                is_neg = neg;
                out_digits.push(d);
            } else if b.is_ascii_digit() {
                out_digits.push(b);
            } else {
                return None;
            }
        }
    }
    let want = usize::from(digits).max(out_digits.len());
    while out_digits.len() < want {
        out_digits.insert(0, b'0');
    }
    Some(format_dump_fixed_digits(
        &out_digits,
        usize::from(scale),
        signedness,
        is_neg,
    ))
}

/// Attempts to format a `COMP-3` / `COMP-6` BCD field, returning `None` when any digit nibble exceeds `9`.
///
/// # Arguments
///
/// * `bytes` - Raw packed storage slice.
/// * `digits` - Declared decimal digit count.
/// * `scale` - Fractional digit count.
/// * `signedness` - Whether declared `SIGNED`.
/// * `comp6` - `true` for unsigned `COMP-6`.
#[must_use]
pub(super) fn try_format_dump_packed(
    bytes: &[u8],
    digits: u8,
    scale: u8,
    signedness: DumpSignedness,
    comp6: bool,
) -> Option<String> {
    let signed = signedness.is_signed();
    let (&last, prefix) = bytes.split_last()?;
    let mut nibs = Vec::with_capacity(bytes.len() * 2);
    for &b in prefix {
        let hi = b >> 4;
        let lo = b & 0x0F;
        if hi > 9 || lo > 9 {
            return None;
        }
        nibs.push(b'0' + hi);
        nibs.push(b'0' + lo);
    }
    let hi_last = last >> 4;
    let lo_last = last & 0x0F;
    let is_neg = if comp6 {
        if hi_last > 9 || lo_last > 9 {
            return None;
        }
        nibs.push(b'0' + hi_last);
        nibs.push(b'0' + lo_last);
        false
    } else {
        if hi_last > 9 {
            return None;
        }
        nibs.push(b'0' + hi_last);
        signed && matches!(lo_last, 0x0B | 0x0D)
    };
    let want = usize::from(digits);
    let start = nibs.len().saturating_sub(want);
    let mut trimmed = nibs.get(start..).unwrap_or(&nibs).to_vec();
    while trimmed.len() < want {
        trimmed.insert(0, b'0');
    }
    Some(format_dump_fixed_digits(
        &trimmed,
        usize::from(scale),
        signedness,
        is_neg,
    ))
}

/// Formats a `1..=16`-byte binary integer (`BINARY`, `COMP`, `COMP-4`, `COMP-5`, `COMP-X`) for `-fdump`.
///
/// # Arguments
///
/// * `bytes` - Raw integer bytes.
/// * `digits` - Declared decimal digit width.
/// * `scale` - Fractional digit count.
/// * `signedness` - Whether declared `SIGNED`.
/// * `big_endian` - `true` for big-endian storage (`COMP` / `COMP-4` / `COMP-X`).
#[must_use]
pub(super) fn format_dump_binary(
    bytes: &[u8],
    digits: u8,
    scale: u8,
    signedness: DumpSignedness,
    big_endian: bool,
) -> String {
    let signed = signedness.is_signed();
    if bytes.is_empty() || bytes.len() > 16 {
        return format_gnu_dump_alphanumeric(bytes);
    }
    let is_neg_ones_comp =
        big_endian && signed && bytes.len() > 8 && bytes.first().is_some_and(|b| (b & 0x80) != 0);
    let (mag, is_neg) = if is_neg_ones_comp {
        let mut acc = 0_u128;
        for &b in bytes {
            acc = (acc << 8) | u128::from(!b);
        }
        (acc, acc != 0)
    } else if signed {
        let msb_neg = if big_endian {
            bytes.first().is_some_and(|b| (b & 0x80) != 0)
        } else {
            bytes.last().is_some_and(|b| (b & 0x80) != 0)
        };
        let mut acc = if msb_neg { u128::MAX } else { 0_u128 };
        if big_endian {
            for &b in bytes {
                acc = (acc << 8) | u128::from(b);
            }
        } else {
            for &b in bytes.iter().rev() {
                acc = (acc << 8) | u128::from(b);
            }
        }
        let v = i128::from_ne_bytes(acc.to_ne_bytes());
        (v.unsigned_abs(), v < 0)
    } else {
        let mut acc = 0_u128;
        if big_endian {
            for &b in bytes {
                acc = (acc << 8) | u128::from(b);
            }
        } else {
            for &b in bytes.iter().rev() {
                acc = (acc << 8) | u128::from(b);
            }
        }
        (acc, false)
    };
    let dec_str = mag.to_string();
    let dec_b = dec_str.as_bytes();
    let want = usize::from(digits).max(1);
    let mut padded = Vec::with_capacity(want.max(dec_b.len()));
    if dec_b.len() < want {
        padded.resize(want - dec_b.len(), b'0');
        padded.extend_from_slice(dec_b);
    } else {
        let keep_from = dec_b.len() - want;
        padded.extend_from_slice(dec_b.get(keep_from..).unwrap_or(dec_b));
    }
    format_dump_fixed_digits(&padded, usize::from(scale), signedness, is_neg)
}

/// Formats printable ASCII `bytes` in `GnuCOBOL` 57-character quoted `-fdump` chunks (`57:'...'`).
///
/// # Arguments
///
/// * `bytes` - Printable ASCII slice (`0x20..=0x7E`).
#[must_use]
pub(super) fn format_gnu_quoted_chunks(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let end = (offset + 57).min(bytes.len());
        let chunk = bytes.get(offset..end).unwrap_or(&[]);
        if offset == 0 {
            out.push('\'');
        } else {
            let _ignored = write!(out, "\n{offset:>40}:'");
        }
        for &b in chunk {
            out.push(char::from(b));
        }
        out.push('\'');
        offset = end;
    }
    out
}

/// Formats escapable ASCII + `{NUL, TAB, LF, CR}` bytes in `GnuCOBOL` 57-column unquoted backslash notation.
///
/// # Arguments
///
/// * `bytes` - Non-empty byte slice containing only `{0x00, 0x09, 0x0A, 0x0D, 0x20..=0x7E}`.
#[must_use]
pub(super) fn format_gnu_escaped_chunks(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut col_used = 0_usize;
    for (idx, &b) in bytes.iter().enumerate() {
        let (esc_prefix, ch, width) = match b {
            0x00 => (true, '0', 2_usize),
            b'\\' => (true, '\\', 2),
            b'\t' => (true, 't', 2),
            b'\n' => (true, 'n', 2),
            b'\r' => (true, 'r', 2),
            _ => (false, char::from(b), 1),
        };
        if col_used > 0 && col_used + width > 57 {
            let pos1 = idx + 1;
            let _ignored = write!(out, "\n{pos1:>38} : ");
            col_used = 0;
        }
        if esc_prefix {
            out.push('\\');
        }
        out.push(ch);
        col_used += width;
    }
    out
}

/// Formats arbitrary binary/control bytes using `GnuCOBOL`'s 24-byte 2-line character + uppercase hex ruler.
///
/// # Arguments
///
/// * `bytes` - Non-empty raw byte slice.
#[must_use]
pub(super) fn format_gnu_hex_ruler(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut row_off = 0_usize;
    while row_off < bytes.len() {
        let end = (row_off + 24).min(bytes.len());
        let chunk = bytes.get(row_off..end).unwrap_or(&[]);
        if row_off > 0 {
            out.push_str("\n                                         ");
        }
        for (i, &b) in chunk.iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push(' ');
            }
            out.push(' ');
            out.push(if (0x20..=0x7E).contains(&b) {
                char::from(b)
            } else {
                ' '
            });
        }
        let pos1 = row_off + 1;
        let _ignored = write!(out, "\n{pos1:>38} x ");
        for (i, &b) in chunk.iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push(' ');
            }
            let _ignored = write!(out, "{b:02X}");
        }
        row_off = end;
    }
    out
}

/// Formats elementary alphanumeric or invalid-numeric bytes using `GnuCOBOL` `-fdump` conventions.
///
/// # Arguments
///
/// * `bytes` - Raw storage slice.
#[must_use]
pub fn format_gnu_dump_alphanumeric(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::from("''");
    }
    if bytes.iter().all(|&b| b == b' ') {
        return if bytes.len() > 1 {
            String::from("ALL SPACES")
        } else {
            String::from("SPACE")
        };
    }
    if bytes.len() > 1 && bytes.iter().all(|&b| b == b'0') {
        return String::from("ALL ZEROES");
    }
    if bytes.iter().all(|&b| b == 0) {
        return if bytes.len() > 1 {
            String::from("ALL LOW-VALUES")
        } else {
            String::from("LOW-VALUE")
        };
    }
    if bytes.iter().all(|&b| b == 0xFF) {
        return if bytes.len() > 1 {
            String::from("ALL HIGH-VALUES")
        } else {
            String::from("HIGH-VALUE")
        };
    }
    if bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        let trim_len = bytes
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(1, |idx| idx + 1);
        return format_gnu_quoted_chunks(bytes.get(..trim_len).unwrap_or(bytes));
    }
    let non_nul_len = bytes.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
    if bytes.len() - non_nul_len >= 2 {
        let prefix = bytes.get(..non_nul_len).unwrap_or(&[]);
        if prefix.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
            let mut out = format_gnu_quoted_chunks(prefix);
            out.push_str("\n                                  trailing LOW-VALUES");
            return out;
        }
    }
    if bytes
        .iter()
        .all(|&b| matches!(b, 0x00 | b'\t' | b'\n' | b'\r' | 0x20..=0x7E))
    {
        let trim_len = bytes
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(bytes.len(), |idx| idx + 1);
        return format_gnu_escaped_chunks(bytes.get(..trim_len).unwrap_or(bytes));
    }
    format_gnu_hex_ruler(bytes)
}

/// Formats comma-separated 1-based subscripts (`" (1)"` or `" (1,2)"`), returning `""` when `subs` is empty.
///
/// # Arguments
///
/// * `subs` - 1-based subscript slice.
#[must_use]
pub(super) fn format_sub_list_suffix(subs: &[u32]) -> String {
    use core::fmt::Write as _;
    if subs.is_empty() {
        return String::new();
    }
    let mut s = String::from(" (");
    for (i, &v) in subs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ignored = write!(s, "{v}");
    }
    s.push(')');
    s
}

/// Formats a single [`DumpRichRow`] line.
///
/// # Arguments
///
/// * `row` - Item row to format.
#[must_use]
pub(super) fn format_single_rich_dump_row(row: &DumpRichRow) -> String {
    let indent = dump_level_indent(row.level);
    let lvl_col = if row.level == 0 {
        String::from("   INDEX")
    } else {
        format!("{indent}{:02}", row.level)
    };
    let sub_suffix = format_sub_list_suffix(&row.subscripts);
    let dot = if row.is_group { "." } else { "" };
    match row.formatted_value.as_deref() {
        None => format!("{lvl_col:<10}{}{sub_suffix}.\n", row.name),
        Some("<NULL> address") => {
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}{dot}", row.name);
            if lhs.len() < 41 {
                format!("{lhs:<41}<NULL> address\n")
            } else {
                format!("{lhs} <NULL> address\n")
            }
        }
        Some("<ABORTED>") => {
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}", row.name);
            format!(
                "{lhs:<41}\n >>>> Dump of {} aborted! <<<< !!\n**********************\n",
                row.name
            )
        }
        Some(v) if v.starts_with("<ABORTED_PARENT:") => {
            let parent = v
                .strip_prefix("<ABORTED_PARENT:")
                .and_then(|s| s.strip_suffix('>'))
                .unwrap_or(row.name.as_str());
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}", row.name);
            format!("{lhs}\n >>>> Dump of {parent} aborted! <<<<\n**********************\n")
        }
        Some(v) => {
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}", row.name);
            if lhs.len() < 41 {
                format!("{lhs:<41}{v}\n")
            } else {
                format!("{lhs} {v}\n")
            }
        }
    }
}

/// Renders a [`DumpSectionBlock`] with multi-dimensional `OCCURS` `same as (...)` run-length compression.
///
/// # Arguments
///
/// * `block` - Section block to render.
#[must_use]
pub fn format_dump_section_block(block: &DumpSectionBlock) -> String {
    use core::fmt::Write as _;
    if block.rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(&block.header_title);
    out.push_str("\n**********************\n");
    out.push_str(&block.preamble);
    let mut idx = 0_usize;
    while let Some(row) = block.rows.get(idx) {
        if !row.is_group
            && let Some((&sub_start, prefix_subs)) = row.subscripts.split_last()
            && let Some(val) = row.formatted_value.as_deref()
            && val != "<NULL> address"
            && val != "<ABORTED>"
            && !val.starts_with("<ABORTED_PARENT:")
        {
            let mut run_end_idx = idx;
            let mut last_sub = sub_start;
            while let Some(next_row) = block.rows.get(run_end_idx + 1) {
                if !next_row.is_group
                    && next_row.level == row.level
                    && next_row.name == row.name
                    && next_row.subscripts.split_last() == Some((&(last_sub + 1), prefix_subs))
                    && next_row.formatted_value.as_deref() == Some(val)
                {
                    run_end_idx += 1;
                    last_sub += 1;
                } else {
                    break;
                }
            }
            out.push_str(&format_single_rich_dump_row(row));
            if last_sub > sub_start {
                let tail_range = if last_sub == sub_start + 1 {
                    format!("{last_sub}")
                } else {
                    format!("{}..{last_sub}", sub_start + 1)
                };
                let mut range_lbl = String::from("(");
                for &ps in prefix_subs {
                    let _ignored = write!(range_lbl, "{ps},");
                }
                range_lbl.push_str(&tail_range);
                range_lbl.push(')');
                let indent = dump_level_indent(row.level);
                let lvl_col = format!("{indent}{:02}", row.level);
                let _ignored = writeln!(
                    out,
                    "{lvl_col:<10}{} {range_lbl} same as ({sub_start})",
                    row.name
                );
            }
            idx = run_end_idx + 1;
        } else {
            out.push_str(&format_single_rich_dump_row(row));
            idx += 1;
        }
    }
    out
}

/// Formats a complete `-fdump` report from [`RenderedRichModuleDump`] entries.
///
/// # Arguments
///
/// * `reason` - Human-readable abort cause.
/// * `stacktrace` - Pre-formatted [`format_cob_stacktrace`] text (or `""` when suppressed).
/// * `modules` - Inner-to-outer [`RenderedRichModuleDump`] slice.
#[must_use]
pub fn format_rich_module_dump_report(
    reason: &str,
    stacktrace: &str,
    modules: &[RenderedRichModuleDump],
) -> String {
    use core::fmt::Write as _;
    let mut out = format!("\nModule dump due to {reason}\n\n");
    if !stacktrace.is_empty() {
        out.push_str(stacktrace);
        out.push('\n');
    }
    for m in modules {
        let _ignored = writeln!(
            out,
            "Dump Program-Id {} from {} compiled {}\n",
            m.program_id, m.source_file, m.compile_time
        );
        for blk in &m.blocks {
            let rendered = format_dump_section_block(blk);
            if !rendered.is_empty() {
                out.push_str(&rendered);
                out.push('\n');
            }
        }
        let _ignored = writeln!(
            out,
            "END OF DUMP - {}\n**********************\n",
            m.program_id
        );
    }
    out
}

/// Canonical 8-byte `-fmemory-check` guard canary pattern placed between/after storage items.
pub const MEMORY_CHECK_CANARY: [u8; 8] = [0xC0, 0xB1, 0xA4, 0x6D, 0x5A, 0x5A, 0xA5, 0xA5];

/// Verifies an 8-byte `-fmemory-check` canary slice, returning a formatted `libcob:` fatal diagnostic on mismatch.
///
/// # Arguments
///
/// * `module_id` - Enclosing `PROGRAM-ID`.
/// * `item_name` - Guarded data-item name preceding the canary (`""` or `"*"` for pointer-only checks).
/// * `source_file` - Source filename at check site.
/// * `line` - 1-based source line at check site.
/// * `actual` - Live canary bytes read from storage.
#[must_use]
pub fn verify_memory_canary(
    module_id: &str,
    item_name: &str,
    source_file: &str,
    line: u32,
    actual: &[u8],
) -> Option<String> {
    _ = module_id;
    if actual == MEMORY_CHECK_CANARY {
        None
    } else if item_name == "*INIT" {
        Some(format!(
            "libcob: {source_file}:{line}: error: memory violation detected after INIT CALL\n"
        ))
    } else if item_name.is_empty() || item_name == "*" {
        Some(format!(
            "libcob: {source_file}:{line}: error: memory violation detected after CALL\n"
        ))
    } else {
        Some(format!(
            "libcob: {source_file}:{line}: error: memory violation detected for '{item_name}' after CALL\n"
        ))
    }
}

impl ProfileFrameId {
    /// Constructs a [`ProfileFrameId`] from its raw zero-based index.
    ///
    /// # Arguments
    ///
    /// * `raw` - Zero-based frame index.
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw zero-based `u32` index.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

/// Execution unit classification for `-fprof` profiling frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProfileNodeKind {
    /// Top-level or nested `PROGRAM-ID` / `FUNCTION-ID` (`"PROGRAM"` in CSV, `"MODULE"` in live trace).
    Module,
    /// Alternate `ENTRY` label (`"ENTRY"`).
    Entry,
    /// `PROCEDURE DIVISION` `SECTION` (`"SECTION"`).
    Section,
    /// `PROCEDURE DIVISION` paragraph (`"PARAGRAPH"`).
    Paragraph,
    /// Outbound `CALL` site (`"CALL"`).
    Call,
}

impl ProfileNodeKind {
    /// Returns the uppercase kind token used in `GnuCOBOL` `COB_PROF_TRACE` live stack output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Module => "MODULE",
            Self::Entry => "ENTRY",
            Self::Section => "SECTION",
            Self::Paragraph => "PARAGRAPH",
            Self::Call => "CALL",
        }
    }

    /// Returns the uppercase kind token used in `GnuCOBOL` `%k` CSV output.
    #[must_use]
    pub const fn csv_kind_label(self) -> &'static str {
        match self {
            Self::Module => "PROGRAM",
            Self::Entry => "ENTRY",
            Self::Section => "SECTION",
            Self::Paragraph => "PARAGRAPH",
            Self::Call => "CALL",
        }
    }
}

/// Borrowed descriptor used when registering a structured `-fprof` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileFrameSpec<'a> {
    /// Enclosing `PROGRAM-ID` (`%m`).
    pub module_id: &'a str,
    /// Enclosing `SECTION` name (`%s`).
    pub section_name: &'a str,
    /// Enclosing paragraph name (`%p`).
    pub paragraph_name: &'a str,
    /// `ENTRY` or `CALL` target name (`%e`).
    pub entry_name: &'a str,
    /// Source file basename (`%f`).
    pub source_file: &'a str,
    /// 1-based source line (`%l`).
    pub line: u32,
    /// [`ProfileNodeKind`] classification (`%k`).
    pub kind: ProfileNodeKind,
}
