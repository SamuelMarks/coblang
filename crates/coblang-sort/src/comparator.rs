//! Multi-key COBOL `SORT` and `MERGE` record comparator supporting custom `ALPHABET`
//! collation, algebraic decimal/binary/float keys, and `WITH DUPLICATES IN ORDER`.

use core::cmp::Ordering;

use coblang_common::{CoblangError, Result};
use coblang_decimal::{
    BinaryLayout, BinarySignMode, Decimal64Bid, Decimal128Bid, FixedDecimal, FloatBinary128,
    PackedKind, PackedLayout, RoundingMode, SignPlacement, ZonedLayout, decode_binary,
    decode_comp1_ne, decode_comp2_ne, decode_packed, decode_zoned,
};

use crate::alphabet::AlphabetTable;

/// Key ordering direction in `ON {ASCENDING | DESCENDING} KEY` clauses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyDirection {
    /// Smaller key values precede larger key values (`ASCENDING KEY`).
    Ascending,
    /// Larger key values precede smaller key values (`DESCENDING KEY`).
    Descending,
}

impl KeyDirection {
    /// Returns the opposite [`KeyDirection`].
    #[must_use]
    pub const fn reverse(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }

    /// Applies `self` to a raw ascending [`Ordering`], reversing it for [`Self::Descending`].
    ///
    /// # Arguments
    ///
    /// * `ord` - Raw ascending comparison result.
    #[must_use]
    pub const fn apply(self, ord: Ordering) -> Ordering {
        match self {
            Self::Ascending => ord,
            Self::Descending => ord.reverse(),
        }
    }
}

/// Duplicate-key stability policy (`WITH DUPLICATES IN ORDER` vs implementation-defined).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DuplicatesOrder {
    /// Duplicate-key relative ordering is unconstrained (`WITH DUPLICATES` omitted).
    #[default]
    Arbitrary,
    /// Equal-key records strictly preserve chronological input sequence (`WITH DUPLICATES IN ORDER`).
    InOrder,
}

impl DuplicatesOrder {
    /// Returns `true` when `self` is [`Self::InOrder`].
    #[must_use]
    pub const fn is_in_order(self) -> bool {
        matches!(self, Self::InOrder)
    }
}

/// Physical storage category and codec layout of an individual `SORT` / `MERGE` key field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortKeyType {
    /// Single-byte character, group, or edited field collated bytewise via [`AlphabetTable`].
    Alphanumeric {
        /// Space pad byte (`0x20` ASCII or `0x40` EBCDIC) supplied when a variable-length record is shorter than the key end.
        space_byte: u8,
    },
    /// `USAGE NATIONAL` (`UTF-16BE`) field compared by 16-bit big-endian code units (`0x0020` pad).
    NationalUtf16Be,
    /// `USAGE DISPLAY` zoned decimal field (`PIC [S]9...`) compared algebraically.
    Zoned(ZonedLayout),
    /// `PACKED-DECIMAL` (`COMP-3`) or unsigned `COMP-6` BCD field compared algebraically.
    Packed(PackedLayout),
    /// `BINARY` / `COMP` / `COMP-4` / `COMP-5` / `COMP-X` (`1..=16` bytes) compared algebraically.
    Binary(BinaryLayout),
    /// 4-byte native-endian IEEE 754 `COMP-1` (`f32`) compared algebraically.
    FloatShort,
    /// 8-byte native-endian IEEE 754 `COMP-2` (`f64`) compared algebraically.
    FloatLong,
    /// 16-byte native-endian IEEE 754 `FLOAT-EXTENDED` (`binary128`) compared algebraically.
    FloatExtended,
    /// 8-byte native-endian IEEE 754-2008 `FLOAT-DECIMAL-16` (`BID64`) compared algebraically.
    FloatDecimal16,
    /// 16-byte native-endian IEEE 754-2008 `FLOAT-DECIMAL-34` (`BID128`) compared algebraically.
    FloatDecimal34,
}

impl SortKeyType {
    /// Convenience constructor for ASCII-padded (`0x20`) alphanumeric/group keys.
    #[must_use]
    pub const fn alphanumeric_ascii() -> Self {
        Self::Alphanumeric { space_byte: b' ' }
    }

    /// Convenience constructor for EBCDIC-padded (`0x40`) alphanumeric/group keys.
    #[must_use]
    pub const fn alphanumeric_ebcdic() -> Self {
        Self::Alphanumeric { space_byte: 0x40 }
    }
}

/// Validated byte-range and codec descriptor for a single key in a `SORT` or `MERGE` statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SortKeySpec {
    /// Zero-based byte offset of the key within the `SD` / table record.
    offset: usize,
    /// Non-zero byte length of the key field.
    length: usize,
    /// `ASCENDING` vs `DESCENDING` direction for this key.
    direction: KeyDirection,
    /// Physical storage codec / collation category for this key.
    key_type: SortKeyType,
}

impl SortKeySpec {
    /// Validates and constructs a [`SortKeySpec`].
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset within each record.
    /// * `length` - Key byte width (`>= 1`, matching the codec's exact width for numeric/national types).
    /// * `direction` - [`KeyDirection::Ascending`] or [`KeyDirection::Descending`].
    /// * `key_type` - [`SortKeyType`] governing comparison semantics.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `length == 0`, `offset + length` overflows `usize`,
    /// or `length` violates the storage width invariant of `key_type`.
    pub fn try_new(
        offset: usize,
        length: usize,
        direction: KeyDirection,
        key_type: SortKeyType,
    ) -> Result<Self> {
        if length == 0 {
            return Err(CoblangError::SortMerge {
                message: String::from("SORT/MERGE key byte length must be >= 1"),
            });
        }
        if offset.checked_add(length).is_none() {
            return Err(CoblangError::SortMerge {
                message: format!("SORT/MERGE key range {offset}+{length} overflows usize"),
            });
        }
        validate_key_type_length(length, key_type)?;
        Ok(Self {
            offset,
            length,
            direction,
            key_type,
        })
    }

    /// Returns the zero-based byte offset of this key within a record.
    #[must_use]
    pub const fn offset(&self) -> usize {
        self.offset
    }

    /// Returns the validated non-zero byte length of this key.
    #[must_use]
    pub const fn length(&self) -> usize {
        self.length
    }

    /// Returns the [`KeyDirection`] (`Ascending` or `Descending`) of this key.
    #[must_use]
    pub const fn direction(&self) -> KeyDirection {
        self.direction
    }

    /// Returns the [`SortKeyType`] of this key.
    #[must_use]
    pub const fn key_type(&self) -> SortKeyType {
        self.key_type
    }
}

