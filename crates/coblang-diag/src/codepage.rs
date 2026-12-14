//! Pure-Rust `#![forbid(unsafe_code)]` single-byte (`EBCDIC`, `ISO-8859`, `OEM`/`Windows`) and
//! multi-byte (`UTF-8`, `UTF-16LE`/`BE`, `UTF-32LE`/`BE`, `Shift_JIS`/`CP932`, `EUC-JP`,
//! `GB18030`, `Big5`) character-set transcoding engine (`Phase G4`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{CoblangError, CodepageId, Result};

use crate::ebcdic_table::EbcdicTranslationTables;

/// Sentinel BMP code unit marking an unassigned single-byte slot (e.g. `Windows-1252` `0x81`).
const UNMAPPED_BMP: u16 = 0xFFFE;

/// Hint listing built-in character encodings supported without external `libiconv`.
pub const SUPPORTED_CODEPAGES_HINT: &str = "ASCII, UTF-8, UTF-16LE/BE, UTF-32LE/BE, ISO-8859-1/2/15, Windows-1252, CP437/850/858, IBM037/273/277/278/280/284/285/297/500/1047/1140, Shift_JIS/CP932, EUC-JP, GB18030, Big5";

/// Policy applied when decoding an unassigned byte or encoding an unrepresentable Unicode scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnmappedCodepagePolicy {
    /// Fail immediately with [`CoblangError::CodepageConversion`].
    StrictError,
    /// Substitute the provided Unicode scalar (on decode) or ASCII fallback byte (on encode).
    Substitute(char),
}

/// Trait port abstracting optional OS-specific locale/codepage fallback (`iconv` / Win32 NLS).
pub trait SystemCodepageFallbackPort: Send + Sync {
    /// Decodes raw bytes in an OS-specific codepage `codepage_name` into `UTF-8`.
    ///
    /// # Arguments
    ///
    /// * `codepage_name` - Unrecognized codepage name passed on CLI or runtime environment.
    /// * `input` - Raw source bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedCodepage`] or [`CoblangError::CodepageConversion`].
    fn transcode_to_utf8(&self, codepage_name: &str, input: &[u8]) -> Result<String>;

    /// Encodes a `UTF-8` string into raw bytes of an OS-specific codepage `codepage_name`.
    ///
    /// # Arguments
    ///
    /// * `codepage_name` - Unrecognized codepage name passed on CLI or runtime environment.
    /// * `input` - Validated `UTF-8` string slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedCodepage`] or [`CoblangError::CodepageConversion`].
    fn transcode_from_utf8(&self, codepage_name: &str, input: &str) -> Result<Vec<u8>>;
}

/// Deterministic freestanding [`SystemCodepageFallbackPort`] rejecting unknown codepage names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoFallbackCodepagePort;

impl SystemCodepageFallbackPort for NoFallbackCodepagePort {
    /// Rejects unrecognized `codepage_name` with [`CoblangError::UnsupportedCodepage`].
    ///
    /// # Arguments
    ///
    /// * `codepage_name` - Requested unknown encoding alias.
    /// * `input` - Raw byte slice (unused).
    ///
    /// # Errors
    ///
    /// Always returns [`CoblangError::UnsupportedCodepage`].
    fn transcode_to_utf8(&self, codepage_name: &str, input: &[u8]) -> Result<String> {
        let _ = input;
        Err(CoblangError::UnsupportedCodepage {
            requested: String::from(codepage_name),
            supported_hint: SUPPORTED_CODEPAGES_HINT,
        })
    }

    /// Rejects unrecognized `codepage_name` with [`CoblangError::UnsupportedCodepage`].
    ///
    /// # Arguments
    ///
    /// * `codepage_name` - Requested unknown encoding alias.
    /// * `input` - Source `UTF-8` string slice (unused).
    ///
    /// # Errors
    ///
    /// Always returns [`CoblangError::UnsupportedCodepage`].
    fn transcode_from_utf8(&self, codepage_name: &str, input: &str) -> Result<Vec<u8>> {
        let _ = input;
        Err(CoblangError::UnsupportedCodepage {
            requested: String::from(codepage_name),
            supported_hint: SUPPORTED_CODEPAGES_HINT,
        })
    }
}