/// Indicates whether a record's precomputed 64-bit primary-key prefix can participate in register comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastPrefixValidity {
    /// `key_prefix_be` accurately represents the primary key's leading bytes in big-endian collation order.
    Valid,
    /// Record requires full [`SortComparator`] evaluation (non-digit zoned bytes, short record, or unsupported codec).
    Fallback,
}

/// Precomputed primary-key prefix extractor accelerating in-memory [`crate::session::RecordArena`] sorting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryKeyFastPrefix {
    /// Native-ASCII bytewise alphanumeric primary key (`PIC X(n)` or group).
    NativeAlphanumeric {
        /// Zero-based byte offset of the primary key.
        offset: usize,
        /// Declared byte length of the primary key (`>= 1`).
        length: usize,
        /// Space pad byte (`0x20` or `0x40`) for short variable-length records.
        space_byte: u8,
        /// Primary key sort direction (`Ascending` or `Descending`).
        direction: KeyDirection,
        /// `true` when `keys.len() == 1 && length <= 8` (prefix comparison completely decides key order).
        exhaustive: bool,
    },
    /// Unsigned `USAGE DISPLAY` zoned decimal primary key (`PIC 9(n)`).
    UnsignedAsciiZoned {
        /// Zero-based byte offset of the primary key.
        offset: usize,
        /// Declared byte length of the primary key (`1..=38`).
        length: usize,
        /// Primary key sort direction (`Ascending` or `Descending`).
        direction: KeyDirection,
        /// `true` when `keys.len() == 1 && length <= 8` (prefix comparison completely decides key order for valid ASCII digits).
        exhaustive: bool,
    },
    /// Primary key uses custom `ALPHABET`, signed/packed/binary/float/national codec; defer to full comparator.
    Unsupported,
}

impl PrimaryKeyFastPrefix {
    /// Compiles a [`PrimaryKeyFastPrefix`] plan from the primary [`SortKeySpec`], single-key status, and [`AlphabetTable`].
    ///
    /// # Arguments
    ///
    /// * `primary` - Primary (`keys[0]`) key specification.
    /// * `is_single_key` - `true` when the `SORT` has exactly one key (`keys.len() == 1`).
    /// * `alphabet` - Active [`AlphabetTable`].
    #[must_use]
    pub fn compile(primary: &SortKeySpec, is_single_key: bool, alphabet: &AlphabetTable) -> Self {
        match primary.key_type {
            SortKeyType::Alphanumeric { space_byte } if alphabet.is_native_identity() => {
                Self::NativeAlphanumeric {
                    offset: primary.offset,
                    length: primary.length,
                    space_byte,
                    direction: primary.direction,
                    exhaustive: is_single_key && primary.length <= 8,
                }
            }
            SortKeyType::Zoned(layout) if layout.sign == SignPlacement::Unsigned => {
                Self::UnsignedAsciiZoned {
                    offset: primary.offset,
                    length: primary.length,
                    direction: primary.direction,
                    exhaustive: is_single_key && primary.length <= 8,
                }
            }
            SortKeyType::Alphanumeric { .. }
            | SortKeyType::NationalUtf16Be
            | SortKeyType::Zoned(_)
            | SortKeyType::Packed(_)
            | SortKeyType::Binary(_)
            | SortKeyType::FloatShort
            | SortKeyType::FloatLong
            | SortKeyType::FloatExtended
            | SortKeyType::FloatDecimal16
            | SortKeyType::FloatDecimal34 => Self::Unsupported,
        }
    }

    /// Returns `true` when an equal `(Valid, Valid)` 8-byte prefix guarantees full key equality across all sort keys.
    #[must_use]
    pub const fn is_exhaustive(self) -> bool {
        match self {
            Self::NativeAlphanumeric { exhaustive, .. }
            | Self::UnsignedAsciiZoned { exhaustive, .. } => exhaustive,
            Self::Unsupported => false,
        }
    }

    /// Extracts `(FastPrefixValidity, key_prefix_be)` from `record` in big-endian collation order (`!raw` for `Descending`).
    ///
    /// # Arguments
    ///
    /// * `record` - Raw released `SD` record payload.
    #[must_use]
    pub fn extract(self, record: &[u8]) -> (FastPrefixValidity, u64) {
        match self {
            Self::Unsupported => (FastPrefixValidity::Fallback, 0),
            Self::NativeAlphanumeric {
                offset,
                length,
                space_byte,
                direction,
                ..
            } => {
                let take_n = length.min(8);
                let mut bytes = [0_u8; 8];
                for (pos, dst) in bytes.iter_mut().take(take_n).enumerate() {
                    *dst = record.get(offset + pos).copied().unwrap_or(space_byte);
                }
                let raw = u64::from_be_bytes(bytes);
                let directed = match direction {
                    KeyDirection::Ascending => raw,
                    KeyDirection::Descending => !raw,
                };
                (FastPrefixValidity::Valid, directed)
            }
            Self::UnsignedAsciiZoned {
                offset,
                length,
                direction,
                ..
            } => {
                let Some(key_slice) = record.get(offset..offset + length) else {
                    return (FastPrefixValidity::Fallback, 0);
                };
                if !key_slice.iter().all(u8::is_ascii_digit) {
                    return (FastPrefixValidity::Fallback, 0);
                }
                let mut bytes = [0_u8; 8];
                for (dst, &src) in bytes.iter_mut().zip(key_slice.iter()) {
                    *dst = src;
                }
                let raw = u64::from_be_bytes(bytes);
                let directed = match direction {
                    KeyDirection::Ascending => raw,
                    KeyDirection::Descending => !raw,
                };
                (FastPrefixValidity::Valid, directed)
            }
        }
    }
}

/// Maximum number of leading sort keys compiled into [`CompositeKeyFastPrefix`].
const MAX_COMPOSITE_PREFIX_SEGMENTS: usize = 4;

/// Normalized byte width emitted by a `COMP-3` / unsigned zoned decimal prefix segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackedPrefixWidth {
    /// 4-byte unsigned order-preserving word (`1..=9` decimal digits; `|v| < 10^9 < 2^31`).
    FourBytes,
    /// 8-byte unsigned order-preserving word (`10..=18` decimal digits; `|v| < 10^18 < 2^63`).
    EightBytes,
}

impl PackedPrefixWidth {
    /// Returns the encoded byte width (`4` or `8`).
    #[must_use]
    pub const fn byte_len(self) -> usize {
        match self {
            Self::FourBytes => 4,
            Self::EightBytes => 8,
        }
    }
}

/// Decodes a valid `<= 18`-digit `COMP-3` / `COMP-6` slice directly into a signed `i64` (`-0` normalized to `0`).
///
/// # Arguments
///
/// * `bytes` - Raw `COMP-3` / `COMP-6` storage bytes.
/// * `layout` - [`PackedLayout`] (`digits <= 18`).
#[must_use]
pub fn try_decode_packed_i64(bytes: &[u8], layout: PackedLayout) -> Option<i64> {
    let expected = layout.byte_len();
    if bytes.len() != expected {
        return None;
    }
    let digits = layout.digits.get();
    let mut mag = 0_i64;
    let is_neg = match layout.kind {
        PackedKind::Comp6Unsigned => {
            let skip_first_hi = (digits & 1) == 1;
            for (idx, &b) in bytes.iter().enumerate() {
                let hi = b >> 4;
                let lo = b & 0x0F;
                if hi > 9 || lo > 9 {
                    return None;
                }
                if !(idx == 0 && skip_first_hi) {
                    mag = mag * 10 + i64::from(hi);
                }
                mag = mag * 10 + i64::from(lo);
            }
            false
        }
        PackedKind::Comp3Signed | PackedKind::Comp3Unsigned => {
            let skip_first_hi = (digits & 1) == 0;
            let last_idx = expected - 1;
            let mut neg_flag = false;
            for (idx, &b) in bytes.iter().enumerate() {
                let hi = b >> 4;
                let lo = b & 0x0F;
                if idx < last_idx {
                    if hi > 9 || lo > 9 {
                        return None;
                    }
                    if !(idx == 0 && skip_first_hi) {
                        mag = mag * 10 + i64::from(hi);
                    }
                    mag = mag * 10 + i64::from(lo);
                } else {
                    if hi > 9 || lo < 0x0A {
                        return None;
                    }
                    mag = mag * 10 + i64::from(hi);
                    neg_flag = layout.kind.is_signed() && matches!(lo, 0x0B | 0x0D);
                }
            }
            neg_flag
        }
    };
    Some(if is_neg && mag != 0 { -mag } else { mag })
}

/// Decodes a `1..=8`-byte `BINARY` / `COMP` / `COMP-5` slice into `(compact_ordered_u64, full_64bit_ordered_u64)`.
///
/// # Arguments
///
/// * `bytes` - Raw binary storage slice.
/// * `layout` - [`BinaryLayout`] (`byte_width` in `1..=8`).
#[must_use]
pub fn try_decode_binary_ord_u64(bytes: &[u8], layout: BinaryLayout) -> Option<(u64, u64)> {
    let width = usize::from(layout.byte_width);
    if bytes.len() != width {
        return None;
    }
    let is_le = layout.byte_order.is_little_endian();
    let msb = if is_le {
        bytes.last().copied().unwrap_or(0)
    } else {
        bytes.first().copied().unwrap_or(0)
    };
    let neg_ext = layout.sign == BinarySignMode::Signed && (msb & 0x80) != 0;
    let fill = if neg_ext { 0xFF_u8 } else { 0x00_u8 };
    let mut raw8 = [fill; 8];
    if is_le {
        raw8.get_mut(..width)
            .unwrap_or(&mut [])
            .copy_from_slice(bytes);
    } else {
        raw8.get_mut(8 - width..)
            .unwrap_or(&mut [])
            .copy_from_slice(bytes);
    }
    let raw_u64 = if is_le {
        u64::from_le_bytes(raw8)
    } else {
        u64::from_be_bytes(raw8)
    };
    let full_ord = if layout.sign == BinarySignMode::Signed {
        raw_u64 ^ (1_u64 << 63)
    } else {
        raw_u64
    };
    let compact_ord = if layout.sign == BinarySignMode::Signed {
        let sign_bit = 1_u64 << (width * 8 - 1);
        raw_u64 ^ sign_bit
    } else {
        raw_u64
    };
    Some((compact_ord, full_ord))
}

/// Single compiled segment inside a [`CompositeKeyFastPrefix`] (`1..=16` bytes total).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompositePrefixSegment {
    /// Native or `ALPHABET`-ranked single-byte alphanumeric prefix (`emit_len` in `1..=16`).
    Alphanumeric {
        /// Zero-based record byte offset.
        offset: usize,
        /// Emitted normalized byte count (`1..=16`).
        emit_len: u8,
        /// Space pad byte (`0x20` or `0x40`) for short variable-length records.
        space_byte: u8,
        /// Key ordering direction.
        direction: KeyDirection,
        /// `true` when `alphabet` is the native identity table (`0..=255`).
        native_identity: bool,
    },
    /// Signed or unsigned `COMP-3` / `COMP-6` key (`digits <= 18`) normalized into `4` or `8` bytes.
    PackedComp3 {
        /// Zero-based record byte offset.
        offset: usize,
        /// Physical BCD layout (`digits <= 18`).
        layout: PackedLayout,
        /// Normalized byte width (`4` or `8`).
        width: PackedPrefixWidth,
        /// Key ordering direction.
        direction: KeyDirection,
    },
    /// Signed or unsigned `BINARY` / `COMP` / `COMP-5` key (`byte_width` in `1..=8`) normalized into `byte_width` bytes.
    BinaryInt {
        /// Zero-based record byte offset.
        offset: usize,
        /// Physical binary layout (`1..=8` bytes).
        layout: BinaryLayout,
        /// Key ordering direction.
        direction: KeyDirection,
    },
    /// Unsigned ASCII zoned decimal (`PIC 9(1..18)`) normalized into `4` or `8` bytes.
    UnsignedAsciiZoned {
        /// Zero-based record byte offset.
        offset: usize,
        /// Declared byte length (`1..=18`).
        length: usize,
        /// Normalized byte width (`4` or `8`).
        width: PackedPrefixWidth,
        /// Key ordering direction.
        direction: KeyDirection,
    },
}

/// Writes `src_bytes` into `out[cursor..cursor + src_bytes.len()]`, inverting bits when `Descending`.
///
/// # Arguments
///
/// * `out` - 16-byte composite prefix buffer.
/// * `cursor` - Current write offset (`0..16`).
/// * `src_bytes` - Normalized ascending big-endian bytes.
/// * `direction` - Key direction (`Descending` applies bitwise `!`).
fn write_directed_prefix_bytes(
    out: &mut [u8; 16],
    cursor: &mut usize,
    src_bytes: &[u8],
    direction: KeyDirection,
) {
    let dst = out
        .get_mut(*cursor..*cursor + src_bytes.len())
        .unwrap_or(&mut []);
    for (slot, &b) in dst.iter_mut().zip(src_bytes.iter()) {
        *slot = match direction {
            KeyDirection::Ascending => b,
            KeyDirection::Descending => !b,
        };
    }
    *cursor += src_bytes.len();
}