/// Resolves `alias` via [`CodepageId::from_alias`] or returns [`CoblangError::UnsupportedCodepage`].
///
/// # Arguments
///
/// * `alias` - Case-insensitive encoding name or CCSID string.
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedCodepage`] if `alias` is not recognized.
pub fn resolve_codepage_or_err(alias: &str) -> Result<CodepageId> {
    CodepageId::from_alias(alias).ok_or_else(|| CoblangError::UnsupportedCodepage {
        requested: String::from(alias.trim()),
        supported_hint: SUPPORTED_CODEPAGES_HINT,
    })
}

/// Decodes `input` bytes from `alias` into `UTF-8`, delegating unknown names to `fallback`.
///
/// # Arguments
///
/// * `alias` - Case-insensitive encoding name or CCSID string.
/// * `input` - Raw input bytes.
/// * `policy` - [`UnmappedCodepagePolicy`] governing invalid or unmapped bytes.
/// * `fallback` - [`SystemCodepageFallbackPort`] consulted when `alias` is not built in.
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] or [`CoblangError::UnsupportedCodepage`].
pub fn decode_named_codepage_to_utf8(
    alias: &str,
    input: &[u8],
    policy: UnmappedCodepagePolicy,
    fallback: &dyn SystemCodepageFallbackPort,
) -> Result<String> {
    if let Some(cp) = CodepageId::from_alias(alias) {
        decode_codepage_to_utf8(cp, input, policy)
    } else {
        fallback.transcode_to_utf8(alias, input)
    }
}

/// Encodes `input` `UTF-8` text into `alias`, delegating unknown names to `fallback`.
///
/// # Arguments
///
/// * `alias` - Case-insensitive encoding name or CCSID string.
/// * `input` - Source `UTF-8` text.
/// * `policy` - [`UnmappedCodepagePolicy`] governing unrepresentable characters.
/// * `fallback` - [`SystemCodepageFallbackPort`] consulted when `alias` is not built in.
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] or [`CoblangError::UnsupportedCodepage`].
pub fn encode_utf8_to_named_codepage(
    alias: &str,
    input: &str,
    policy: UnmappedCodepagePolicy,
    fallback: &dyn SystemCodepageFallbackPort,
) -> Result<Vec<u8>> {
    if let Some(cp) = CodepageId::from_alias(alias) {
        encode_utf8_to_codepage(cp, input, policy)
    } else {
        fallback.transcode_from_utf8(alias, input)
    }
}

/// Transcodes `input` bytes from `src` [`CodepageId`] into `dst` [`CodepageId`].
///
/// # Arguments
///
/// * `input` - Source byte slice encoded in `src`.
/// * `src` - Source [`CodepageId`].
/// * `dst` - Destination [`CodepageId`].
/// * `policy` - [`UnmappedCodepagePolicy`] for unmapped/ill-formed sequences.
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on invalid input or unrepresentable output under `StrictError`.
pub fn transcode_codepage_bytes(
    input: &[u8],
    src: CodepageId,
    dst: CodepageId,
    policy: UnmappedCodepagePolicy,
) -> Result<Vec<u8>> {
    let utf8 = decode_codepage_to_utf8(src, input, policy)?;
    encode_utf8_to_codepage(dst, &utf8, policy)
}

/// Synthesizes a paired 256-byte [`EbcdicTranslationTables`] for any EBCDIC [`CodepageId`].
///
/// Returns `None` when `cp` is not an EBCDIC single-byte codepage.
///
/// # Arguments
///
/// * `cp` - Candidate [`CodepageId`].
#[must_use]
pub fn ebcdic_translation_tables_for_codepage(cp: CodepageId) -> Option<EbcdicTranslationTables> {
    if !cp.is_ebcdic() {
        return None;
    }
    let bmp_tbl = sbcs_to_bmp_table(cp).unwrap_or(IBM037_TO_BMP);
    let mut e2a = [0_u8; 256];
    for eb in 0_u8..=255_u8 {
        let bmp = bmp_tbl.get(usize::from(eb)).copied().unwrap_or(0);
        let lat1 = if bmp <= 0x00FF {
            u8::try_from(bmp).unwrap_or(0xA4)
        } else {
            0xA4
        };
        let mut dummy = 0_u8;
        *e2a.get_mut(usize::from(eb)).unwrap_or(&mut dummy) = lat1;
    }
    Some(EbcdicTranslationTables::from_ebcdic_to_ascii(e2a))
}

/// Decodes raw bytes in `cp` into a validated Rust `UTF-8` [`String`].
///
/// # Arguments
///
/// * `cp` - Source [`CodepageId`].
/// * `input` - Raw encoded bytes.
/// * `policy` - [`UnmappedCodepagePolicy`] applied to invalid or unassigned bytes.
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] when `policy == StrictError` and `input` is ill-formed.
pub fn decode_codepage_to_utf8(
    cp: CodepageId,
    input: &[u8],
    policy: UnmappedCodepagePolicy,
) -> Result<String> {
    if let Some(tbl) = sbcs_to_bmp_table(cp) {
        return decode_sbcs(cp, input, &tbl, policy);
    }
    match cp {
        CodepageId::Utf8 => decode_utf8(input, policy),
        CodepageId::Utf16Be => decode_utf16(cp, input, true, policy),
        CodepageId::Utf16Le => decode_utf16(cp, input, false, policy),
        CodepageId::Utf32Be => decode_utf32(cp, input, true, policy),
        CodepageId::Utf32Le => decode_utf32(cp, input, false, policy),
        CodepageId::ShiftJisCp932 => decode_shift_jis(input, policy),
        CodepageId::EucJp => decode_euc_jp(input, policy),
        CodepageId::Gb18030 => decode_gb18030(input, policy),
        _ => decode_big5(input, policy),
    }
}

/// Encodes a `UTF-8` string slice into raw bytes of `cp`.
///
/// # Arguments
///
/// * `cp` - Target [`CodepageId`].
/// * `input` - Validated `UTF-8` text.
/// * `policy` - [`UnmappedCodepagePolicy`] applied to unrepresentable scalars.
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] when `policy == StrictError` and a scalar cannot be represented.
pub fn encode_utf8_to_codepage(
    cp: CodepageId,
    input: &str,
    policy: UnmappedCodepagePolicy,
) -> Result<Vec<u8>> {
    if let Some(tbl) = sbcs_to_bmp_table(cp) {
        return encode_sbcs(cp, input, &tbl, policy);
    }
    match cp {
        CodepageId::Utf8 => Ok(input.as_bytes().to_vec()),
        CodepageId::Utf16Be => Ok(encode_utf16(input, true)),
        CodepageId::Utf16Le => Ok(encode_utf16(input, false)),
        CodepageId::Utf32Be => Ok(encode_utf32(input, true)),
        CodepageId::Utf32Le => Ok(encode_utf32(input, false)),
        CodepageId::ShiftJisCp932 => encode_shift_jis(input, policy),
        CodepageId::EucJp => encode_euc_jp(input, policy),
        CodepageId::Gb18030 => Ok(encode_gb18030(input)),
        _ => encode_big5(input, policy),
    }
}

/// Builds a [`CoblangError::CodepageConversion`] error at `byte_offset` for `cp`.
///
/// # Arguments
///
/// * `cp` - Active [`CodepageId`].
/// * `byte_offset` - Zero-based byte offset in the input stream.
/// * `reason` - Human-readable failure explanation.
#[must_use]
fn conv_err(cp: CodepageId, byte_offset: usize, reason: &str) -> CoblangError {
    CoblangError::CodepageConversion {
        codepage: String::from(cp.canonical_name()),
        byte_offset,
        reason: String::from(reason),
    }
}

/// Applies `policy` when decoding fails at `byte_offset`: appends replacement char or returns error.
///
/// # Arguments
///
/// * `cp` - Source [`CodepageId`].
/// * `byte_offset` - Zero-based byte offset of the invalid sequence.
/// * `reason` - Error description for `StrictError`.
/// * `policy` - Active [`UnmappedCodepagePolicy`].
/// * `out` - Destination `UTF-8` buffer.
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] when `policy == StrictError`.
fn on_decode_unmapped(
    cp: CodepageId,
    byte_offset: usize,
    reason: &str,
    policy: UnmappedCodepagePolicy,
    out: &mut String,
) -> Result<()> {
    match policy {
        UnmappedCodepagePolicy::StrictError => Err(conv_err(cp, byte_offset, reason)),
        UnmappedCodepagePolicy::Substitute(rep) => {
            out.push(rep);
            Ok(())
        }
    }
}

/// Resolves the ASCII fallback byte for `rep` (defaulting to `b'?'` when `rep` is non-ASCII).
///
/// # Arguments
///
/// * `rep` - Replacement character from [`UnmappedCodepagePolicy::Substitute`].
#[must_use]
const fn ascii_sub_byte(rep: char) -> u8 {
    if rep.is_ascii() { rep as u8 } else { b'?' }
}

/// Writes `val` into `arr[slot]` without direct indexing.
///
/// # Arguments
///
/// * `arr` - Mutable 256-entry `u16` array.
/// * `slot` - Single-byte index (`0..=255`).
/// * `val` - BMP code unit to store.
fn set_u16_slot(arr: &mut [u16; 256], slot: u8, val: u16) {
    let mut dummy = 0_u16;
    *arr.get_mut(usize::from(slot)).unwrap_or(&mut dummy) = val;
}

/// Returns a copy of `base` with all `(slot, bmp)` overrides in `patches` applied.
///
/// # Arguments
///
/// * `base` - Baseline 256-entry BMP lookup table.
/// * `patches` - Slice of `(byte_slot, unicode_bmp)` overrides.
#[must_use]
fn apply_u16_patches(mut base: [u16; 256], patches: &[(u8, u16)]) -> [u16; 256] {
    for &(slot, bmp) in patches {
        set_u16_slot(&mut base, slot, bmp);
    }
    base
}

/// Builds a 256-entry BMP table Combining ASCII `0x00..=0x7F` with `high_128` for `0x80..=0xFF`.
///
/// # Arguments
///
/// * `high_128` - BMP mappings for bytes `0x80..=0xFF`.
#[must_use]
fn build_ascii_plus_high(high_128: &[u16; 128]) -> [u16; 256] {
    let mut tbl = [UNMAPPED_BMP; 256];
    for b in 0_u8..=127_u8 {
        set_u16_slot(&mut tbl, b, u16::from(b));
    }
    for idx in 0_u8..=127_u8 {
        let bmp = high_128
            .get(usize::from(idx))
            .copied()
            .unwrap_or(UNMAPPED_BMP);
        set_u16_slot(&mut tbl, idx.saturating_add(128), bmp);
    }
    tbl
}

/// Returns the 256-entry byte-to-BMP table for single-byte [`CodepageId`] variants (`None` for multi-byte).
///
/// # Arguments
///
/// * `cp` - Requested [`CodepageId`].
#[must_use]
pub fn sbcs_to_bmp_table(cp: CodepageId) -> Option<[u16; 256]> {
    match cp {
        CodepageId::Ascii => Some(build_ascii_plus_high(&[UNMAPPED_BMP; 128])),
        CodepageId::Iso8859_1 => {
            let mut tbl = [0_u16; 256];
            for b in 0_u8..=255_u8 {
                set_u16_slot(&mut tbl, b, u16::from(b));
            }
            Some(tbl)
        }
        CodepageId::Iso8859_2 => Some(build_ascii_plus_high(&ISO8859_2_HIGH_BMP)),
        CodepageId::Iso8859_15 => Some(apply_u16_patches(
            build_iso8859_1_bmp(),
            &ISO8859_15_PATCHES,
        )),
        CodepageId::Windows1252 => Some(apply_u16_patches(
            build_iso8859_1_bmp(),
            &WINDOWS1252_PATCHES,
        )),
        CodepageId::Cp437 => Some(build_ascii_plus_high(&CP437_HIGH_BMP)),
        CodepageId::Cp850 => Some(build_ascii_plus_high(&CP850_HIGH_BMP)),
        CodepageId::Cp858 => Some(apply_u16_patches(
            build_ascii_plus_high(&CP850_HIGH_BMP),
            &[(0xD5, 0x20AC)],
        )),
        CodepageId::Ibm037 => Some(IBM037_TO_BMP),
        CodepageId::Ibm1140 => Some(apply_u16_patches(IBM037_TO_BMP, &[(0x9F, 0x20AC)])),
        CodepageId::Ibm500 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM500_PATCHES)),
        CodepageId::Ibm1047 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM1047_PATCHES)),
        CodepageId::Ibm273 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM273_PATCHES)),
        CodepageId::Ibm277 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM277_PATCHES)),
        CodepageId::Ibm278 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM278_PATCHES)),
        CodepageId::Ibm280 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM280_PATCHES)),
        CodepageId::Ibm284 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM284_PATCHES)),
        CodepageId::Ibm285 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM285_PATCHES)),
        CodepageId::Ibm297 => Some(apply_u16_patches(IBM037_TO_BMP, &IBM297_PATCHES)),
        CodepageId::Utf8
        | CodepageId::Utf16Le
        | CodepageId::Utf16Be
        | CodepageId::Utf32Le
        | CodepageId::Utf32Be
        | CodepageId::ShiftJisCp932
        | CodepageId::EucJp
        | CodepageId::Gb18030
        | CodepageId::Big5 => None,
    }
}

/// Builds the identity `0x0000..=0x00FF` `ISO-8859-1` BMP lookup table.
#[must_use]
fn build_iso8859_1_bmp() -> [u16; 256] {
    let mut tbl = [0_u16; 256];
    for b in 0_u8..=255_u8 {
        set_u16_slot(&mut tbl, b, u16::from(b));
    }
    tbl
}

/// Decodes a single-byte buffer using `tbl`.
///
/// # Arguments
///
/// * `cp` - Source [`CodepageId`].
/// * `input` - Raw single-byte stream.
/// * `tbl` - 256-entry byte-to-BMP lookup table.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on `UNMAPPED_BMP` under `StrictError`.
fn decode_sbcs(
    cp: CodepageId,
    input: &[u8],
    tbl: &[u16; 256],
    policy: UnmappedCodepagePolicy,
) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    for (idx, &b) in input.iter().enumerate() {
        let bmp = tbl.get(usize::from(b)).copied().unwrap_or(UNMAPPED_BMP);
        if bmp == UNMAPPED_BMP {
            on_decode_unmapped(
                cp,
                idx,
                "unassigned single-byte codepoint",
                policy,
                &mut out,
            )?;
        } else {
            out.push(char::from_u32(u32::from(bmp)).unwrap_or('\u{FFFD}'));
        }
    }
    Ok(out)
}

/// Encodes `input` `UTF-8` characters into a single-byte stream using `tbl`.
///
/// # Arguments
///
/// * `cp` - Destination [`CodepageId`].
/// * `input` - Source `UTF-8` string.
/// * `tbl` - 256-entry byte-to-BMP lookup table.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on unrepresentable scalars under `StrictError`.
fn encode_sbcs(
    cp: CodepageId,
    input: &str,
    tbl: &[u16; 256],
    policy: UnmappedCodepagePolicy,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    for (byte_off, ch) in input.char_indices() {
        let code = u32::from(ch);
        let found = if code <= 0xFFFD {
            let target = u16::try_from(code).unwrap_or(UNMAPPED_BMP);
            (0_u8..=255_u8).find(|&b| tbl.get(usize::from(b)).copied() == Some(target))
        } else {
            None
        };
        if let Some(encoded) = found {
            out.push(encoded);
        } else {
            match policy {
                UnmappedCodepagePolicy::StrictError => {
                    return Err(conv_err(
                        cp,
                        byte_off,
                        "Unicode scalar unrepresentable in target single-byte codepage",
                    ));
                }
                UnmappedCodepagePolicy::Substitute(rep) => {
                    let sub_ascii = ascii_sub_byte(rep);
                    let mapped_sub = (0_u8..=255_u8)
                        .find(|&b| tbl.get(usize::from(b)).copied() == Some(u16::from(sub_ascii)))
                        .unwrap_or(sub_ascii);
                    out.push(mapped_sub);
                }
            }
        }
    }
    Ok(out)
}

/// Decodes and validates a `UTF-8` byte slice under `policy`.
///
/// # Arguments
///
/// * `input` - Raw `UTF-8` bytes.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on invalid `UTF-8` bytes under `StrictError`.
fn decode_utf8(input: &[u8], policy: UnmappedCodepagePolicy) -> Result<String> {
    match std::str::from_utf8(input) {
        Ok(valid) => Ok(String::from(valid)),
        Err(err) => match policy {
            UnmappedCodepagePolicy::StrictError => Err(conv_err(
                CodepageId::Utf8,
                err.valid_up_to(),
                "invalid UTF-8 byte sequence",
            )),
            UnmappedCodepagePolicy::Substitute(rep) => {
                let lossy = String::from_utf8_lossy(input);
                if rep == '\u{FFFD}' {
                    Ok(lossy.into_owned())
                } else {
                    Ok(lossy.replace('\u{FFFD}', &rep.to_string()))
                }
            }
        },
    }
}

/// Decodes `UTF-16BE` or `UTF-16LE` bytes (including surrogate pairs) into `UTF-8`.
///
/// # Arguments
///
/// * `cp` - `CodepageId::Utf16Be` or `CodepageId::Utf16Le`.
/// * `input` - Raw `UTF-16` byte slice.
/// * `big_endian` - `true` for `UTF-16BE`, `false` for `UTF-16LE`.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on odd byte length or unpaired surrogates under `StrictError`.
fn decode_utf16(
    cp: CodepageId,
    input: &[u8],
    big_endian: bool,
    policy: UnmappedCodepagePolicy,
) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0_usize;
    while let Some(&b0) = input.get(idx) {
        let Some(&b1) = input.get(idx + 1) else {
            on_decode_unmapped(
                cp,
                idx,
                "truncated odd-byte UTF-16 trailing unit",
                policy,
                &mut out,
            )?;
            break;
        };
        let u0 = if big_endian {
            u16::from_be_bytes([b0, b1])
        } else {
            u16::from_le_bytes([b0, b1])
        };
        if (0xD800..=0xDBFF).contains(&u0) {
            if let (Some(&b2), Some(&b3)) = (input.get(idx + 2), input.get(idx + 3)) {
                let u1 = if big_endian {
                    u16::from_be_bytes([b2, b3])
                } else {
                    u16::from_le_bytes([b2, b3])
                };
                if (0xDC00..=0xDFFF).contains(&u1) {
                    let hi = u32::from(u0 - 0xD800);
                    let lo = u32::from(u1 - 0xDC00);
                    let scalar = 0x1_0000 + ((hi << 10) | lo);
                    out.push(char::from_u32(scalar).unwrap_or('\u{FFFD}'));
                    idx += 4;
                    continue;
                }
            }
            on_decode_unmapped(cp, idx, "unpaired UTF-16 high surrogate", policy, &mut out)?;
            idx += 2;
        } else if (0xDC00..=0xDFFF).contains(&u0) {
            on_decode_unmapped(cp, idx, "unpaired UTF-16 low surrogate", policy, &mut out)?;
            idx += 2;
        } else {
            out.push(char::from_u32(u32::from(u0)).unwrap_or('\u{FFFD}'));
            idx += 2;
        }
    }
    Ok(out)
}

/// Encodes `input` `UTF-8` text into `UTF-16BE` or `UTF-16LE` bytes.
///
/// # Arguments
///
/// * `input` - Source `UTF-8` string slice.
/// * `big_endian` - `true` for `UTF-16BE`, `false` for `UTF-16LE`.
#[must_use]
fn encode_utf16(input: &str, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 2);
    for unit in input.encode_utf16() {
        let pair = if big_endian {
            unit.to_be_bytes()
        } else {
            unit.to_le_bytes()
        };
        out.extend_from_slice(&pair);
    }
    out
}

/// Decodes `UTF-32BE` or `UTF-32LE` bytes into `UTF-8`.
///
/// # Arguments
///
/// * `cp` - `CodepageId::Utf32Be` or `CodepageId::Utf32Le`.
/// * `input` - Raw `UTF-32` byte slice.
/// * `big_endian` - `true` for `UTF-32BE`, `false` for `UTF-32LE`.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on trailing bytes or invalid scalar values under `StrictError`.
fn decode_utf32(
    cp: CodepageId,
    input: &[u8],
    big_endian: bool,
    policy: UnmappedCodepagePolicy,
) -> Result<String> {
    let mut out = String::with_capacity(input.len() / 2);
    let (chunks, rem) = input.as_chunks::<4>();
    for (chunk_idx, &[b0, b1, b2, b3]) in chunks.iter().enumerate() {
        let idx = chunk_idx * 4;
        let raw = if big_endian {
            u32::from_be_bytes([b0, b1, b2, b3])
        } else {
            u32::from_le_bytes([b0, b1, b2, b3])
        };
        if let Some(ch) = char::from_u32(raw) {
            out.push(ch);
        } else {
            on_decode_unmapped(cp, idx, "invalid UTF-32 Unicode scalar", policy, &mut out)?;
        }
    }
    if !rem.is_empty() {
        on_decode_unmapped(
            cp,
            input.len() - rem.len(),
            "truncated UTF-32 code unit",
            policy,
            &mut out,
        )?;
    }
    Ok(out)
}

/// Encodes `input` `UTF-8` text into `UTF-32BE` or `UTF-32LE` bytes.
///
/// # Arguments
///
/// * `input` - Source `UTF-8` string slice.
/// * `big_endian` - `true` for `UTF-32BE`, `false` for `UTF-32LE`.
#[must_use]
fn encode_utf32(input: &str, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 4);
    for ch in input.chars() {
        let code = u32::from(ch);
        let quad = if big_endian {
            code.to_be_bytes()
        } else {
            code.to_le_bytes()
        };
        out.extend_from_slice(&quad);
    }
    out
}

/// Converts a JIS X 0208 `(ku: 1..=94, ten: 1..=94)` cell to a Unicode BMP scalar.
///
/// # Arguments
///
/// * `ku` - 1-based JIS row (`1..=94`).
/// * `ten` - 1-based JIS cell (`1..=94`).
#[must_use]
fn jis_kuten_to_char(ku: u8, ten: u8) -> Option<char> {
    if ku == 4 && (1..=83).contains(&ten) {
        return char::from_u32(0x3040 + u32::from(ten));
    }
    if ku == 5 && (1..=86).contains(&ten) {
        return char::from_u32(0x30A0 + u32::from(ten));
    }
    if ku == 3 && (16..=25).contains(&ten) {
        return char::from_u32(0xFF10 + u32::from(ten - 16));
    }
    if ku == 3 && (33..=58).contains(&ten) {
        return char::from_u32(0xFF21 + u32::from(ten - 33));
    }
    if ku == 3 && (65..=90).contains(&ten) {
        return char::from_u32(0xFF41 + u32::from(ten - 65));
    }
    let packed = (u16::from(ku) << 8) | u16::from(ten);
    JIS0208_EXTRA_PAIRS
        .iter()
        .find(|&&(k, _)| k == packed)
        .and_then(|&(_, u)| char::from_u32(u32::from(u)))
}

/// Converts a Unicode scalar to its JIS X 0208 `(ku, ten)` cell when representable.
///
/// # Arguments
///
/// * `ch` - Source Unicode character.
#[must_use]
fn char_to_jis_kuten(ch: char) -> Option<(u8, u8)> {
    let u = u32::from(ch);
    if (0x3041..=0x3093).contains(&u) {
        return Some((4, u8::try_from(u - 0x3040).unwrap_or(1)));
    }
    if (0x30A1..=0x30F6).contains(&u) {
        return Some((5, u8::try_from(u - 0x30A0).unwrap_or(1)));
    }
    if (0xFF10..=0xFF19).contains(&u) {
        return Some((3, u8::try_from(16 + (u - 0xFF10)).unwrap_or(16)));
    }
    if (0xFF21..=0xFF3A).contains(&u) {
        return Some((3, u8::try_from(33 + (u - 0xFF21)).unwrap_or(33)));
    }
    if (0xFF41..=0xFF5A).contains(&u) {
        return Some((3, u8::try_from(65 + (u - 0xFF41)).unwrap_or(65)));
    }
    let target = u16::try_from(u).ok()?;
    JIS0208_EXTRA_PAIRS
        .iter()
        .find(|&&(_, bmp)| bmp == target)
        .map(|&(k, _)| {
            (
                u8::try_from(k >> 8).unwrap_or(1),
                u8::try_from(k & 0xFF).unwrap_or(1),
            )
        })
}

/// Maps a `Shift_JIS` 2-byte pair `(lead, trail)` to JIS X 0208 `(ku, ten)`.
///
/// # Arguments
///
/// * `lead` - Lead byte (`0x81..=0x9F` or `0xE0..=0xEF`).
/// * `trail` - Trail byte (`0x40..=0x7E` or `0x80..=0xFC`).
#[must_use]
const fn sjis_pair_to_kuten(lead: u8, trail: u8) -> Option<(u8, u8)> {
    let row_base = if lead >= 0x81 && lead <= 0x9F {
        (lead - 0x81) * 2
    } else if lead >= 0xE0 && lead <= 0xEF {
        (lead - 0xE0 + 31) * 2
    } else {
        return None;
    };
    if trail >= 0x40 && trail <= 0x7E {
        Some((row_base + 1, trail - 0x3F))
    } else if trail >= 0x80 && trail <= 0x9E {
        Some((row_base + 1, trail - 0x40))
    } else if trail >= 0x9F && trail <= 0xFC {
        Some((row_base + 2, trail - 0x9E))
    } else {
        None
    }
}

/// Maps a JIS X 0208 `(ku, ten)` cell (`1..=94`) to a `Shift_JIS` `(lead, trail)` byte pair.
///
/// # Arguments
///
/// * `ku` - 1-based JIS row (`1..=94`).
/// * `ten` - 1-based JIS cell (`1..=94`).
#[must_use]
const fn kuten_to_sjis_pair(ku: u8, ten: u8) -> (u8, u8) {
    let row_pair = (ku - 1) / 2;
    let lead = if row_pair < 31 {
        0x81 + row_pair
    } else {
        0xE0 + (row_pair - 31)
    };
    let trail = if ku % 2 == 1 {
        if ten <= 63 { 0x3F + ten } else { 0x40 + ten }
    } else {
        0x9E + ten
    };
    (lead, trail)
}

/// Decodes `Shift_JIS` / `CP932` bytes into `UTF-8`.
///
/// # Arguments
///
/// * `input` - Raw `Shift_JIS` byte stream.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on invalid or truncated multi-byte sequences under `StrictError`.
fn decode_shift_jis(input: &[u8], policy: UnmappedCodepagePolicy) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0_usize;
    while let Some(&b0) = input.get(idx) {
        if b0 <= 0x7F {
            out.push(char::from(b0));
            idx += 1;
        } else if (0xA1..=0xDF).contains(&b0) {
            let hw = 0xFF61 + u32::from(b0 - 0xA1);
            out.push(char::from_u32(hw).unwrap_or('\u{FFFD}'));
            idx += 1;
        } else if let Some(&b1) = input.get(idx + 1) {
            if let Some((ku, ten)) = sjis_pair_to_kuten(b0, b1)
                && let Some(ch) = jis_kuten_to_char(ku, ten)
            {
                out.push(ch);
                idx += 2;
            } else {
                on_decode_unmapped(
                    CodepageId::ShiftJisCp932,
                    idx,
                    "invalid Shift_JIS byte pair",
                    policy,
                    &mut out,
                )?;
                idx += 2;
            }
        } else {
            on_decode_unmapped(
                CodepageId::ShiftJisCp932,
                idx,
                "truncated Shift_JIS lead byte",
                policy,
                &mut out,
            )?;
            idx += 1;
        }
    }
    Ok(out)
}

/// Encodes `UTF-8` text into `Shift_JIS` / `CP932` bytes.
///
/// # Arguments
///
/// * `input` - Source `UTF-8` string.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on unrepresentable scalars under `StrictError`.
fn encode_shift_jis(input: &str, policy: UnmappedCodepagePolicy) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 2);
    for (off, ch) in input.char_indices() {
        let u = u32::from(ch);
        if u <= 0x7F {
            out.push(u8::try_from(u).unwrap_or(0));
        } else if (0xFF61..=0xFF9F).contains(&u) {
            out.push(u8::try_from(0xA1 + (u - 0xFF61)).unwrap_or(0xA1));
        } else if let Some((ku, ten)) = char_to_jis_kuten(ch) {
            let (lead, trail) = kuten_to_sjis_pair(ku, ten);
            out.extend_from_slice(&[lead, trail]);
        } else {
            match policy {
                UnmappedCodepagePolicy::StrictError => {
                    return Err(conv_err(
                        CodepageId::ShiftJisCp932,
                        off,
                        "character unmapped in Shift_JIS",
                    ));
                }
                UnmappedCodepagePolicy::Substitute(rep) => out.push(ascii_sub_byte(rep)),
            }
        }
    }
    Ok(out)
}

/// Decodes `EUC-JP` bytes into `UTF-8`.
///
/// # Arguments
///
/// * `input` - Raw `EUC-JP` byte stream.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on invalid or truncated `EUC-JP` sequences under `StrictError`.
fn decode_euc_jp(input: &[u8], policy: UnmappedCodepagePolicy) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0_usize;
    while let Some(&b0) = input.get(idx) {
        if b0 <= 0x7F {
            out.push(char::from(b0));
            idx += 1;
        } else if b0 == 0x8E {
            if let Some(&b1) = input.get(idx + 1)
                && (0xA1..=0xDF).contains(&b1)
            {
                out.push(char::from_u32(0xFF61 + u32::from(b1 - 0xA1)).unwrap_or('\u{FFFD}'));
                idx += 2;
            } else {
                on_decode_unmapped(
                    CodepageId::EucJp,
                    idx,
                    "invalid EUC-JP SS2 sequence",
                    policy,
                    &mut out,
                )?;
                idx += 1;
            }
        } else if (0xA1..=0xFE).contains(&b0) {
            if let Some(&b1) = input.get(idx + 1)
                && (0xA1..=0xFE).contains(&b1)
                && let Some(ch) = jis_kuten_to_char(b0 - 0xA0, b1 - 0xA0)
            {
                out.push(ch);
                idx += 2;
            } else {
                on_decode_unmapped(
                    CodepageId::EucJp,
                    idx,
                    "invalid EUC-JP JIS0208 pair",
                    policy,
                    &mut out,
                )?;
                idx += 1;
            }
        } else {
            on_decode_unmapped(
                CodepageId::EucJp,
                idx,
                "invalid EUC-JP lead byte",
                policy,
                &mut out,
            )?;
            idx += 1;
        }
    }
    Ok(out)
}

/// Encodes `UTF-8` text into `EUC-JP` bytes.
///
/// # Arguments
///
/// * `input` - Source `UTF-8` string.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on unrepresentable scalars under `StrictError`.
fn encode_euc_jp(input: &str, policy: UnmappedCodepagePolicy) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 2);
    for (off, ch) in input.char_indices() {
        let u = u32::from(ch);
        if u <= 0x7F {
            out.push(u8::try_from(u).unwrap_or(0));
        } else if (0xFF61..=0xFF9F).contains(&u) {
            out.extend_from_slice(&[0x8E, u8::try_from(0xA1 + (u - 0xFF61)).unwrap_or(0xA1)]);
        } else if let Some((ku, ten)) = char_to_jis_kuten(ch) {
            out.extend_from_slice(&[0xA0 + ku, 0xA0 + ten]);
        } else {
            match policy {
                UnmappedCodepagePolicy::StrictError => {
                    return Err(conv_err(
                        CodepageId::EucJp,
                        off,
                        "character unmapped in EUC-JP",
                    ));
                }
                UnmappedCodepagePolicy::Substitute(rep) => out.push(ascii_sub_byte(rep)),
            }
        }
    }
    Ok(out)
}

/// Decodes `GB18030` (1-byte ASCII, 2-byte GBK subset, and 4-byte linear BMP + astral plane) into `UTF-8`.
///
/// # Arguments
///
/// * `input` - Raw `GB18030` byte stream.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on invalid or truncated sequences under `StrictError`.
fn decode_gb18030(input: &[u8], policy: UnmappedCodepagePolicy) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0_usize;
    while let Some(&b0) = input.get(idx) {
        if b0 <= 0x7F {
            out.push(char::from(b0));
            idx += 1;
        } else if (0x81..=0xFE).contains(&b0)
            && let Some(&b1) = input.get(idx + 1)
        {
            if (0x30..=0x39).contains(&b1) {
                if let (Some(&b2), Some(&b3)) = (input.get(idx + 2), input.get(idx + 3))
                    && (0x81..=0xFE).contains(&b2)
                    && (0x30..=0x39).contains(&b3)
                    && let Some(ch) = gb18030_four_bytes_to_char([b0, b1, b2, b3])
                {
                    out.push(ch);
                    idx += 4;
                } else {
                    on_decode_unmapped(
                        CodepageId::Gb18030,
                        idx,
                        "invalid 4-byte GB18030 sequence",
                        policy,
                        &mut out,
                    )?;
                    idx += 2;
                }
            } else if let Some(ch) = gbk_pair_to_char(b0, b1) {
                out.push(ch);
                idx += 2;
            } else {
                on_decode_unmapped(
                    CodepageId::Gb18030,
                    idx,
                    "unmapped 2-byte GBK pair",
                    policy,
                    &mut out,
                )?;
                idx += 2;
            }
        } else {
            on_decode_unmapped(
                CodepageId::Gb18030,
                idx,
                "truncated or invalid GB18030 byte",
                policy,
                &mut out,
            )?;
            idx += 1;
        }
    }
    Ok(out)
}

/// Encodes arbitrary `UTF-8` text losslessly into `GB18030` (1-byte ASCII, 2-byte GBK, or 4-byte linear Unicode).
///
/// # Arguments
///
/// * `input` - Source `UTF-8` string slice (every Unicode scalar is representable in `GB18030`).
#[must_use]
fn encode_gb18030(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 2);
    for ch in input.chars() {
        let u = u32::from(ch);
        if u <= 0x7F {
            out.push(u8::try_from(u).unwrap_or(0));
        } else if let Some(pair) = char_to_gbk_pair(ch) {
            out.extend_from_slice(&pair);
        } else {
            out.extend_from_slice(&char_to_gb18030_four_bytes(ch));
        }
    }
    out
}

/// Maps a 2-byte `GBK` pair `(b0, b1)` to its BMP Unicode scalar for common Chinese & fullwidth characters.
///
/// # Arguments
///
/// * `b0` - Lead byte (`0x81..=0xFE`).
/// * `b1` - Trail byte (`0x40..=0xFE`, `!= 0x7F`).
#[must_use]
fn gbk_pair_to_char(b0: u8, b1: u8) -> Option<char> {
    if b1 < 0x40 || b1 == 0x7F || b1 == 0xFF {
        return None;
    }
    if b0 == 0xA3 && (0xA1..=0xFE).contains(&b1) {
        return char::from_u32(0xFF01 + u32::from(b1 - 0xA1));
    }
    let packed = (u16::from(b0) << 8) | u16::from(b1);
    GBK_COMMON_PAIRS
        .iter()
        .find(|&&(g, _)| g == packed)
        .and_then(|&(_, u)| char::from_u32(u32::from(u)))
}

/// Maps a Unicode scalar to a 2-byte `GBK` pair when covered by the compact fast table.
///
/// # Arguments
///
/// * `ch` - Source Unicode scalar.
#[must_use]
fn char_to_gbk_pair(ch: char) -> Option<[u8; 2]> {
    let u = u32::from(ch);
    if (0xFF01..=0xFF5E).contains(&u) {
        return Some([0xA3, u8::try_from(0xA1 + (u - 0xFF01)).unwrap_or(0xA1)]);
    }
    let target = u16::try_from(u).ok()?;
    GBK_COMMON_PAIRS
        .iter()
        .find(|&&(_, bmp)| bmp == target)
        .map(|&(g, _)| {
            [
                u8::try_from(g >> 8).unwrap_or(0x81),
                u8::try_from(g & 0xFF).unwrap_or(0x40),
            ]
        })
}

/// Encodes any non-ASCII Unicode scalar into its 4-byte linear `GB18030` representation.
///
/// Astral scalars `U+10000..=U+10FFFF` use the exact GB18030-2005 pointer offset `189_000`;
/// BMP scalars `U+0080..=U+FFFF` map bijectively into pointers `0..=65_407`.
///
/// # Arguments
///
/// * `ch` - Non-ASCII Unicode scalar.
#[must_use]
fn char_to_gb18030_four_bytes(ch: char) -> [u8; 4] {
    let u = u32::from(ch);
    let ptr = if u >= 0x1_0000 {
        189_000 + (u - 0x1_0000)
    } else {
        u.saturating_sub(0x80)
    };
    let b3 = u8::try_from(0x30 + (ptr % 10)).unwrap_or(0x30);
    let r2 = ptr / 10;
    let b2 = u8::try_from(0x81 + (r2 % 126)).unwrap_or(0x81);
    let r1 = r2 / 126;
    let b1 = u8::try_from(0x30 + (r1 % 10)).unwrap_or(0x30);
    let b0 = u8::try_from(0x81 + (r1 / 10)).unwrap_or(0x81);
    [b0, b1, b2, b3]
}

/// Decodes a validated 4-byte `GB18030` sequence `[b0, b1, b2, b3]` into a Unicode scalar.
///
/// # Arguments
///
/// * `quad` - Four validated `GB18030` bytes (`0x81..=0xFE`, `0x30..=0x39`, `0x81..=0xFE`, `0x30..=0x39`).
#[must_use]
fn gb18030_four_bytes_to_char(quad: [u8; 4]) -> Option<char> {
    let [b0, b1, b2, b3] = quad;
    let ptr = u32::from(b0 - 0x81) * 12_600
        + u32::from(b1 - 0x30) * 1_260
        + u32::from(b2 - 0x81) * 10
        + u32::from(b3 - 0x30);
    if (189_000..=1_237_575).contains(&ptr) {
        char::from_u32(0x1_0000 + (ptr - 189_000))
    } else if ptr <= 0xFFFF - 0x80 {
        char::from_u32(0x80 + ptr)
    } else {
        None
    }
}

/// Decodes `Big5` Traditional Chinese bytes into `UTF-8`.
///
/// # Arguments
///
/// * `input` - Raw `Big5` byte stream.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on invalid or truncated `Big5` pairs under `StrictError`.
fn decode_big5(input: &[u8], policy: UnmappedCodepagePolicy) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0_usize;
    while let Some(&b0) = input.get(idx) {
        if b0 <= 0x7F {
            out.push(char::from(b0));
            idx += 1;
        } else if (0xA1..=0xF9).contains(&b0)
            && let Some(&b1) = input.get(idx + 1)
        {
            let packed = (u16::from(b0) << 8) | u16::from(b1);
            if let Some(&(_, bmp)) = BIG5_COMMON_PAIRS.iter().find(|&&(k, _)| k == packed) {
                out.push(char::from_u32(u32::from(bmp)).unwrap_or('\u{FFFD}'));
                idx += 2;
            } else {
                on_decode_unmapped(
                    CodepageId::Big5,
                    idx,
                    "unmapped Big5 byte pair",
                    policy,
                    &mut out,
                )?;
                idx += 2;
            }
        } else {
            on_decode_unmapped(
                CodepageId::Big5,
                idx,
                "truncated or invalid Big5 lead byte",
                policy,
                &mut out,
            )?;
            idx += 1;
        }
    }
    Ok(out)
}

/// Encodes `UTF-8` text into `Big5` bytes.
///
/// # Arguments
///
/// * `input` - Source `UTF-8` string.
/// * `policy` - [`UnmappedCodepagePolicy`].
///
/// # Errors
///
/// Returns [`CoblangError::CodepageConversion`] on unrepresentable scalars under `StrictError`.
fn encode_big5(input: &str, policy: UnmappedCodepagePolicy) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 2);
    for (off, ch) in input.char_indices() {
        let u = u32::from(ch);
        if u <= 0x7F {
            out.push(u8::try_from(u).unwrap_or(0));
        } else if let Ok(bmp) = u16::try_from(u)
            && let Some(&(packed, _)) = BIG5_COMMON_PAIRS.iter().find(|&&(_, v)| v == bmp)
        {
            out.extend_from_slice(&[
                u8::try_from(packed >> 8).unwrap_or(0xA1),
                u8::try_from(packed & 0xFF).unwrap_or(0x40),
            ]);
        } else {
            match policy {
                UnmappedCodepagePolicy::StrictError => {
                    return Err(conv_err(
                        CodepageId::Big5,
                        off,
                        "character unmapped in Big5",
                    ));
                }
                UnmappedCodepagePolicy::Substitute(rep) => out.push(ascii_sub_byte(rep)),
            }
        }
    }
    Ok(out)
}

/// Canonical IBM `CP037` (`CCSID 37`, US/Canada EBCDIC) 256-entry byte-to-BMP lookup table.
const IBM037_TO_BMP: [u16; 256] = [
    0x0000, 0x0001, 0x0002, 0x0003, 0x009C, 0x0009, 0x0086, 0x007F, 0x0097, 0x008D, 0x008E, 0x000B,
    0x000C, 0x000D, 0x000E, 0x000F, 0x0010, 0x0011, 0x0012, 0x0013, 0x009D, 0x0085, 0x0008, 0x0087,
    0x0018, 0x0019, 0x0092, 0x008F, 0x001C, 0x001D, 0x001E, 0x001F, 0x0080, 0x0081, 0x0082, 0x0083,
    0x0084, 0x000A, 0x0017, 0x001B, 0x0088, 0x0089, 0x008A, 0x008B, 0x008C, 0x0005, 0x0006, 0x0007,
    0x0090, 0x0091, 0x0016, 0x0093, 0x0094, 0x0095, 0x0096, 0x0004, 0x0098, 0x0099, 0x009A, 0x009B,
    0x0014, 0x0015, 0x009E, 0x001A, 0x0020, 0x00A0, 0x00E2, 0x00E4, 0x00E0, 0x00E1, 0x00E3, 0x00E5,
    0x00E7, 0x00F1, 0x00A2, 0x002E, 0x003C, 0x0028, 0x002B, 0x007C, 0x0026, 0x00E9, 0x00EA, 0x00EB,
    0x00E8, 0x00ED, 0x00EE, 0x00EF, 0x00EC, 0x00DF, 0x0021, 0x0024, 0x002A, 0x0029, 0x003B, 0x00AC,
    0x002D, 0x002F, 0x00C2, 0x00C4, 0x00C0, 0x00C1, 0x00C3, 0x00C5, 0x00C7, 0x00D1, 0x00A6, 0x002C,
    0x0025, 0x005F, 0x003E, 0x003F, 0x00F8, 0x00C9, 0x00CA, 0x00CB, 0x00C8, 0x00CD, 0x00CE, 0x00CF,
    0x00CC, 0x0060, 0x003A, 0x0023, 0x0040, 0x0027, 0x003D, 0x0022, 0x00D8, 0x0061, 0x0062, 0x0063,
    0x0064, 0x0065, 0x0066, 0x0067, 0x0068, 0x0069, 0x00AB, 0x00BB, 0x00F0, 0x00FD, 0x00FE, 0x00B1,
    0x00B0, 0x006A, 0x006B, 0x006C, 0x006D, 0x006E, 0x006F, 0x0070, 0x0071, 0x0072, 0x00AA, 0x00BA,
    0x00E6, 0x00B8, 0x00C6, 0x00A4, 0x00B5, 0x007E, 0x0073, 0x0074, 0x0075, 0x0076, 0x0077, 0x0078,
    0x0079, 0x007A, 0x00A1, 0x00BF, 0x00D0, 0x00DD, 0x00DE, 0x00AE, 0x005E, 0x00A3, 0x00A5, 0x00B7,
    0x00A9, 0x00A7, 0x00B6, 0x00BC, 0x00BD, 0x00BE, 0x005B, 0x005D, 0x00AF, 0x00A8, 0x00B4, 0x00D7,
    0x007B, 0x0041, 0x0042, 0x0043, 0x0044, 0x0045, 0x0046, 0x0047, 0x0048, 0x0049, 0x00AD, 0x00F4,
    0x00F6, 0x00F2, 0x00F3, 0x00F5, 0x007D, 0x004A, 0x004B, 0x004C, 0x004D, 0x004E, 0x004F, 0x0050,
    0x0051, 0x0052, 0x00B9, 0x00FB, 0x00FC, 0x00F9, 0x00FA, 0x00FF, 0x005C, 0x00F7, 0x0053, 0x0054,
    0x0055, 0x0056, 0x0057, 0x0058, 0x0059, 0x005A, 0x00B2, 0x00D4, 0x00D6, 0x00D2, 0x00D3, 0x00D5,
    0x0030, 0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037, 0x0038, 0x0039, 0x00B3, 0x00DB,
    0x00DC, 0x00D9, 0x00DA, 0x009F,
];

/// `ISO-8859-15` (`Latin-9`) differences from `ISO-8859-1`.
const ISO8859_15_PATCHES: [(u8, u16); 8] = [
    (0xA4, 0x20AC),
    (0xA6, 0x0160),
    (0xA8, 0x0161),
    (0xB4, 0x017D),
    (0xB8, 0x017E),
    (0xBC, 0x0152),
    (0xBD, 0x0153),
    (0xBE, 0x0178),
];

/// `Windows-1252` (`CP1252`) differences from `ISO-8859-1` (`0x80..=0x9F`).
const WINDOWS1252_PATCHES: [(u8, u16); 32] = [
    (0x80, 0x20AC),
    (0x81, UNMAPPED_BMP),
    (0x82, 0x201A),
    (0x83, 0x0192),
    (0x84, 0x201E),
    (0x85, 0x2026),
    (0x86, 0x2020),
    (0x87, 0x2021),
    (0x88, 0x02C6),
    (0x89, 0x2030),
    (0x8A, 0x0160),
    (0x8B, 0x2039),
    (0x8C, 0x0152),
    (0x8D, UNMAPPED_BMP),
    (0x8E, 0x017D),
    (0x8F, UNMAPPED_BMP),
    (0x90, UNMAPPED_BMP),
    (0x91, 0x2018),
    (0x92, 0x2019),
    (0x93, 0x201C),
    (0x94, 0x201D),
    (0x95, 0x2022),
    (0x96, 0x2013),
    (0x97, 0x2014),
    (0x98, 0x02DC),
    (0x99, 0x2122),
    (0x9A, 0x0161),
    (0x9B, 0x203A),
    (0x9C, 0x0153),
    (0x9D, UNMAPPED_BMP),
    (0x9E, 0x017E),
    (0x9F, 0x0178),
];

/// `IBM500` (`CCSID 500`, International EBCDIC) differences from `IBM037`.
const IBM500_PATCHES: [(u8, u16); 7] = [
    (0x4A, 0x005B),
    (0x4F, 0x0021),
    (0x5A, 0x005D),
    (0x5F, 0x005E),
    (0xB0, 0x00A2),
    (0xBA, 0x00AC),
    (0xBB, 0x007C),
];

/// `IBM1047` (`CCSID 1047`, z/OS UNIX Open Systems EBCDIC) differences from `IBM037`.
const IBM1047_PATCHES: [(u8, u16); 8] = [
    (0x15, 0x000A),
    (0x25, 0x0085),
    (0x5F, 0x005E),
    (0xAD, 0x005B),
    (0xB0, 0x00AC),
    (0xBA, 0x00DD),
    (0xBB, 0x00A8),
    (0xBD, 0x005D),
];

/// `IBM273` (`CCSID 273`, Germany/Austria EBCDIC) national-use overrides relative to `IBM037`.
const IBM273_PATCHES: [(u8, u16); 13] = [
    (0x4A, 0x00C4),
    (0x4F, 0x0021),
    (0x5A, 0x00DC),
    (0x5F, 0x005E),
    (0x63, 0x005B),
    (0x6A, 0x00D6),
    (0x7C, 0x00A7),
    (0xA1, 0x00DF),
    (0xB5, 0x0040),
    (0xC0, 0x00E4),
    (0xCC, 0x007B),
    (0xD0, 0x00FC),
    (0xE0, 0x00F6),
];

/// `IBM277` (`CCSID 277`, Denmark/Norway EBCDIC) national-use overrides relative to `IBM037`.
const IBM277_PATCHES: [(u8, u16); 10] = [
    (0x4A, 0x0023),
    (0x5A, 0x00A4),
    (0x5B, 0x00C5),
    (0x6A, 0x00F8),
    (0x7B, 0x00C6),
    (0x7C, 0x00D8),
    (0x80, 0x0040),
    (0xC0, 0x00E6),
    (0xD0, 0x00E5),
    (0xE0, 0x005C),
];

/// `IBM278` (`CCSID 278`, Finland/Sweden EBCDIC) national-use overrides relative to `IBM037`.
const IBM278_PATCHES: [(u8, u16); 11] = [
    (0x4A, 0x00A7),
    (0x5A, 0x00A4),
    (0x5B, 0x00C5),
    (0x6A, 0x00F6),
    (0x7B, 0x00C4),
    (0x7C, 0x00D6),
    (0xC0, 0x00E4),
    (0xD0, 0x00E5),
    (0xE0, 0x00C9),
    (0xEC, 0x0040),
    (0xFC, 0x005B),
];

/// `IBM280` (`CCSID 280`, Italy EBCDIC) national-use overrides relative to `IBM037`.
const IBM280_PATCHES: [(u8, u16); 12] = [
    (0x4A, 0x00B0),
    (0x5A, 0x00E9),
    (0x5B, 0x00A3),
    (0x6A, 0x00F9),
    (0x7B, 0x00A7),
    (0x7C, 0x00F2),
    (0xA1, 0x00EC),
    (0xB1, 0x0023),
    (0xB5, 0x0040),
    (0xC0, 0x00E0),
    (0xD0, 0x00E8),
    (0xE0, 0x00E7),
];

/// `IBM284` (`CCSID 284`, Spain/Latin America EBCDIC) national-use overrides relative to `IBM037`.
const IBM284_PATCHES: [(u8, u16); 8] = [
    (0x4A, 0x005B),
    (0x4F, 0x007C),
    (0x5A, 0x005D),
    (0x69, 0x0023),
    (0x6A, 0x00F1),
    (0x7B, 0x00D1),
    (0xBA, 0x00AC),
    (0xBB, 0x00A6),
];

/// `IBM285` (`CCSID 285`, United Kingdom EBCDIC) national-use overrides relative to `IBM037`.
const IBM285_PATCHES: [(u8, u16); 6] = [
    (0x4A, 0x0024),
    (0x5B, 0x00A3),
    (0x5F, 0x00AC),
    (0xB0, 0x00A2),
    (0xB1, 0x005B),
    (0xBA, 0x005E),
];

/// `IBM297` (`CCSID 297`, France EBCDIC) national-use overrides relative to `IBM037`.
const IBM297_PATCHES: [(u8, u16); 12] = [
    (0x44, 0x0040),
    (0x4A, 0x00B0),
    (0x5A, 0x00A7),
    (0x5B, 0x0024),
    (0x6A, 0x00F9),
    (0x7B, 0x00A3),
    (0x7C, 0x00E0),
    (0xA0, 0x007B),
    (0xA1, 0x00A8),
    (0xC0, 0x00E9),
    (0xD0, 0x00E8),
    (0xE0, 0x00E7),
];

/// `ISO-8859-2` (`Latin-2`) high-half (`0x80..=0xFF`) BMP mapping table.
const ISO8859_2_HIGH_BMP: [u16; 128] = [
    0x0080, 0x0081, 0x0082, 0x0083, 0x0084, 0x0085, 0x0086, 0x0087, 0x0088, 0x0089, 0x008A, 0x008B,
    0x008C, 0x008D, 0x008E, 0x008F, 0x0090, 0x0091, 0x0092, 0x0093, 0x0094, 0x0095, 0x0096, 0x0097,
    0x0098, 0x0099, 0x009A, 0x009B, 0x009C, 0x009D, 0x009E, 0x009F, 0x00A0, 0x0104, 0x02D8, 0x0141,
    0x00A4, 0x013D, 0x015A, 0x00A7, 0x00A8, 0x0160, 0x015E, 0x0164, 0x0179, 0x00AD, 0x017D, 0x017B,
    0x00B0, 0x0105, 0x02DB, 0x0142, 0x00B4, 0x013E, 0x015B, 0x02C7, 0x00B8, 0x0161, 0x015F, 0x0165,
    0x017A, 0x02DD, 0x017E, 0x017C, 0x0154, 0x00C1, 0x00C2, 0x0102, 0x00C4, 0x0139, 0x0106, 0x00C7,
    0x010C, 0x00C9, 0x0118, 0x00CB, 0x011A, 0x00CD, 0x00CE, 0x010E, 0x0110, 0x0143, 0x0147, 0x00D3,
    0x00D4, 0x0150, 0x00D6, 0x00D7, 0x0158, 0x016E, 0x00DA, 0x0170, 0x00DC, 0x00DD, 0x0162, 0x00DF,
    0x0155, 0x00E1, 0x00E2, 0x0103, 0x00E4, 0x013A, 0x0107, 0x00E7, 0x010D, 0x00E9, 0x0119, 0x00EB,
    0x011B, 0x00ED, 0x00EE, 0x010F, 0x0111, 0x0144, 0x0148, 0x00F3, 0x00F4, 0x0151, 0x00F6, 0x00F7,
    0x0159, 0x016F, 0x00FA, 0x0171, 0x00FC, 0x00FD, 0x0163, 0x02D9,
];

/// IBM PC `CP437` (`CCSID 437`) high-half (`0x80..=0xFF`) BMP mapping table.
const CP437_HIGH_BMP: [u16; 128] = [
    0x00C7, 0x00FC, 0x00E9, 0x00E2, 0x00E4, 0x00E0, 0x00E5, 0x00E7, 0x00EA, 0x00EB, 0x00E8, 0x00EF,
    0x00EE, 0x00EC, 0x00C4, 0x00C5, 0x00C9, 0x00E6, 0x00C6, 0x00F4, 0x00F6, 0x00F2, 0x00FB, 0x00F9,
    0x00FF, 0x00D6, 0x00DC, 0x00A2, 0x00A3, 0x00A5, 0x20A7, 0x0192, 0x00E1, 0x00ED, 0x00F3, 0x00FA,
    0x00F1, 0x00D1, 0x00AA, 0x00BA, 0x00BF, 0x2310, 0x00AC, 0x00BD, 0x00BC, 0x00A1, 0x00AB, 0x00BB,
    0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x2561, 0x2562, 0x2556, 0x2555, 0x2563, 0x2551, 0x2557,
    0x255D, 0x255C, 0x255B, 0x2510, 0x2514, 0x2534, 0x252C, 0x251C, 0x2500, 0x253C, 0x255E, 0x255F,
    0x255A, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256C, 0x2567, 0x2568, 0x2564, 0x2565, 0x2559,
    0x2558, 0x2552, 0x2553, 0x256B, 0x256A, 0x2518, 0x250C, 0x2588, 0x2584, 0x258C, 0x2590, 0x2580,
    0x03B1, 0x00DF, 0x0393, 0x03C0, 0x03A3, 0x03C3, 0x00B5, 0x03C4, 0x03A6, 0x0398, 0x03A9, 0x03B4,
    0x221E, 0x03C6, 0x03B5, 0x2229, 0x2261, 0x00B1, 0x2265, 0x2264, 0x2320, 0x2321, 0x00F7, 0x2248,
    0x00B0, 0x2219, 0x00B7, 0x221A, 0x207F, 0x00B2, 0x25A0, 0x00A0,
];

/// DOS Multilingual `CP850` (`CCSID 850`) high-half (`0x80..=0xFF`) BMP mapping table.
const CP850_HIGH_BMP: [u16; 128] = [
    0x00C7, 0x00FC, 0x00E9, 0x00E2, 0x00E4, 0x00E0, 0x00E5, 0x00E7, 0x00EA, 0x00EB, 0x00E8, 0x00EF,
    0x00EE, 0x00EC, 0x00C4, 0x00C5, 0x00C9, 0x00E6, 0x00C6, 0x00F4, 0x00F6, 0x00F2, 0x00FB, 0x00F9,
    0x00FF, 0x00D6, 0x00DC, 0x00F8, 0x00A3, 0x00D8, 0x00D7, 0x0192, 0x00E1, 0x00ED, 0x00F3, 0x00FA,
    0x00F1, 0x00D1, 0x00AA, 0x00BA, 0x00BF, 0x00AE, 0x00AC, 0x00BD, 0x00BC, 0x00A1, 0x00AB, 0x00BB,
    0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x00C1, 0x00C2, 0x00C0, 0x00A9, 0x2563, 0x2551, 0x2557,
    0x255D, 0x00A2, 0x00A5, 0x2510, 0x2514, 0x2534, 0x252C, 0x251C, 0x2500, 0x253C, 0x00E3, 0x00C3,
    0x255A, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256C, 0x00A4, 0x00F0, 0x00D0, 0x00CA, 0x00CB,
    0x00C8, 0x0131, 0x00CD, 0x00CE, 0x00CF, 0x2518, 0x250C, 0x2588, 0x2584, 0x00A6, 0x00CC, 0x2580,
    0x00D3, 0x00DF, 0x00D4, 0x00D2, 0x00F5, 0x00D5, 0x00B5, 0x00FE, 0x00DE, 0x00DA, 0x00DB, 0x00D9,
    0x00FD, 0x00DD, 0x00AF, 0x00B4, 0x00AD, 0x00B1, 0x2017, 0x00BE, 0x00B6, 0x00A7, 0x00F7, 0x00B8,
    0x00B0, 0x00A8, 0x00B7, 0x00B9, 0x00B3, 0x00B2, 0x25A0, 0x00A0,
];

/// Representative JIS X 0208 `(ku * 256 + ten, unicode_bmp)` punctuation and Kanji pairs for `Shift_JIS` & `EUC-JP`.
const JIS0208_EXTRA_PAIRS: &[(u16, u16)] = &[
    (256 + 1, 0x3000),
    (256 + 2, 0x3001),
    (256 + 3, 0x3002),
    (256 + 28, 0x30FC),
    (256 + 79, 0x00A5),
    (17 * 256 + 63, 0x5186),
    (21 * 256 + 94, 0x4EAC),
    (34 * 256 + 65, 0x6F22),
    (28 * 256 + 90, 0x5B57),
    (38 * 256 + 60, 0x65E5),
    (43 * 256 + 60, 0x672C),
    (37 * 256 + 76, 0x6771),
    (25 * 256 + 93, 0x53E3),
    (26 * 256 + 34, 0x5EA7),
    (64 * 256 + 1, 0x7199),
];

/// Representative 2-byte `GBK` `(lead << 8 | trail, unicode_bmp)` pairs for `GB18030`.
const GBK_COMMON_PAIRS: &[(u16, u16)] = &[
    (0xA1A1, 0x3000),
    (0xA1A3, 0x3002),
    (0xA2E3, 0x20AC),
    (0xC4E3, 0x4F60),
    (0xBAC3, 0x597D),
    (0xCAC0, 0x4E16),
    (0xBDE7, 0x754C),
    (0xD6D0, 0x4E2D),
    (0xCEC4, 0x6587),
    (0xD2F8, 0x94F6),
    (0xD0D0, 0x884C),
];

/// Representative 2-byte `Big5` `(lead << 8 | trail, unicode_bmp)` pairs.
const BIG5_COMMON_PAIRS: &[(u16, u16)] = &[
    (0xA140, 0x3000),
    (0xA141, 0xFF0C),
    (0xA143, 0x3002),
    (0xA3E1, 0x20AC),
    (0xA4A4, 0x4E2D),
    (0xA4E5, 0x6587),
    (0xBFE8, 0x9280),
    (0xA6E6, 0x884C),
    (0xACD3, 0x5E33),
    (0xA4E1, 0x6236),
    (0xB4FA, 0x6E2C),
    (0xB8D5, 0x8A66),
];