/// Encodes a signed `i64` (`|val| < 10^18`) into `out` as a `4`- or `8`-byte unsigned order-preserving integer.
///
/// # Arguments
///
/// * `out` - 16-byte composite prefix buffer.
/// * `cursor` - Current write offset.
/// * `val` - Decoded signed integer (`|val| < 10^9` when `FourBytes`).
/// * `width` - [`PackedPrefixWidth`].
/// * `direction` - Key direction.
fn write_signed_i64_prefix(
    out: &mut [u8; 16],
    cursor: &mut usize,
    val: i64,
    width: PackedPrefixWidth,
    direction: KeyDirection,
) {
    match width {
        PackedPrefixWidth::FourBytes => {
            let v32 = i32::try_from(val).unwrap_or(0).cast_unsigned() ^ 0x8000_0000;
            write_directed_prefix_bytes(out, cursor, &v32.to_be_bytes(), direction);
        }
        PackedPrefixWidth::EightBytes => {
            let v64 = val.cast_unsigned() ^ (1_u64 << 63);
            write_directed_prefix_bytes(out, cursor, &v64.to_be_bytes(), direction);
        }
    }
}

/// Compiled 128-bit (`(u64, u64)`) composite sort-key prefix extractor covering `1..=4` leading keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositeKeyFastPrefix {
    /// Ordered normalized prefix segments packing up to 16 big-endian bytes.
    segments: Vec<CompositePrefixSegment>,
    /// `true` when encoded prefix bytes spill into the lower 64-bit word (`bytes 8..16`).
    uses_low_word: bool,
    /// `true` when all `SortKeySpec` keys are losslessly decided by the 16-byte prefix.
    exhaustive: bool,
    /// Index of the first `SortKeySpec` not completely encoded into the 16-byte prefix.
    first_uncovered_key: usize,
}

impl CompositeKeyFastPrefix {
    /// Compiles up to 4 leading `Alphanumeric`, `COMP-3`, `COMP-5`/`BINARY`, and unsigned zoned keys
    /// into a 128-bit order-preserving prefix plan.
    ///
    /// # Arguments
    ///
    /// * `keys` - Ordered major-to-minor [`SortKeySpec`] slice.
    /// * `alphabet` - Active [`AlphabetTable`].
    #[must_use]
    pub fn compile(keys: &[SortKeySpec], alphabet: &AlphabetTable) -> Self {
        let mut segments = Vec::with_capacity(keys.len().min(MAX_COMPOSITE_PREFIX_SEGMENTS));
        let mut cursor = 0_usize;
        let mut covered_keys = 0_usize;
        let native_id = alphabet.is_native_identity();
        for (idx, key) in keys.iter().enumerate().take(MAX_COMPOSITE_PREFIX_SEGMENTS) {
            let rem = 16_usize.saturating_sub(cursor);
            if rem == 0 {
                break;
            }
            match key.key_type {
                SortKeyType::Alphanumeric { space_byte } => {
                    let take_n = key.length.min(rem);
                    segments.push(CompositePrefixSegment::Alphanumeric {
                        offset: key.offset,
                        emit_len: u8::try_from(take_n).unwrap_or(16),
                        space_byte,
                        direction: key.direction,
                        native_identity: native_id,
                    });
                    cursor += take_n;
                    if take_n < key.length {
                        break;
                    }
                    covered_keys = idx + 1;
                }
                SortKeyType::Packed(layout) if layout.digits.get() <= 18 => {
                    let width = if layout.digits.get() <= 9 {
                        PackedPrefixWidth::FourBytes
                    } else {
                        PackedPrefixWidth::EightBytes
                    };
                    if rem < width.byte_len() {
                        break;
                    }
                    segments.push(CompositePrefixSegment::PackedComp3 {
                        offset: key.offset,
                        layout,
                        width,
                        direction: key.direction,
                    });
                    cursor += width.byte_len();
                    covered_keys = idx + 1;
                }
                SortKeyType::Binary(layout) if layout.byte_width <= 8 => {
                    let bw = usize::from(layout.byte_width);
                    if rem < bw {
                        break;
                    }
                    segments.push(CompositePrefixSegment::BinaryInt {
                        offset: key.offset,
                        layout,
                        direction: key.direction,
                    });
                    cursor += bw;
                    covered_keys = idx + 1;
                }
                SortKeyType::Zoned(layout)
                    if layout.sign == SignPlacement::Unsigned && layout.digits.get() <= 18 =>
                {
                    let width = if layout.digits.get() <= 9 {
                        PackedPrefixWidth::FourBytes
                    } else {
                        PackedPrefixWidth::EightBytes
                    };
                    if rem < width.byte_len() {
                        break;
                    }
                    segments.push(CompositePrefixSegment::UnsignedAsciiZoned {
                        offset: key.offset,
                        length: layout.byte_len(),
                        width,
                        direction: key.direction,
                    });
                    cursor += width.byte_len();
                    covered_keys = idx + 1;
                }
                _ => break,
            }
        }
        Self {
            exhaustive: !keys.is_empty() && covered_keys == keys.len(),
            uses_low_word: cursor > 8,
            first_uncovered_key: covered_keys,
            segments,
        }
    }

    /// Returns `true` when at least one prefix segment was compiled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        !self.segments.is_empty()
    }

    /// Returns `true` when normalized bytes occupy bits `64..128` (`low_word`).
    #[must_use]
    pub const fn uses_low_word(&self) -> bool {
        self.uses_low_word
    }

    /// Returns `true` when an equal `(Valid, Valid)` 128-bit prefix guarantees full key equality.
    #[must_use]
    pub const fn is_exhaustive(&self) -> bool {
        self.exhaustive
    }

    /// Returns the index of the first `SortKeySpec` not completely encoded into the 128-bit prefix.
    #[must_use]
    pub const fn first_uncovered_key(&self) -> usize {
        self.first_uncovered_key
    }

    /// Extracts `(FastPrefixValidity, hi_u64, lo_u64)` from `record` under `alphabet`.
    ///
    /// # Arguments
    ///
    /// * `record` - Raw `SD` record payload.
    /// * `alphabet` - Active [`AlphabetTable`].
    #[must_use]
    pub fn extract(
        &self,
        record: &[u8],
        alphabet: &AlphabetTable,
    ) -> (FastPrefixValidity, u64, u64) {
        if self.segments.is_empty() {
            return (FastPrefixValidity::Fallback, 0, 0);
        }
        let mut bytes = [0_u8; 16];
        let mut cursor = 0_usize;
        for &seg in &self.segments {
            if !extract_composite_segment(seg, record, alphabet, &mut bytes, &mut cursor) {
                return (FastPrefixValidity::Fallback, 0, 0);
            }
        }
        let mut hi_arr = [0_u8; 8];
        let mut lo_arr = [0_u8; 8];
        hi_arr.copy_from_slice(bytes.get(..8).unwrap_or(&[0; 8]));
        lo_arr.copy_from_slice(bytes.get(8..16).unwrap_or(&[0; 8]));
        (
            FastPrefixValidity::Valid,
            u64::from_be_bytes(hi_arr),
            u64::from_be_bytes(lo_arr),
        )
    }
}

/// Encodes one [`CompositePrefixSegment`] from `record` into `out[cursor..]`, returning `false` on malformed/short numeric slices.
///
/// # Arguments
///
/// * `seg` - Compiled segment descriptor.
/// * `record` - Raw record payload.
/// * `alphabet` - Active [`AlphabetTable`].
/// * `out` - 16-byte composite prefix buffer.
/// * `cursor` - Current write cursor inside `out`.
fn extract_composite_segment(
    seg: CompositePrefixSegment,
    record: &[u8],
    alphabet: &AlphabetTable,
    out: &mut [u8; 16],
    cursor: &mut usize,
) -> bool {
    match seg {
        CompositePrefixSegment::Alphanumeric {
            offset,
            emit_len,
            space_byte,
            direction,
            native_identity,
        } => {
            let take_n = usize::from(emit_len);
            let dst = out.get_mut(*cursor..*cursor + take_n).unwrap_or(&mut []);
            for (pos, slot) in dst.iter_mut().enumerate() {
                let raw_b = record.get(offset + pos).copied().unwrap_or(space_byte);
                let rank = if native_identity {
                    raw_b
                } else {
                    alphabet.rank_of(raw_b)
                };
                *slot = match direction {
                    KeyDirection::Ascending => rank,
                    KeyDirection::Descending => !rank,
                };
            }
            *cursor += take_n;
        }
        CompositePrefixSegment::PackedComp3 {
            offset,
            layout,
            width,
            direction,
        } => {
            let slice = slice_bounded(record, offset, layout.byte_len());
            let Some(val) = try_decode_packed_i64(slice, layout) else {
                return false;
            };
            write_signed_i64_prefix(out, cursor, val, width, direction);
        }
        CompositePrefixSegment::BinaryInt {
            offset,
            layout,
            direction,
        } => {
            let bw = usize::from(layout.byte_width);
            let slice = slice_bounded(record, offset, bw);
            let Some((compact_ord, _)) = try_decode_binary_ord_u64(slice, layout) else {
                return false;
            };
            let be = compact_ord.to_be_bytes();
            write_directed_prefix_bytes(out, cursor, be.get(8 - bw..).unwrap_or(&[]), direction);
        }
        CompositePrefixSegment::UnsignedAsciiZoned {
            offset,
            length,
            width,
            direction,
        } => {
            let Some(slice) = record.get(offset..offset.saturating_add(length)) else {
                return false;
            };
            let mut mag = 0_i64;
            for &b in slice {
                if !b.is_ascii_digit() {
                    return false;
                }
                mag = mag * 10 + i64::from(b - b'0');
            }
            write_signed_i64_prefix(out, cursor, mag, width, direction);
        }
    }
    true
}

/// Multi-key record comparator for COBOL file `SORT`, `MERGE`, and table `SORT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortComparator {
    /// Ordered major-to-minor key specifications (`>= 1`).
    keys: Vec<SortKeySpec>,
    /// Active single-byte `COLLATING SEQUENCE` rank table.
    alphabet: AlphabetTable,
    /// Duplicate-key stability policy (`WITH DUPLICATES IN ORDER`).
    duplicates: DuplicatesOrder,
    /// Precomputed primary-key 64-bit prefix plan for single-key [`crate::session::RecordArena`] callers.
    fast_prefix: PrimaryKeyFastPrefix,
    /// Precomputed 128-bit composite multi-key prefix plan for [`crate::session::SortSession`].
    composite_prefix: CompositeKeyFastPrefix,
}

impl SortComparator {
    /// Constructs a validated multi-key [`SortComparator`].
    ///
    /// # Arguments
    ///
    /// * `keys` - Non-empty major-to-minor [`SortKeySpec`] vector.
    /// * `alphabet` - Active [`AlphabetTable`] for alphanumeric keys.
    /// * `duplicates` - [`DuplicatesOrder`] governing equal-key stability.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `keys` is empty.
    pub fn try_new(
        keys: Vec<SortKeySpec>,
        alphabet: AlphabetTable,
        duplicates: DuplicatesOrder,
    ) -> Result<Self> {
        let Some((primary, rest)) = keys.split_first() else {
            return Err(CoblangError::SortMerge {
                message: String::from("SortComparator requires at least one SortKeySpec"),
            });
        };
        let fast_prefix = PrimaryKeyFastPrefix::compile(primary, rest.is_empty(), &alphabet);
        let composite_prefix = CompositeKeyFastPrefix::compile(&keys, &alphabet);
        Ok(Self {
            keys,
            alphabet,
            duplicates,
            fast_prefix,
            composite_prefix,
        })
    }

    /// Returns the precomputed [`PrimaryKeyFastPrefix`] extractor for this comparator.
    #[must_use]
    pub const fn primary_fast_prefix(&self) -> PrimaryKeyFastPrefix {
        self.fast_prefix
    }

    /// Returns the precomputed 128-bit [`CompositeKeyFastPrefix`] extractor for this comparator.
    #[must_use]
    pub const fn composite_fast_prefix(&self) -> &CompositeKeyFastPrefix {
        &self.composite_prefix
    }

    /// Returns the ordered major-to-minor [`SortKeySpec`] slice.
    #[must_use]
    pub fn keys(&self) -> &[SortKeySpec] {
        &self.keys
    }

    /// Returns the active [`AlphabetTable`].
    #[must_use]
    pub const fn alphabet(&self) -> &AlphabetTable {
        &self.alphabet
    }

    /// Returns the configured [`DuplicatesOrder`] policy.
    #[must_use]
    pub const fn duplicates_order(&self) -> DuplicatesOrder {
        self.duplicates
    }

    /// Compares `lhs` and `rhs` across all keys strictly, failing on truncated or malformed numeric bytes.
    ///
    /// # Arguments
    ///
    /// * `lhs` - Left record byte slice.
    /// * `rhs` - Right record byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if any numeric key slice is shorter than its declared
    /// length or contains invalid BCD/zoned/floating-point bytes.
    pub fn compare_checked(&self, lhs: &[u8], rhs: &[u8]) -> Result<Ordering> {
        for key in &self.keys {
            let raw_ord = compare_single_key_checked(lhs, rhs, key, &self.alphabet)?;
            let directed = key.direction.apply(raw_ord);
            if directed != Ordering::Equal {
                return Ok(directed);
            }
        }
        Ok(Ordering::Equal)
    }

    /// Compares `lhs` and `rhs` under a total preorder suitable for `slice::sort_by` and merge heaps.
    ///
    /// Valid numeric keys are compared algebraically; if a numeric slice is truncated or malformed,
    /// valid numeric keys sort before malformed slices and malformed slices are compared bytewise.
    ///
    /// # Arguments
    ///
    /// * `lhs` - Left record byte slice.
    /// * `rhs` - Right record byte slice.
    #[must_use]
    pub fn compare_records(&self, lhs: &[u8], rhs: &[u8]) -> Ordering {
        self.compare_records_from(lhs, rhs, 0)
    }

    /// Compares `lhs` and `rhs` starting at key index `start_key` (skipping leading keys already proven equal by prefix).
    ///
    /// # Arguments
    ///
    /// * `lhs` - Left record byte slice.
    /// * `rhs` - Right record byte slice.
    /// * `start_key` - Zero-based index of the first [`SortKeySpec`] to evaluate.
    #[must_use]
    pub fn compare_records_from(&self, lhs: &[u8], rhs: &[u8], start_key: usize) -> Ordering {
        for key in self.keys.get(start_key..).unwrap_or(&[]) {
            let raw_ord = compare_single_key_total(lhs, rhs, key, &self.alphabet);
            let directed = key.direction.apply(raw_ord);
            if directed != Ordering::Equal {
                return directed;
            }
        }
        Ordering::Equal
    }

    /// Compares `lhs` and `rhs`, breaking key ties with `(lhs_seq, rhs_seq)` when [`DuplicatesOrder::InOrder`] is active.
    ///
    /// # Arguments
    ///
    /// * `lhs` - Left record byte slice.
    /// * `lhs_seq` - Zero-based arrival sequence number of `lhs`.
    /// * `rhs` - Right record byte slice.
    /// * `rhs_seq` - Zero-based arrival sequence number of `rhs`.
    #[must_use]
    pub fn compare_with_sequence(
        &self,
        lhs: &[u8],
        lhs_seq: u64,
        rhs: &[u8],
        rhs_seq: u64,
    ) -> Ordering {
        let key_ord = self.compare_records(lhs, rhs);
        if key_ord != Ordering::Equal {
            key_ord
        } else if self.duplicates.is_in_order() {
            lhs_seq.cmp(&rhs_seq)
        } else {
            Ordering::Equal
        }
    }

    /// Sorts `count` fixed-stride elements of length `stride` in place within `buf`.
    ///
    /// Uses stable drift-sort when [`DuplicatesOrder::InOrder`] is configured and pattern-defeating
    /// unstable sort when [`DuplicatesOrder::Arbitrary`] is configured.
    ///
    /// # Arguments
    ///
    /// * `buf` - Mutable contiguous table buffer starting at occurrence `1`.
    /// * `count` - Active occurrence count (`0..=max`).
    /// * `stride` - Byte stride per table element (`>= 1`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if `stride == 0`, `count * stride` overflows, or `count * stride > buf.len()`.
    pub fn sort_fixed_stride_table(
        &self,
        buf: &mut [u8],
        count: usize,
        stride: usize,
    ) -> Result<()> {
        if stride == 0 {
            return Err(CoblangError::SortMerge {
                message: String::from("table SORT element stride must be >= 1"),
            });
        }
        let Some(required) = count.checked_mul(stride) else {
            return Err(CoblangError::SortMerge {
                message: format!("table SORT byte range {count} * {stride} overflows usize"),
            });
        };
        if required > buf.len() {
            return Err(CoblangError::SortMerge {
                message: format!(
                    "table SORT range 0..{required} exceeds buffer length {}",
                    buf.len()
                ),
            });
        }
        if count <= 1 {
            return Ok(());
        }

        let mut order: Vec<usize> = (0..count).collect();
        if self.duplicates.is_in_order() {
            order.sort_by(|&a_idx, &b_idx| {
                let a_elem = buf.get(a_idx * stride..(a_idx + 1) * stride).unwrap_or(&[]);
                let b_elem = buf.get(b_idx * stride..(b_idx + 1) * stride).unwrap_or(&[]);
                self.compare_records(a_elem, b_elem)
            });
        } else {
            order.sort_unstable_by(|&a_idx, &b_idx| {
                let a_elem = buf.get(a_idx * stride..(a_idx + 1) * stride).unwrap_or(&[]);
                let b_elem = buf.get(b_idx * stride..(b_idx + 1) * stride).unwrap_or(&[]);
                self.compare_records(a_elem, b_elem)
            });
        }

        let mut sorted = Vec::with_capacity(required);
        for idx in order {
            sorted.extend_from_slice(buf.get(idx * stride..(idx + 1) * stride).unwrap_or(&[]));
        }
        for (dst_byte, src_byte) in buf.iter_mut().zip(sorted) {
            *dst_byte = src_byte;
        }
        Ok(())
    }
}

/// Validates that `length` satisfies the storage invariants of `key_type`.
///
/// # Arguments
///
/// * `length` - Non-zero declared key byte width.
/// * `key_type` - Key codec variant.
///
/// # Errors
///
/// Returns `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn validate_key_type_length(length: usize, key_type: SortKeyType) -> Result<()> {
    match key_type {
        SortKeyType::Alphanumeric { .. } => Ok(()),
        SortKeyType::NationalUtf16Be => {
            if !length.is_multiple_of(2) {
                return Err(CoblangError::SortMerge {
                    message: format!(
                        "NATIONAL UTF-16BE sort key length {length} must be a multiple of 2"
                    ),
                });
            }
            Ok(())
        }
        SortKeyType::Zoned(layout) => {
            let expected = layout.byte_len();
            if length != expected {
                return Err(CoblangError::SortMerge {
                    message: format!(
                        "zoned decimal sort key length {length} does not match layout width {expected}"
                    ),
                });
            }
            Ok(())
        }
        SortKeyType::Packed(layout) => {
            let expected = layout.byte_len();
            if length != expected {
                return Err(CoblangError::SortMerge {
                    message: format!(
                        "packed BCD sort key length {length} does not match layout width {expected}"
                    ),
                });
            }
            Ok(())
        }
        SortKeyType::Binary(layout) => {
            layout.validate().map_err(|err| CoblangError::SortMerge {
                message: err.to_string(),
            })?;
            let expected = usize::from(layout.byte_width);
            if length != expected {
                return Err(CoblangError::SortMerge {
                    message: format!(
                        "binary sort key length {length} does not match byte_width {expected}"
                    ),
                });
            }
            Ok(())
        }
        SortKeyType::FloatShort => require_exact_key_len(length, 4, "COMP-1 (FloatShort)"),
        SortKeyType::FloatLong => require_exact_key_len(length, 8, "COMP-2 (FloatLong)"),
        SortKeyType::FloatExtended => {
            require_exact_key_len(length, 16, "FLOAT-EXTENDED (FloatExtended)")
        }
        SortKeyType::FloatDecimal16 => {
            require_exact_key_len(length, 8, "FLOAT-DECIMAL-16 (FloatDecimal16)")
        }
        SortKeyType::FloatDecimal34 => {
            require_exact_key_len(length, 16, "FLOAT-DECIMAL-34 (FloatDecimal34)")
        }
    }
}

/// Checks `actual == expected` for fixed-width floating-point key variants.
///
/// # Arguments
///
/// * `actual` - Provided key length in bytes.
/// * `expected` - Required IEEE floating-point storage width (`4`, `8`, or `16`).
/// * `label` - Diagnostic type name.
///
/// # Errors
///
/// Returns `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn require_exact_key_len(actual: usize, expected: usize, label: &str) -> Result<()> {
    if actual != expected {
        return Err(CoblangError::SortMerge {
            message: format!("{label} sort key requires {expected} bytes, found {actual}"),
        });
    }
    Ok(())
}

/// Internal classification separating character/national keys from exact-decimal numeric keys.
#[derive(Debug, Clone, Copy)]
enum KeyDispatchKind {
    /// Bytewise single-byte collated character key.
    Alphanumeric {
        /// Space pad byte for short variable-length records.
        space_byte: u8,
    },
    /// Big-endian 16-bit `NATIONAL` key.
    NationalUtf16Be,
    /// Numeric key compared algebraically via [`FixedDecimal`].
    Numeric(NumericKeyCodec),
}

/// Internal codec tag exclusively covering the 8 numeric [`SortKeyType`] variants.
#[derive(Debug, Clone, Copy)]
enum NumericKeyCodec {
    /// Zoned decimal (`USAGE DISPLAY`).
    Zoned(ZonedLayout),
    /// Packed BCD (`COMP-3` / `COMP-6`).
    Packed(PackedLayout),
    /// Binary integer (`1..=16` bytes).
    Binary(BinaryLayout),
    /// 4-byte `COMP-1`.
    FloatShort,
    /// 8-byte `COMP-2`.
    FloatLong,
    /// 16-byte `FLOAT-EXTENDED`.
    FloatExtended,
    /// 8-byte `FLOAT-DECIMAL-16`.
    FloatDecimal16,
    /// 16-byte `FLOAT-DECIMAL-34`.
    FloatDecimal34,
}

/// Classifies a public [`SortKeyType`] into [`KeyDispatchKind`].
///
/// # Arguments
///
/// * `key_type` - Public key type descriptor.
const fn classify_key_type(key_type: SortKeyType) -> KeyDispatchKind {
    match key_type {
        SortKeyType::Alphanumeric { space_byte } => KeyDispatchKind::Alphanumeric { space_byte },
        SortKeyType::NationalUtf16Be => KeyDispatchKind::NationalUtf16Be,
        SortKeyType::Zoned(layout) => KeyDispatchKind::Numeric(NumericKeyCodec::Zoned(layout)),
        SortKeyType::Packed(layout) => KeyDispatchKind::Numeric(NumericKeyCodec::Packed(layout)),
        SortKeyType::Binary(layout) => KeyDispatchKind::Numeric(NumericKeyCodec::Binary(layout)),
        SortKeyType::FloatShort => KeyDispatchKind::Numeric(NumericKeyCodec::FloatShort),
        SortKeyType::FloatLong => KeyDispatchKind::Numeric(NumericKeyCodec::FloatLong),
        SortKeyType::FloatExtended => KeyDispatchKind::Numeric(NumericKeyCodec::FloatExtended),
        SortKeyType::FloatDecimal16 => KeyDispatchKind::Numeric(NumericKeyCodec::FloatDecimal16),
        SortKeyType::FloatDecimal34 => KeyDispatchKind::Numeric(NumericKeyCodec::FloatDecimal34),
    }
}

/// Compares `lhs` and `rhs` on a single `key`, returning an error on truncated/invalid numeric fields.
///
/// # Arguments
///
/// * `lhs` - Left record slice.
/// * `rhs` - Right record slice.
/// * `key` - Validated key specification.
/// * `alphabet` - Collating sequence table.
///
/// # Errors
///
/// Returns `CoblangError` if `decode_numeric_key_exact` or a downstream fallible operation fails.
fn compare_single_key_checked(
    lhs: &[u8],
    rhs: &[u8],
    key: &SortKeySpec,
    alphabet: &AlphabetTable,
) -> Result<Ordering> {
    match classify_key_type(key.key_type) {
        KeyDispatchKind::Alphanumeric { space_byte } => Ok(compare_alphanumeric_padded(
            lhs, rhs, key.offset, key.length, space_byte, alphabet,
        )),
        KeyDispatchKind::NationalUtf16Be => {
            Ok(compare_national_padded(lhs, rhs, key.offset, key.length))
        }
        KeyDispatchKind::Numeric(codec) => {
            let lhs_slice = slice_bounded(lhs, key.offset, key.length);
            let rhs_slice = slice_bounded(rhs, key.offset, key.length);
            let lv = decode_numeric_key_exact(lhs_slice, codec)?;
            let rv = decode_numeric_key_exact(rhs_slice, codec)?;
            Ok(lv.cmp_numeric(&rv))
        }
    }
}

/// Compares `lhs` and `rhs` on a single `key` under a total fallback order.
///
/// # Arguments
///
/// * `lhs` - Left record slice.
/// * `rhs` - Right record slice.
/// * `key` - Validated key specification.
/// * `alphabet` - Collating sequence table.
fn compare_single_key_total(
    lhs: &[u8],
    rhs: &[u8],
    key: &SortKeySpec,
    alphabet: &AlphabetTable,
) -> Ordering {
    match classify_key_type(key.key_type) {
        KeyDispatchKind::Alphanumeric { space_byte } => {
            compare_alphanumeric_padded(lhs, rhs, key.offset, key.length, space_byte, alphabet)
        }
        KeyDispatchKind::NationalUtf16Be => {
            compare_national_padded(lhs, rhs, key.offset, key.length)
        }
        KeyDispatchKind::Numeric(codec) => {
            let lhs_slice = slice_bounded(lhs, key.offset, key.length);
            let rhs_slice = slice_bounded(rhs, key.offset, key.length);
            if let NumericKeyCodec::Packed(layout) = codec
                && layout.digits.get() <= 18
                && let (Some(lv), Some(rv)) = (
                    try_decode_packed_i64(lhs_slice, layout),
                    try_decode_packed_i64(rhs_slice, layout),
                )
            {
                return lv.cmp(&rv);
            }
            if let NumericKeyCodec::Binary(layout) = codec
                && layout.byte_width <= 8
                && let (Some((_, lu)), Some((_, ru))) = (
                    try_decode_binary_ord_u64(lhs_slice, layout),
                    try_decode_binary_ord_u64(rhs_slice, layout),
                )
            {
                return lu.cmp(&ru);
            }
            match (
                decode_numeric_key_exact(lhs_slice, codec),
                decode_numeric_key_exact(rhs_slice, codec),
            ) {
                (Ok(lv), Ok(rv)) => lv.cmp_numeric(&rv),
                (Ok(_), Err(_)) => Ordering::Less,
                (Err(_), Ok(_)) => Ordering::Greater,
                (Err(_), Err(_)) => lhs_slice.cmp(rhs_slice),
            }
        }
    }
}

/// Compares two alphanumeric key ranges byte-by-byte through `alphabet`, padding short records with `space_byte`.
///
/// # Arguments
///
/// * `lhs` - Left record bytes.
/// * `rhs` - Right record bytes.
/// * `offset` - Key start offset.
/// * `length` - Key byte width.
/// * `space_byte` - Pad byte for variable-length records shorter than `offset + length`.
/// * `alphabet` - Active 256-entry [`AlphabetTable`].
fn compare_alphanumeric_padded(
    lhs: &[u8],
    rhs: &[u8],
    offset: usize,
    length: usize,
    space_byte: u8,
    alphabet: &AlphabetTable,
) -> Ordering {
    for pos in 0..length {
        let idx = offset + pos;
        let lb = lhs.get(idx).copied().unwrap_or(space_byte);
        let rb = rhs.get(idx).copied().unwrap_or(space_byte);
        let lw = alphabet.rank_of(lb);
        let rw = alphabet.rank_of(rb);
        if lw != rw {
            return lw.cmp(&rw);
        }
    }
    Ordering::Equal
}

/// Compares two `UTF-16BE` `NATIONAL` key ranges unit-by-unit, padding short records with `0x0020`.
///
/// # Arguments
///
/// * `lhs` - Left record bytes.
/// * `rhs` - Right record bytes.
/// * `offset` - Key start offset.
/// * `length` - Even key byte width (`2 * units`).
fn compare_national_padded(lhs: &[u8], rhs: &[u8], offset: usize, length: usize) -> Ordering {
    let units = length / 2;
    for unit_idx in 0..units {
        let base = offset + unit_idx * 2;
        let lu = read_utf16be_unit_or_space(lhs, base);
        let ru = read_utf16be_unit_or_space(rhs, base);
        if lu != ru {
            return lu.cmp(&ru);
        }
    }
    Ordering::Equal
}

/// Reads a big-endian 16-bit `NATIONAL` code unit at `base`, or `0x0020` when `record` ends earlier.
///
/// # Arguments
///
/// * `record` - Record byte slice.
/// * `base` - Byte offset of the 16-bit unit.
fn read_utf16be_unit_or_space(record: &[u8], base: usize) -> u16 {
    match (record.get(base), record.get(base + 1)) {
        (Some(&hi), Some(&lo)) => u16::from_be_bytes([hi, lo]),
        _ => 0x0020,
    }
}

/// Extracts `record[offset..offset + length]` clamped to `record.len()` without panicking.
///
/// # Arguments
///
/// * `record` - Source record byte slice.
/// * `offset` - Start byte offset.
/// * `length` - Requested byte width.
fn slice_bounded(record: &[u8], offset: usize, length: usize) -> &[u8] {
    let start = offset.min(record.len());
    let end = offset.saturating_add(length).min(record.len());
    record.get(start..end).unwrap_or(&[])
}

/// Decodes a numeric key slice into an exact [`FixedDecimal`] for algebraic comparison.
///
/// # Arguments
///
/// * `bytes` - Raw key slice extracted from a record.
/// * `codec` - [`NumericKeyCodec`] variant.
///
/// # Errors
///
/// Returns `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn decode_numeric_key_exact(bytes: &[u8], codec: NumericKeyCodec) -> Result<FixedDecimal> {
    let decoded = match codec {
        NumericKeyCodec::Zoned(layout) => decode_zoned(bytes, layout),
        NumericKeyCodec::Packed(layout) => decode_packed(bytes, layout),
        NumericKeyCodec::Binary(layout) => decode_binary(bytes, layout),
        NumericKeyCodec::FloatShort => {
            let arr: [u8; 4] = bytes.try_into().map_err(|_err| CoblangError::SortMerge {
                message: format!("expected 4 COMP-1 bytes, found {}", bytes.len()),
            })?;
            decode_comp1_ne(arr, 18, RoundingMode::NearestEven).map(|(dec, _)| dec)
        }
        NumericKeyCodec::FloatLong => {
            let arr: [u8; 8] = bytes.try_into().map_err(|_err| CoblangError::SortMerge {
                message: format!("expected 8 COMP-2 bytes, found {}", bytes.len()),
            })?;
            decode_comp2_ne(arr, 18, RoundingMode::NearestEven).map(|(dec, _)| dec)
        }
        NumericKeyCodec::FloatExtended => {
            let arr: [u8; 16] = bytes.try_into().map_err(|_err| CoblangError::SortMerge {
                message: format!("expected 16 FLOAT-EXTENDED bytes, found {}", bytes.len()),
            })?;
            let val = FloatBinary128::from_ne_bytes(arr).to_f64().map_err(|err| {
                CoblangError::SortMerge {
                    message: err.to_string(),
                }
            })?;
            FixedDecimal::from_f64(val, 18, RoundingMode::NearestEven).map(|(dec, _)| dec)
        }
        NumericKeyCodec::FloatDecimal16 => {
            let arr: [u8; 8] = bytes.try_into().map_err(|_err| CoblangError::SortMerge {
                message: format!("expected 8 FLOAT-DECIMAL-16 bytes, found {}", bytes.len()),
            })?;
            Decimal64Bid::from_ne_bytes(arr).to_fixed_decimal()
        }
        NumericKeyCodec::FloatDecimal34 => {
            let arr: [u8; 16] = bytes.try_into().map_err(|_err| CoblangError::SortMerge {
                message: format!("expected 16 FLOAT-DECIMAL-34 bytes, found {}", bytes.len()),
            })?;
            Decimal128Bid::from_ne_bytes(arr).to_fixed_decimal()
        }
    };
    decoded.map_err(|err| CoblangError::SortMerge {
        message: err.to_string(),
    })
}
