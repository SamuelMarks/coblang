//! Exhaustive unit, conformance, and 100%-branch-coverage suite for `coblang-sort` (`Milestone M16`).

use core::cmp::Ordering;
use std::fs;
use std::path::PathBuf;

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    BinaryByteOrder, BinaryLayout, BinarySignMode, BinaryTruncMode, BlankZeroMode, Decimal64Bid,
    Decimal128Bid, FixedDecimal, FloatBinary128, HighOrderPolicy, OverpunchDialect, PackedKind,
    PackedLayout, RoundingMode, SignPlacement, ZonedLayout, encode_binary, encode_comp1_ne,
    encode_comp2_ne, encode_packed, encode_zoned,
};
use coblang_sort::{
    AlphabetSpecEntry, AlphabetTable, ArenaRecordEntry, DuplicatesOrder, FastPrefixValidity,
    KeyDirection, PrimaryKeyFastPrefix, RecordArena, RecordLengthBounds, SortComparator,
    SortKeySpec, SortKeyType, SortMemoryLimit, SortReturnStatus, SortSession, SortSessionConfig,
    SortSessionState,
};

/// Creates a unique scratch directory inside the system temp directory for hermetic spill-file tests.
///
/// # Arguments
///
/// * `tag` - Test `&str` tag argument.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_scratch_dir(tag: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("coblang-sort-test-{tag}-{}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Verifies `AlphabetTable` native, EBCDIC CP037, slice decoding, and custom `THRU` / `ALSO` builders.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn alphabet_table_native_ebcdic_and_custom_specs() -> Result<()> {
    let native = AlphabetTable::default();
    assert_eq!(native, AlphabetTable::native_ascii());
    assert!(native.is_native_identity());
    assert_eq!(native.rank_of(b'A'), b'A');
    assert_eq!(native.as_ranks().len(), 256);

    let ebcdic = AlphabetTable::ebcdic_cp037();
    assert!(!ebcdic.is_native_identity());
    // In EBCDIC CP037: SPACE (0x40) < 'a' (0x81) < 'A' (0xC1) < '0' (0xF0).
    assert!(ebcdic.rank_of(b' ') < ebcdic.rank_of(b'a'));
    assert!(ebcdic.rank_of(b'a') < ebcdic.rank_of(b'A'));
    assert!(ebcdic.rank_of(b'A') < ebcdic.rank_of(b'0'));

    let roundtrip = AlphabetTable::try_from_slice(ebcdic.as_ranks())?;
    assert_eq!(roundtrip, AlphabetTable::from_ranks(*ebcdic.as_ranks()));
    assert!(AlphabetTable::try_from_slice(&[0_u8; 12]).is_err());

    // Custom ALPHABET: high-byte (>=128), reverse THRU ('Z' THRU 'A'), forward THRU ('0' THRU '2'),
    // ALSO equal-rank group, duplicate byte no-op, and already-assigned EqualGroup no-op.
    let custom = AlphabetTable::from_entries(&[
        AlphabetSpecEntry::Byte(200),
        AlphabetSpecEntry::Byte(200),
        AlphabetSpecEntry::Range {
            first: b'Z',
            last: b'A',
        },
        AlphabetSpecEntry::Range {
            first: b'0',
            last: b'2',
        },
        AlphabetSpecEntry::EqualGroup(vec![b'!', b'?', 201]),
        AlphabetSpecEntry::EqualGroup(vec![b'!', b'?']),
    ])?;
    assert_eq!(custom.rank_of(200), 0);
    assert!(custom.rank_of(b'Z') < custom.rank_of(b'A'));
    assert!(custom.rank_of(b'0') < custom.rank_of(b'2'));
    assert_eq!(custom.rank_of(b'!'), custom.rank_of(b'?'));
    assert_eq!(custom.rank_of(b'!'), custom.rank_of(201));

    // Empty EqualGroup is rejected.
    assert!(AlphabetTable::from_entries(&[AlphabetSpecEntry::EqualGroup(Vec::new())]).is_err());
    Ok(())
}

/// Verifies `KeyDirection`, `DuplicatesOrder`, and `SortKeySpec` / `SortComparator` validation errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn comparator_key_spec_validation_errors() -> Result<()> {
    assert_eq!(KeyDirection::Ascending.reverse(), KeyDirection::Descending);
    assert_eq!(KeyDirection::Descending.reverse(), KeyDirection::Ascending);
    assert_eq!(
        KeyDirection::Ascending.apply(Ordering::Less),
        Ordering::Less
    );
    assert_eq!(
        KeyDirection::Descending.apply(Ordering::Less),
        Ordering::Greater
    );

    assert_eq!(DuplicatesOrder::default(), DuplicatesOrder::Arbitrary);
    assert!(!DuplicatesOrder::Arbitrary.is_in_order());
    assert!(DuplicatesOrder::InOrder.is_in_order());
    assert_eq!(
        SortKeyType::alphanumeric_ascii(),
        SortKeyType::Alphanumeric { space_byte: b' ' }
    );
    assert_eq!(
        SortKeyType::alphanumeric_ebcdic(),
        SortKeyType::Alphanumeric { space_byte: 0x40 }
    );

    let zoned_layout = ZonedLayout {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::try_new(2)?,
        sign: SignPlacement::EmbeddedTrailing,
        dialect: OverpunchDialect::AsciiGnu,
        blank_zero: BlankZeroMode::RetainZero,
    };
    let packed_layout = PackedLayout {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::try_new(2)?,
        kind: PackedKind::Comp3Signed,
    };
    let bin_layout = BinaryLayout {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: BinarySignMode::Signed,
        byte_order: BinaryByteOrder::BigEndian,
        trunc: BinaryTruncMode::FullBinaryRange,
    };
    let bad_bin_layout = BinaryLayout {
        byte_width: 0,
        ..bin_layout
    };

    for invalid in [
        SortKeySpec::try_new(
            0,
            0,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        ),
        SortKeySpec::try_new(
            usize::MAX,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        ),
        SortKeySpec::try_new(0, 3, KeyDirection::Ascending, SortKeyType::NationalUtf16Be),
        SortKeySpec::try_new(
            0,
            5,
            KeyDirection::Ascending,
            SortKeyType::Zoned(zoned_layout),
        ),
        SortKeySpec::try_new(
            0,
            5,
            KeyDirection::Ascending,
            SortKeyType::Packed(packed_layout),
        ),
        SortKeySpec::try_new(
            0,
            4,
            KeyDirection::Ascending,
            SortKeyType::Binary(bad_bin_layout),
        ),
        SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::Binary(bin_layout),
        ),
        SortKeySpec::try_new(0, 2, KeyDirection::Ascending, SortKeyType::FloatShort),
        SortKeySpec::try_new(0, 4, KeyDirection::Ascending, SortKeyType::FloatLong),
        SortKeySpec::try_new(0, 8, KeyDirection::Ascending, SortKeyType::FloatExtended),
        SortKeySpec::try_new(0, 4, KeyDirection::Ascending, SortKeyType::FloatDecimal16),
        SortKeySpec::try_new(0, 8, KeyDirection::Ascending, SortKeyType::FloatDecimal34),
    ] {
        assert!(invalid.is_err());
    }
    assert!(
        SortComparator::try_new(
            Vec::new(),
            AlphabetTable::native_ascii(),
            DuplicatesOrder::InOrder,
        )
        .is_err()
    );
    Ok(())
}

/// Verifies `Alphanumeric` (with EBCDIC collation and short-record padding) and `NationalUtf16Be` sort keys.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn comparator_alphanumeric_and_national_keys() -> Result<()> {
    let k_alpha = SortKeySpec::try_new(
        2,
        4,
        KeyDirection::Descending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    assert_eq!(k_alpha.offset(), 2);
    assert_eq!(k_alpha.length(), 4);
    assert_eq!(k_alpha.direction(), KeyDirection::Descending);
    assert_eq!(k_alpha.key_type(), SortKeyType::alphanumeric_ascii());

    let cmp_alpha = SortComparator::try_new(
        vec![k_alpha],
        AlphabetTable::ebcdic_cp037(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(cmp_alpha.keys().len(), 1);
    assert_eq!(cmp_alpha.alphabet(), &AlphabetTable::ebcdic_cp037());
    assert_eq!(cmp_alpha.duplicates_order(), DuplicatesOrder::InOrder);
    assert_eq!(
        cmp_alpha.compare_checked(b"__AB", b"__AB  ")?,
        Ordering::Equal
    );
    assert_eq!(
        cmp_alpha.compare_records(b"__AB", b"__AB  "),
        Ordering::Equal
    );
    assert_eq!(
        cmp_alpha.compare_with_sequence(b"__AB", 7, b"__AB  ", 3),
        Ordering::Greater
    );
    assert_eq!(cmp_alpha.compare_checked(b"__A ", b"__a ")?, Ordering::Less);
    assert_eq!(
        cmp_alpha.compare_with_sequence(b"__A ", 9, b"__a ", 1),
        Ordering::Less
    );

    let k_nat = SortKeySpec::try_new(0, 4, KeyDirection::Ascending, SortKeyType::NationalUtf16Be)?;
    let cmp_nat = SortComparator::try_new(
        vec![k_nat],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::Arbitrary,
    )?;
    assert_eq!(
        cmp_nat.compare_checked(&[0x00, 0x41], &[0x00, 0x41, 0x00, 0x20])?,
        Ordering::Equal
    );
    assert_eq!(
        cmp_nat.compare_checked(&[0x00, 0x41, 0x00, 0x42], &[0x00, 0x41, 0x00, 0x43])?,
        Ordering::Less
    );
    assert_eq!(
        cmp_nat.compare_records(&[0x00, 0x41, 0x00, 0x42], &[0x00, 0x41, 0x00, 0x43]),
        Ordering::Less
    );
    assert_eq!(
        cmp_nat.compare_records(&[0x00, 0x41], &[0x00, 0x41, 0x00, 0x20]),
        Ordering::Equal
    );
    assert_eq!(
        cmp_nat.compare_with_sequence(&[0x00, 0x41], 1, &[0x00, 0x41, 0x00, 0x20], 9),
        Ordering::Equal
    );
    Ok(())
}

/// Verifies algebraic `Zoned` sort keys and malformed-slice total-order fallback branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn comparator_zoned_keys_and_malformed_fallback() -> Result<()> {
    let zoned_layout = ZonedLayout {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::try_new(2)?,
        sign: SignPlacement::EmbeddedTrailing,
        dialect: OverpunchDialect::AsciiGnu,
        blank_zero: BlankZeroMode::RetainZero,
    };
    let neg_v = FixedDecimal::parse_str("-12.34")?;
    let pos_v = FixedDecimal::parse_str("5.60")?;
    let z_neg = encode_zoned(
        &neg_v,
        zoned_layout,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?
    .0;
    let z_pos = encode_zoned(
        &pos_v,
        zoned_layout,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?
    .0;
    let cmp_zoned = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            4,
            KeyDirection::Ascending,
            SortKeyType::Zoned(zoned_layout),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(cmp_zoned.compare_checked(&z_neg, &z_pos)?, Ordering::Less);
    assert!(cmp_zoned.compare_checked(&z_neg, b"@@").is_err());
    assert!(cmp_zoned.compare_checked(b"@@", &z_pos).is_err());
    assert_eq!(cmp_zoned.compare_records(&z_neg, &z_pos), Ordering::Less);
    assert_eq!(cmp_zoned.compare_records(&z_neg, b"@@@@"), Ordering::Less);
    assert_eq!(
        cmp_zoned.compare_records(b"@@@@", &z_pos),
        Ordering::Greater
    );
    assert_eq!(
        cmp_zoned.compare_records(b"@@@@", b"????"),
        Ordering::Greater
    );
    Ok(())
}

/// Verifies algebraic `Packed` (`COMP-3`) and `Binary` (`COMP`) sort keys.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn comparator_packed_and_binary_keys() -> Result<()> {
    let packed_layout = PackedLayout {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::try_new(2)?,
        kind: PackedKind::Comp3Signed,
    };
    let bin_layout = BinaryLayout {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: BinarySignMode::Signed,
        byte_order: BinaryByteOrder::BigEndian,
        trunc: BinaryTruncMode::FullBinaryRange,
    };
    let neg_v = FixedDecimal::parse_str("-12.34")?;
    let pos_v = FixedDecimal::parse_str("5.60")?;
    let p_neg = encode_packed(
        &neg_v,
        packed_layout,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?
    .0;
    let p_pos = encode_packed(
        &pos_v,
        packed_layout,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?
    .0;
    let cmp_packed = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            3,
            KeyDirection::Ascending,
            SortKeyType::Packed(packed_layout),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(cmp_packed.compare_checked(&p_neg, &p_pos)?, Ordering::Less);
    assert!(
        cmp_packed
            .compare_checked(&[0xFF, 0xFF, 0xFF], &p_pos)
            .is_err()
    );

    let b_neg = encode_binary(
        &FixedDecimal::from_i64(-500),
        bin_layout,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?
    .0;
    let b_pos = encode_binary(
        &FixedDecimal::from_i64(42),
        bin_layout,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?
    .0;
    let cmp_bin = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            4,
            KeyDirection::Ascending,
            SortKeyType::Binary(bin_layout),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(cmp_bin.compare_checked(&b_neg, &b_pos)?, Ordering::Less);
    assert!(cmp_bin.compare_checked(&b_neg, &[1, 2]).is_err());
    Ok(())
}

/// Verifies algebraic `FloatShort`, `FloatLong`, `FloatExtended`, `FloatDecimal16`, and `FloatDecimal34` keys.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn comparator_binary_and_decimal_float_keys() -> Result<()> {
    let neg_v = FixedDecimal::parse_str("-12.34")?;
    let pos_v = FixedDecimal::parse_str("5.60")?;

    let f32_neg = encode_comp1_ne(&neg_v);
    let f32_pos = encode_comp1_ne(&pos_v);
    let cmp_f32 = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            4,
            KeyDirection::Ascending,
            SortKeyType::FloatShort,
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(cmp_f32.compare_checked(&f32_neg, &f32_pos)?, Ordering::Less);
    assert_eq!(
        cmp_f32.compare_checked(&(-0.0_f32).to_ne_bytes(), &(0.0_f32).to_ne_bytes())?,
        Ordering::Equal
    );
    assert!(cmp_f32.compare_checked(&[0, 1], &f32_pos).is_err());
    assert!(
        cmp_f32
            .compare_checked(&f32::NAN.to_ne_bytes(), &f32_pos)
            .is_err()
    );

    let f64_neg = encode_comp2_ne(&neg_v);
    let f64_pos = encode_comp2_ne(&pos_v);
    let cmp_f64 = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            8,
            KeyDirection::Ascending,
            SortKeyType::FloatLong,
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(cmp_f64.compare_checked(&f64_neg, &f64_pos)?, Ordering::Less);
    assert!(cmp_f64.compare_checked(&[0; 3], &f64_pos).is_err());
    assert!(
        cmp_f64
            .compare_checked(&f64::NAN.to_ne_bytes(), &f64_pos)
            .is_err()
    );

    let f128_neg = FloatBinary128::from_f64(-12.5)?.to_ne_bytes();
    let f128_pos = FloatBinary128::from_f64(3.25)?.to_ne_bytes();
    let f128_nan = (0x7FFF_8000_0000_0000_0000_0000_0000_0001_u128).to_ne_bytes();
    let cmp_f128 = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            16,
            KeyDirection::Ascending,
            SortKeyType::FloatExtended,
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(
        cmp_f128.compare_checked(&f128_neg, &f128_pos)?,
        Ordering::Less
    );
    assert!(cmp_f128.compare_checked(&[0; 5], &f128_pos).is_err());
    assert!(cmp_f128.compare_checked(&f128_nan, &f128_pos).is_err());
    Ok(())
}

/// Verifies algebraic `FloatDecimal16` (`BID64`) and `FloatDecimal34` (`BID128`) sort keys.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn comparator_decimal_float_keys() -> Result<()> {
    let neg_v = FixedDecimal::parse_str("-12.34")?;
    let pos_v = FixedDecimal::parse_str("5.60")?;

    let bid64_neg =
        Decimal64Bid::from_fixed_decimal(&neg_v, RoundingMode::NearestEven)?.to_ne_bytes();
    let bid64_pos =
        Decimal64Bid::from_fixed_decimal(&pos_v, RoundingMode::NearestEven)?.to_ne_bytes();
    let bid64_nan = (0x7C00_0000_0000_0000_u64).to_ne_bytes();
    let cmp_bid64 = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            8,
            KeyDirection::Ascending,
            SortKeyType::FloatDecimal16,
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(
        cmp_bid64.compare_checked(&bid64_neg, &bid64_pos)?,
        Ordering::Less
    );
    assert!(cmp_bid64.compare_checked(&[0; 2], &bid64_pos).is_err());
    assert!(cmp_bid64.compare_checked(&bid64_nan, &bid64_pos).is_err());

    let bid128_neg =
        Decimal128Bid::from_fixed_decimal(&neg_v, RoundingMode::NearestEven)?.to_ne_bytes();
    let bid128_pos =
        Decimal128Bid::from_fixed_decimal(&pos_v, RoundingMode::NearestEven)?.to_ne_bytes();
    let bid128_nan = (0x7C00_0000_0000_0000_0000_0000_0000_0000_u128).to_ne_bytes();
    let cmp_bid128 = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            16,
            KeyDirection::Ascending,
            SortKeyType::FloatDecimal34,
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert_eq!(
        cmp_bid128.compare_checked(&bid128_neg, &bid128_pos)?,
        Ordering::Less
    );
    assert!(cmp_bid128.compare_checked(&[0; 6], &bid128_pos).is_err());
    assert!(
        cmp_bid128
            .compare_checked(&bid128_nan, &bid128_pos)
            .is_err()
    );
    Ok(())
}

/// Verifies multi-key cascading tie-breaking and `sort_fixed_stride_table` (both stable and unstable).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn multi_key_cascading_and_fixed_stride_table_sort() -> Result<()> {
    // Major key: bytes 0..2 ASCENDING; Minor key: bytes 2..4 DESCENDING; Payload: byte 4.
    let cmp_stable = SortComparator::try_new(
        vec![
            SortKeySpec::try_new(
                0,
                2,
                KeyDirection::Ascending,
                SortKeyType::alphanumeric_ascii(),
            )?,
            SortKeySpec::try_new(
                2,
                2,
                KeyDirection::Descending,
                SortKeyType::alphanumeric_ascii(),
            )?,
        ],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;

    assert!(cmp_stable.sort_fixed_stride_table(&mut [], 0, 0).is_err());
    assert!(
        cmp_stable
            .sort_fixed_stride_table(&mut [], usize::MAX, 2)
            .is_err()
    );
    let mut tiny = [0_u8; 4];
    assert!(cmp_stable.sort_fixed_stride_table(&mut tiny, 2, 5).is_err());
    cmp_stable.sort_fixed_stride_table(&mut tiny, 0, 4)?;
    cmp_stable.sort_fixed_stride_table(&mut tiny, 1, 4)?;

    let mut table = Vec::new();
    for rec in [b"BB10a", b"AA10x", b"AA20y", b"AA10z"] {
        table.extend_from_slice(rec);
    }
    cmp_stable.sort_fixed_stride_table(&mut table, 4, 5)?;
    assert_eq!(&table, b"AA20yAA10xAA10zBB10a");

    let cmp_unstable = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::Arbitrary,
    )?;
    let mut table2 = b"CCDDAA".to_vec();
    cmp_unstable.sort_fixed_stride_table(&mut table2, 3, 2)?;
    assert_eq!(&table2, b"AACCDD");
    Ok(())
}

/// Verifies `SortMemoryLimit`, `RecordLengthBounds`, `SortReturnStatus`, and `SortSessionConfig` parsing/validation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn memory_limit_record_bounds_and_config_validation() -> Result<()> {
    assert_eq!(SortMemoryLimit::default(), SortMemoryLimit::DEFAULT);
    assert_eq!(SortMemoryLimit::DEFAULT.as_bytes(), 128 * 1024 * 1024);
    assert!(SortMemoryLimit::try_new(0).is_err());
    assert_eq!(SortMemoryLimit::try_new(256)?.as_bytes(), 256);

    assert_eq!(SortMemoryLimit::parse_str(" 512 ")?.as_bytes(), 512);
    assert_eq!(SortMemoryLimit::parse_str("512B")?.as_bytes(), 512);
    assert_eq!(SortMemoryLimit::parse_str("4k")?.as_bytes(), 4096);
    assert_eq!(SortMemoryLimit::parse_str("4KB")?.as_bytes(), 4096);
    assert_eq!(SortMemoryLimit::parse_str("4KiB")?.as_bytes(), 4096);
    assert_eq!(
        SortMemoryLimit::parse_str("2M")?.as_bytes(),
        2 * 1024 * 1024
    );
    assert_eq!(
        SortMemoryLimit::parse_str("2MiB")?.as_bytes(),
        2 * 1024 * 1024
    );
    assert_eq!(
        SortMemoryLimit::parse_str("1G")?.as_bytes(),
        1024 * 1024 * 1024
    );
    assert!(SortMemoryLimit::parse_str("").is_err());
    assert!(SortMemoryLimit::parse_str("0M").is_err());
    assert!(SortMemoryLimit::parse_str("16T").is_err());
    assert!(SortMemoryLimit::parse_str(&format!("{}G", usize::MAX)).is_err());

    assert_eq!(
        SortMemoryLimit::from_env_value(None)?,
        SortMemoryLimit::DEFAULT
    );
    assert_eq!(
        SortMemoryLimit::from_env_value(Some("8K"))?.as_bytes(),
        8192
    );
    assert!(SortMemoryLimit::from_env_value(Some("bad")).is_err());
    let _ignored = SortMemoryLimit::from_env()?;

    assert!(RecordLengthBounds::try_new(0, 10).is_err());
    assert!(RecordLengthBounds::try_new(12, 10).is_err());
    assert!(RecordLengthBounds::try_new(1, RecordLengthBounds::MAX_RECORD_BYTES + 1).is_err());
    let bounds = RecordLengthBounds::fixed(8)?;
    assert_eq!(bounds.min_bytes(), 8);
    assert_eq!(bounds.max_bytes(), 8);
    bounds.validate_record(b"12345678")?;
    assert!(bounds.validate_record(b"short").is_err());
    assert!(bounds.validate_record(b"way-too-long").is_err());

    assert_eq!(SortReturnStatus::default(), SortReturnStatus::Success0);
    assert_eq!(SortReturnStatus::from_code(0), SortReturnStatus::Success0);
    assert_eq!(SortReturnStatus::from_code(16), SortReturnStatus::Failed16);
    assert_eq!(SortReturnStatus::Success0.as_code(), 0);
    assert_eq!(SortReturnStatus::Failed16.as_code(), 16);
    assert!(!SortReturnStatus::Success0.is_failed());
    assert!(SortReturnStatus::Failed16.is_failed());

    let dir = make_scratch_dir("cfg")?;
    let cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(1024)?)
        .with_spill_dir(dir.clone())
        .with_max_merge_fan_in(4)?;
    assert_eq!(cfg.record_bounds(), bounds);
    assert_eq!(cfg.memory_limit().as_bytes(), 1024);
    assert_eq!(cfg.spill_dir(), dir.as_path());
    assert_eq!(cfg.max_merge_fan_in(), 4);
    assert!(
        SortSessionConfig::new(bounds)
            .with_max_merge_fan_in(1)
            .is_err()
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies pure in-memory `SortSession` (both `InOrder` and `Arbitrary`), `SORT-RETURN`, and state guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sort_session_in_memory_and_lifecycle_guards() -> Result<()> {
    let dir = make_scratch_dir("inmem")?;
    let cmp_stable = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let cfg = SortSessionConfig::new(RecordLengthBounds::try_new(3, 6)?)
        .with_memory_limit(SortMemoryLimit::try_new(4096)?)
        .with_spill_dir(dir.clone());

    let mut session = SortSession::new_sort(cmp_stable.clone(), cfg.clone());
    assert_eq!(session.state(), SortSessionState::AcceptingInput);
    assert_eq!(session.sort_return(), SortReturnStatus::Success0);
    assert_eq!(session.comparator(), &cmp_stable);
    assert_eq!(session.config(), &cfg);
    assert!(session.return_next().is_err());
    assert!(session.collect_remaining().is_err());
    assert!(session.begin_merge_run().is_err());
    assert!(session.push_merge_record(b"AA1").is_err());
    assert!(session.release(b"X").is_err());

    session.set_sort_return(SortReturnStatus::Success0);
    for rec in [&b"BB1"[..], b"AA1", b"AA2", b"BB2", b"AA3"] {
        session.release(rec)?;
    }
    assert_eq!(session.spilled_run_count(), 0);
    assert!(!session.session_spill_dir().exists());

    session.finish_input()?;
    assert_eq!(session.state(), SortSessionState::ReturningOutput);
    assert!(session.finish_input().is_err());
    assert!(session.release(b"CC1").is_err());

    let sorted = session.collect_remaining()?;
    assert_eq!(
        sorted,
        vec![
            b"AA1".to_vec(),
            b"AA2".to_vec(),
            b"AA3".to_vec(),
            b"BB1".to_vec(),
            b"BB2".to_vec(),
        ]
    );
    assert_eq!(session.state(), SortSessionState::Completed);
    assert_eq!(session.return_next()?, None);
    session.close();
    assert_eq!(session.state(), SortSessionState::Completed);

    // Unstable Arbitrary in-memory path + early close + SORT-RETURN = 16 abort.
    let cmp_arb = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Descending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::Arbitrary,
    )?;
    let mut s_arb = SortSession::new_sort(cmp_arb, cfg);
    s_arb.release(b"AA1")?;
    s_arb.release(b"CC1")?;
    s_arb.release(b"BB1")?;
    s_arb.finish_input()?;
    assert_eq!(s_arb.return_next()?, Some(b"CC1".to_vec()));
    s_arb.set_sort_return(SortReturnStatus::Failed16);
    assert_eq!(s_arb.state(), SortSessionState::Aborted);
    assert_eq!(s_arb.sort_return(), SortReturnStatus::Failed16);
    assert!(s_arb.return_next().is_err());
    assert!(s_arb.finish_input().is_err());
    s_arb.close();
    assert_eq!(s_arb.state(), SortSessionState::Aborted);

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies external spill-file sorting, multi-pass compaction (`fan_in = 2`), and global `WITH DUPLICATES IN ORDER`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sort_session_external_spill_multi_pass_compaction_and_stability() -> Result<()> {
    let dir = make_scratch_dir("spill")?;
    // Key on first 2 bytes; bytes 2..6 carry a 4-digit arrival sequence tag ("0000".."0029").
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    // Each record is 6 bytes; limit = 15 bytes -> max 2 records per in-memory run!
    // 11 records -> 6 spilled runs; fan_in = 2 forces multi-pass compaction (6 -> 3 -> 2 -> final)!
    let cfg = SortSessionConfig::new(RecordLengthBounds::fixed(6)?)
        .with_memory_limit(SortMemoryLimit::try_new(15)?)
        .with_spill_dir(dir.clone())
        .with_max_merge_fan_in(2)?;

    let mut session = SortSession::new_sort(cmp, cfg);
    let keys = [
        "CC", "AA", "BB", "AA", "CC", "BB", "AA", "BB", "CC", "AA", "BB",
    ];
    for (seq, k) in keys.iter().enumerate() {
        let rec = format!("{k}{seq:04}");
        session.release(rec.as_bytes())?;
    }
    // 5 spills happened during `release`, plus 1 trailing spill during `finish_input` = 6 total runs.
    assert_eq!(session.spilled_run_count(), 5);
    let spill_dir_path = session.session_spill_dir().to_path_buf();
    assert!(spill_dir_path.is_dir());

    session.finish_input()?;
    assert_eq!(session.spilled_run_count(), 6);

    let out = session.collect_remaining()?;
    let expected = vec![
        b"AA0001".to_vec(),
        b"AA0003".to_vec(),
        b"AA0006".to_vec(),
        b"AA0009".to_vec(),
        b"BB0002".to_vec(),
        b"BB0005".to_vec(),
        b"BB0007".to_vec(),
        b"BB0010".to_vec(),
        b"CC0000".to_vec(),
        b"CC0004".to_vec(),
        b"CC0008".to_vec(),
    ];
    assert_eq!(out, expected);
    // Spill directory is automatically removed when ReturningOutput reaches EOF!
    assert!(!spill_dir_path.exists());

    // Also verify 5 runs with fan_in = 2 (exercises the odd-remainder `[single_path]` chunk arm!).
    let cmp2 = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let cfg2 = SortSessionConfig::new(RecordLengthBounds::fixed(4)?)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(dir.clone())
        .with_max_merge_fan_in(2)?;
    let mut s5 = SortSession::new_sort(cmp2, cfg2);
    for rec in [b"EE01", b"DD02", b"CC03", b"BB04", b"AA05"] {
        s5.release(rec)?;
    }
    s5.finish_input()?;
    assert_eq!(s5.spilled_run_count(), 5);
    assert_eq!(
        s5.collect_remaining()?,
        vec![
            b"AA05".to_vec(),
            b"BB04".to_vec(),
            b"CC03".to_vec(),
            b"DD02".to_vec(),
            b"EE01".to_vec(),
        ]
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `MERGE` sessions across multiple pre-sorted streams (including empty streams and ISO `USING` tie precedence).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn merge_session_multi_stream_tie_precedence_and_empty_runs() -> Result<()> {
    let dir = make_scratch_dir("merge")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let cfg = SortSessionConfig::new(RecordLengthBounds::fixed(4)?).with_spill_dir(dir.clone());

    // Empty MERGE session (zero runs) transitions cleanly and yields None.
    let mut empty_merge = SortSession::new_merge(cmp.clone(), cfg.clone());
    assert_eq!(empty_merge.state(), SortSessionState::AcceptingMergeRuns);
    assert!(empty_merge.release(b"AA01").is_err());
    assert!(empty_merge.push_merge_record(b"AA01").is_err());
    empty_merge.finish_input()?;
    assert_eq!(empty_merge.return_next()?, None);

    // 5-stream MERGE (4 non-empty + 1 empty, exercising 3+ node heap sift-down left vs right child + USING file precedence).
    let mut merge = SortSession::new_merge(cmp, cfg);
    // Stream 0 via streaming begin_merge_run + push_merge_record (left open for next begin_merge_run to flush!).
    merge.begin_merge_run()?;
    assert!(merge.push_merge_record(b"X").is_err());
    merge.push_merge_record(b"BBf0")?;
    merge.push_merge_record(b"FFf0")?;
    // Stream 1: empty run!
    merge.begin_merge_run()?;
    // Stream 2: batch add_merge_run.
    merge.add_merge_run(&[b"AAf2".to_vec(), b"DDf2".to_vec(), b"GGf2".to_vec()])?;
    // Stream 3: batch add_merge_run (smaller head than stream 0/4 so right child < left child is exercised!).
    merge.add_merge_run(&[b"BBf3".to_vec(), b"CCf3".to_vec()])?;
    // Stream 4: open trailing streaming run flushed by finish_input.
    merge.begin_merge_run()?;
    merge.push_merge_record(b"AAf4")?;
    merge.push_merge_record(b"BBf4")?;
    merge.push_merge_record(b"EEf4")?;

    merge.finish_input()?;
    assert!(merge.begin_merge_run().is_err());
    let merged = merge.collect_remaining()?;
    assert_eq!(
        merged,
        vec![
            b"AAf2".to_vec(),
            b"AAf4".to_vec(),
            b"BBf0".to_vec(),
            b"BBf3".to_vec(),
            b"BBf4".to_vec(),
            b"CCf3".to_vec(),
            b"DDf2".to_vec(),
            b"EEf4".to_vec(),
            b"FFf0".to_vec(),
            b"GGf2".to_vec(),
        ]
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises 4-way and 6-way non-empty merges so `MergeHeap::pop_min` covers both `right_smaller` and interior `break` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn merge_heap_sift_down_right_child_and_interior_stop() -> Result<()> {
    let dir = make_scratch_dir("heap-sift")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let cfg = SortSessionConfig::new(RecordLengthBounds::fixed(4)?).with_spill_dir(dir.clone());

    let mut merge_right = SortSession::new_merge(cmp.clone(), cfg.clone());
    for rec in [b"DDf0", b"AAf1", b"BBf2", b"EEf3"] {
        merge_right.add_merge_run(&[rec.to_vec()])?;
    }
    merge_right.finish_input()?;
    assert_eq!(
        merge_right.collect_remaining()?,
        vec![
            b"AAf1".to_vec(),
            b"BBf2".to_vec(),
            b"DDf0".to_vec(),
            b"EEf3".to_vec(),
        ]
    );

    // 6-stream merge ["AAf0", "BBf1", "CCf2", "FFf3", "GGf4", "EEf5"]:
    // Popping "AAf0" moves "EEf5" (from subtree 2) to root, swaps with "BBf1" (idx 1),
    // and stops above idx 1's children ("FFf3", "GGf4") because "EEf5" < "FFf3".
    let mut merge_six = SortSession::new_merge(cmp, cfg);
    for rec in [b"AAf0", b"BBf1", b"CCf2", b"FFf3", b"GGf4", b"EEf5"] {
        merge_six.add_merge_run(&[rec.to_vec()])?;
    }
    merge_six.finish_input()?;
    assert_eq!(
        merge_six.collect_remaining()?,
        vec![
            b"AAf0".to_vec(),
            b"BBf1".to_vec(),
            b"CCf2".to_vec(),
            b"EEf5".to_vec(),
            b"FFf3".to_vec(),
            b"GGf4".to_vec(),
        ]
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies deterministic directory-creation and spill-file write error handling in `SortSession`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn spill_directory_and_write_fault_detection() -> Result<()> {
    let dir = make_scratch_dir("write-faults")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let bounds = RecordLengthBounds::try_new(4, 8)?;

    let blocker_file = dir.join("not_a_directory");
    fs::write(&blocker_file, b"file")?;
    let bad_dir_cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(blocker_file);

    let mut s_dir_err = SortSession::new_sort(cmp.clone(), bad_dir_cfg.clone());
    s_dir_err.release(b"AAAA")?;
    assert!(s_dir_err.release(b"BBBB").is_err());

    let mut m_dir_err = SortSession::new_merge(cmp.clone(), bad_dir_cfg);
    assert!(m_dir_err.add_merge_run(&[b"AAAA".to_vec()]).is_err());

    let ok_cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(dir.clone());

    let mut m_write_err = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    fs::create_dir_all(m_write_err.next_spill_file_path())?;
    m_write_err.begin_merge_run()?;
    m_write_err.push_merge_record(b"AAAA")?;
    assert!(m_write_err.begin_merge_run().is_err());

    let mut m_fin_err = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    fs::create_dir_all(m_fin_err.next_spill_file_path())?;
    m_fin_err.begin_merge_run()?;
    m_fin_err.push_merge_record(b"AAAA")?;
    assert!(m_fin_err.finish_input().is_err());

    let mut s_fin_err = SortSession::new_sort(cmp, ok_cfg);
    s_fin_err.release(b"BBBB")?;
    s_fin_err.release(b"AAAA")?;
    fs::create_dir_all(s_fin_err.next_spill_file_path())?;
    assert!(s_fin_err.finish_input().is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies missing-file, bad-magic, out-of-bounds length, truncated-frame, and compaction read fault detection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn spill_corrupt_frame_and_compaction_fault_detection() -> Result<()> {
    let dir = make_scratch_dir("read-faults")?;
    let cmp = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            2,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    let bounds = RecordLengthBounds::try_new(4, 8)?;
    let ok_cfg = SortSessionConfig::new(bounds)
        .with_memory_limit(SortMemoryLimit::try_new(4)?)
        .with_spill_dir(dir.clone());

    let mut s_missing = SortSession::new_sort(cmp.clone(), ok_cfg.clone());
    let run0_missing = s_missing.next_spill_file_path();
    s_missing.release(b"BBBB")?;
    s_missing.release(b"AAAA")?;
    fs::remove_file(&run0_missing)?;
    assert!(s_missing.finish_input().is_err());

    let mut m_missing = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    let m_run0 = m_missing.next_spill_file_path();
    m_missing.add_merge_run(&[b"AAAA".to_vec()])?;
    fs::remove_file(&m_run0)?;
    assert!(m_missing.finish_input().is_err());

    for corrupt_payload in [
        b"COB".to_vec(),
        b"BADMAGIC".to_vec(),
        b"COBSRUN1\x01".to_vec(),
        [&b"COBSRUN1"[..], &2_u32.to_le_bytes()].concat(),
        [&b"COBSRUN1"[..], &20_u32.to_le_bytes()].concat(),
        [&b"COBSRUN1"[..], &4_u32.to_le_bytes(), b"AA"].concat(),
    ] {
        let mut m_corrupt = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
        let p_corrupt = m_corrupt.next_spill_file_path();
        m_corrupt.add_merge_run(&[b"AAAA".to_vec()])?;
        fs::write(&p_corrupt, corrupt_payload)?;
        assert!(m_corrupt.finish_input().is_err());
    }

    let mut bad_second_frame = Vec::from(&b"COBSRUN1"[..]);
    bad_second_frame.extend_from_slice(&4_u32.to_le_bytes());
    bad_second_frame.extend_from_slice(b"AAAA");
    bad_second_frame.extend_from_slice(&4_u32.to_le_bytes());
    bad_second_frame.extend_from_slice(b"B");

    let mut m_trunc2 = SortSession::new_merge(cmp.clone(), ok_cfg.clone());
    let p_trunc2 = m_trunc2.next_spill_file_path();
    m_trunc2.add_merge_run(&[b"AAAA".to_vec()])?;
    fs::write(&p_trunc2, &bad_second_frame)?;
    m_trunc2.finish_input()?;
    assert!(m_trunc2.collect_remaining().is_err());

    let compact_cfg = ok_cfg.with_max_merge_fan_in(2)?;
    let mut m_comp_open_err = SortSession::new_merge(cmp.clone(), compact_cfg.clone());
    let missing_first_run = m_comp_open_err.next_spill_file_path();
    m_comp_open_err.add_merge_run(&[b"AAAA".to_vec()])?;
    m_comp_open_err.add_merge_run(&[b"BBBB".to_vec()])?;
    m_comp_open_err.add_merge_run(&[b"CCCC".to_vec()])?;
    fs::remove_file(&missing_first_run)?;
    assert!(m_comp_open_err.finish_input().is_err());

    let mut m_comp_next_err = SortSession::new_merge(cmp, compact_cfg);
    let corrupt_second_rec_run = m_comp_next_err.next_spill_file_path();
    m_comp_next_err.add_merge_run(&[b"AAAA".to_vec()])?;
    m_comp_next_err.add_merge_run(&[b"BBBB".to_vec()])?;
    m_comp_next_err.add_merge_run(&[b"CCCC".to_vec()])?;
    fs::write(&corrupt_second_rec_run, &bad_second_frame)?;
    assert!(m_comp_next_err.finish_input().is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `PrimaryKeyFastPrefix`, `ArenaRecordEntry`, `RecordArena` growth/reservation, and `Arbitrary` vs `InOrder` ties.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn record_arena_and_primary_key_fast_prefix_cover_all_branches() -> Result<()> {
    assert_eq!(size_of::<ArenaRecordEntry>(), 20);
    let e_valid =
        ArenaRecordEntry::new(10, 32, 7, FastPrefixValidity::Valid, 0x0102_0304_0506_0708);
    assert_eq!(e_valid.byte_len(), 32);
    assert_eq!(e_valid.prefix_validity(), FastPrefixValidity::Valid);
    assert_eq!(e_valid.key_prefix_be(), 0x0102_0304_0506_0708);
    let e_fb = ArenaRecordEntry::new(0, 16, 1, FastPrefixValidity::Fallback, 0);
    assert_eq!(e_fb.prefix_validity(), FastPrefixValidity::Fallback);

    // RecordArena reserve_exact (initial vs smaller no-op) + dynamic >64 KiB payload & >2048 entries step growth.
    let mut arena = RecordArena::new();
    arena.reserve_exact(128, 8);
    arena.reserve_exact(64, 4);
    arena.clear();

    let mut step_arena = RecordArena::new();
    let alpha_fp = PrimaryKeyFastPrefix::NativeAlphanumeric {
        offset: 0,
        length: 4,
        space_byte: b' ',
        direction: KeyDirection::Ascending,
        exhaustive: true,
    };
    let chunk36 = [b'M'; 36];
    for _ in 0..2050 {
        step_arena.push_record(&chunk36, alpha_fp);
    }
    assert_eq!(step_arena.len(), 2050);
    assert_eq!(step_arena.payload_len(), 2050 * 36);

    exercise_fast_prefix_zoned_unsupported_and_ties()
}

/// Exercises `UnsignedAsciiZoned`, `Unsupported`, `>8`-byte prefixes, short records, non-digit fallbacks, and `reserve_for_input_bytes`.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new`, `release` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_fast_prefix_zoned_unsupported_and_ties() -> Result<()> {
    let uz_layout = ZonedLayout {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::try_new(0)?,
        sign: SignPlacement::Unsigned,
        dialect: OverpunchDialect::AsciiGnu,
        blank_zero: BlankZeroMode::RetainZero,
    };
    let uz_key4 =
        SortKeySpec::try_new(0, 4, KeyDirection::Ascending, SortKeyType::Zoned(uz_layout))?;
    let uz_desc4 = SortKeySpec::try_new(
        0,
        4,
        KeyDirection::Descending,
        SortKeyType::Zoned(uz_layout),
    )?;
    let uz10_layout = ZonedLayout {
        digits: DigitCount::try_new(10)?,
        ..uz_layout
    };
    let uz_key10 = SortKeySpec::try_new(
        0,
        10,
        KeyDirection::Ascending,
        SortKeyType::Zoned(uz10_layout),
    )?;

    let fp_uz4 = PrimaryKeyFastPrefix::compile(&uz_key4, true, &AlphabetTable::native_ascii());
    let fp_uz_desc =
        PrimaryKeyFastPrefix::compile(&uz_desc4, false, &AlphabetTable::native_ascii());
    assert!(fp_uz4.is_exhaustive());
    assert!(!fp_uz_desc.is_exhaustive());
    assert_eq!(fp_uz4.extract(b"12").0, FastPrefixValidity::Fallback);
    assert_eq!(fp_uz4.extract(b"12A4").0, FastPrefixValidity::Fallback);
    assert_eq!(fp_uz4.extract(b"1234").0, FastPrefixValidity::Valid);
    assert_eq!(fp_uz_desc.extract(b"1234").0, FastPrefixValidity::Valid);

    let fp_unsup = PrimaryKeyFastPrefix::compile(&uz_key4, true, &AlphabetTable::ebcdic_cp037());
    let alpha_ebcdic = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            4,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::ebcdic_cp037(),
        DuplicatesOrder::Arbitrary,
    )?;
    assert_eq!(
        alpha_ebcdic.primary_fast_prefix(),
        PrimaryKeyFastPrefix::Unsupported
    );
    assert!(!PrimaryKeyFastPrefix::Unsupported.is_exhaustive());
    assert_eq!(
        PrimaryKeyFastPrefix::Unsupported.extract(b"ABCD"),
        (FastPrefixValidity::Fallback, 0)
    );
    _ = fp_unsup;

    // Exhaustive Valid-Valid tie with DuplicatesOrder::Arbitrary AND non-digit Fallback mixed with Valid!
    let cmp_uz_arb = SortComparator::try_new(
        vec![uz_key4],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::Arbitrary,
    )?;
    let cfg_var = SortSessionConfig::new(RecordLengthBounds::try_new(2, 12)?);
    // 2-element [Fallback, Valid] guarantees `compare_arena_entries(a = Valid, b = Fallback)` hits L265 F!
    let mut sess_vf = SortSession::new_sort(cmp_uz_arb.clone(), cfg_var.clone());
    sess_vf.release(b"001AX")?;
    sess_vf.release(b"0050A")?;
    sess_vf.finish_input()?;
    assert_eq!(sess_vf.collect_remaining()?.len(), 2);

    let mut sess_arb = SortSession::new_sort(cmp_uz_arb, cfg_var.clone());
    sess_arb.reserve_for_input_bytes(0);
    sess_arb.reserve_for_input_bytes(512);
    assert!(sess_arb.add_merge_run(&[]).is_err());
    for rec in [
        &b"0050A"[..],
        &b"0050B"[..],
        &b"0012X"[..],
        &b"001AX"[..],
        &b"99"[..],
    ] {
        sess_arb.release(rec)?;
    }
    sess_arb.reserve_for_input_bytes(512);
    sess_arb.finish_input()?;
    assert_eq!(sess_arb.collect_remaining()?.len(), 5);

    // Non-exhaustive (>8 byte UnsignedAsciiZoned) equal 8-byte prefix + unequal & equal full records (InOrder & Arbitrary)!
    for dup_mode in [DuplicatesOrder::InOrder, DuplicatesOrder::Arbitrary] {
        let cmp10 =
            SortComparator::try_new(vec![uz_key10], AlphabetTable::native_ascii(), dup_mode)?;
        let mut s10 = SortSession::new_sort(cmp10, cfg_var.clone());
        for rec in [&b"1234567899"[..], &b"1234567801"[..], &b"1234567801"[..]] {
            s10.release(rec)?;
        }
        s10.finish_input()?;
        let out10 = s10.collect_remaining()?;
        assert_eq!(out10.first().map(Vec::as_slice), Some(&b"1234567801"[..]));
        assert_eq!(out10.get(2).map(Vec::as_slice), Some(&b"1234567899"[..]));
    }

    // MERGE session reserve_for_input_bytes no-op & add_merge_run push_merge_record error propagation!
    let mut m_err = SortSession::new_merge(alpha_ebcdic, cfg_var);
    m_err.reserve_for_input_bytes(512);
    assert!(m_err.add_merge_run(&[b"X".to_vec()]).is_err());
    Ok(())
}

/// Covers `try_decode_packed_i64` and `try_decode_binary_ord_u64` across all layouts and malformed inputs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_fast_packed_and_binary_decoders_cover_all_branches() -> Result<()> {
    use coblang_sort::{PackedPrefixWidth, try_decode_binary_ord_u64, try_decode_packed_i64};

    assert_eq!(PackedPrefixWidth::FourBytes.byte_len(), 4);
    assert_eq!(PackedPrefixWidth::EightBytes.byte_len(), 8);

    // COMP-6 odd (3 digits -> 2 bytes, skip_first_hi=true) & even (4 digits -> 2 bytes, skip_first_hi=false).
    let c6_odd = PackedLayout {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp6Unsigned,
    };
    let c6_even = PackedLayout {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp6Unsigned,
    };
    assert_eq!(try_decode_packed_i64(&[0x01], c6_odd), None);
    assert_eq!(try_decode_packed_i64(&[0xA1, 0x23], c6_odd), None);
    assert_eq!(try_decode_packed_i64(&[0x1A, 0x23], c6_odd), None);
    assert_eq!(try_decode_packed_i64(&[0x91, 0x23], c6_odd), Some(123));
    assert_eq!(try_decode_packed_i64(&[0x12, 0x34], c6_even), Some(1234));

    // COMP-3 1-digit (`idx == last_idx == 0`), even-digit (`skip_first_hi`), signed `-0` & negative, unsigned, and invalid nibbles.
    let c3_d1 = PackedLayout {
        digits: DigitCount::try_new(1)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Signed,
    };
    let c3_d2_even = PackedLayout {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Signed,
    };
    let c3_d3_odd = PackedLayout {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Unsigned,
    };
    assert_eq!(try_decode_packed_i64(&[0x5D], c3_d1), Some(-5));
    assert_eq!(try_decode_packed_i64(&[0x0D], c3_d1), Some(0));
    assert_eq!(try_decode_packed_i64(&[0xAD], c3_d1), None);
    assert_eq!(try_decode_packed_i64(&[0x59], c3_d1), None);
    assert_eq!(try_decode_packed_i64(&[0x94, 0x2B], c3_d2_even), Some(-42));
    assert_eq!(try_decode_packed_i64(&[0xA4, 0x2C], c3_d2_even), None);
    assert_eq!(try_decode_packed_i64(&[0x0A, 0x2C], c3_d2_even), None);
    assert_eq!(try_decode_packed_i64(&[0x12, 0x3D], c3_d3_odd), Some(123));

    // Binary LE/BE, Signed/Unsigned, negative/positive, and wrong length.
    for (order, sign) in [
        (BinaryByteOrder::NativeEndian, BinarySignMode::Signed),
        (BinaryByteOrder::BigEndian, BinarySignMode::Signed),
        (BinaryByteOrder::BigEndian, BinarySignMode::Unsigned),
    ] {
        let bl = BinaryLayout {
            byte_width: 2,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign,
            byte_order: order,
            trunc: BinaryTruncMode::FullBinaryRange,
        };
        assert_eq!(try_decode_binary_ord_u64(&[0x01], bl), None);
        let neg = try_decode_binary_ord_u64(&[0xFF, 0xFE], bl);
        let pos = try_decode_binary_ord_u64(&[0x00, 0x05], bl);
        assert!(neg.is_some() && pos.is_some());
    }
    Ok(())
}

/// Covers 128-bit `CompositeKeyFastPrefix` compilation, extraction, `secondary_prefixes` growth, and fallback paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_composite_multikey_prefix_and_arena_sorting() -> Result<()> {
    use coblang_sort::CompositeKeyFastPrefix;

    let empty_cp = CompositeKeyFastPrefix::compile(&[], &AlphabetTable::native_ascii());
    assert!(!empty_cp.is_enabled());
    assert!(!empty_cp.is_exhaustive());
    assert_eq!(
        empty_cp.extract(b"ABCD", &AlphabetTable::native_ascii()),
        (FastPrefixValidity::Fallback, 0, 0)
    );

    // Unsupported primary (`FloatLong`), truncated Alphanumeric (`>16` bytes), and `rem` overflow on Packed/Binary/Zoned.
    let fl_key = SortKeySpec::try_new(0, 8, KeyDirection::Ascending, SortKeyType::FloatLong)?;
    assert!(
        !CompositeKeyFastPrefix::compile(&[fl_key], &AlphabetTable::native_ascii()).is_enabled()
    );
    let a20_key = SortKeySpec::try_new(
        0,
        20,
        KeyDirection::Descending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let a14_key = SortKeySpec::try_new(
        0,
        14,
        KeyDirection::Ascending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let p4_layout = PackedLayout {
        digits: DigitCount::try_new(5)?,
        scale: ScaleFactor::ZERO,
        kind: PackedKind::Comp3Signed,
    };
    let p11_layout = PackedLayout {
        digits: DigitCount::try_new(11)?,
        scale: ScaleFactor::try_new(2)?,
        kind: PackedKind::Comp3Signed,
    };
    let b4_layout = BinaryLayout {
        byte_width: 4,
        digits: DigitCount::try_new(8)?,
        scale: ScaleFactor::ZERO,
        sign: BinarySignMode::Unsigned,
        byte_order: BinaryByteOrder::BigEndian,
        trunc: BinaryTruncMode::FullBinaryRange,
    };
    let z4_layout = ZonedLayout {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: SignPlacement::Unsigned,
        dialect: OverpunchDialect::AsciiGnu,
        blank_zero: BlankZeroMode::RetainZero,
    };
    let z12_layout = ZonedLayout {
        digits: DigitCount::try_new(12)?,
        ..z4_layout
    };
    let p4_key = SortKeySpec::try_new(
        14,
        3,
        KeyDirection::Ascending,
        SortKeyType::Packed(p4_layout),
    )?;
    let b4_key = SortKeySpec::try_new(
        14,
        4,
        KeyDirection::Descending,
        SortKeyType::Binary(b4_layout),
    )?;
    let z4_key = SortKeySpec::try_new(
        14,
        4,
        KeyDirection::Descending,
        SortKeyType::Zoned(z4_layout),
    )?;
    let z12_key = SortKeySpec::try_new(
        0,
        12,
        KeyDirection::Ascending,
        SortKeyType::Zoned(z12_layout),
    )?;

    for tail_k in [p4_key, b4_key, z4_key] {
        let cp =
            CompositeKeyFastPrefix::compile(&[a14_key, tail_k], &AlphabetTable::ebcdic_cp037());
        assert!(!cp.is_exhaustive());
        assert_eq!(cp.first_uncovered_key(), 1);
    }
    let cp_trunc = CompositeKeyFastPrefix::compile(&[a20_key], &AlphabetTable::ebcdic_cp037());
    assert!(cp_trunc.uses_low_word() && !cp_trunc.is_exhaustive());
    assert_eq!(
        cp_trunc.extract(b"ABCD", &AlphabetTable::ebcdic_cp037()).0,
        FastPrefixValidity::Valid
    );
    let _ignored =
        CompositeKeyFastPrefix::compile(&[z12_key, a14_key], &AlphabetTable::native_ascii());
    exercise_uncompiled_wide_and_signed_keys(z4_layout)?;
    exercise_composite_3key_sort_and_growth(p4_layout, p11_layout, b4_layout, z4_layout)
}

/// Covers `>18`-digit `Packed`, `>8`-byte `Binary`, signed `Zoned`, and `rem == 0` 4th-key stop in `CompositeKeyFastPrefix::compile`.
///
/// # Arguments
///
/// * `z4_layout` - Base unsigned zoned layout cloned for signed test.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_uncompiled_wide_and_signed_keys(z4_layout: ZonedLayout) -> Result<()> {
    use coblang_sort::CompositeKeyFastPrefix;

    let p20 = SortKeySpec::try_new(
        0,
        11,
        KeyDirection::Ascending,
        SortKeyType::Packed(PackedLayout {
            digits: DigitCount::try_new(20)?,
            scale: ScaleFactor::ZERO,
            kind: PackedKind::Comp3Signed,
        }),
    )?;
    let b16 = SortKeySpec::try_new(
        0,
        16,
        KeyDirection::Ascending,
        SortKeyType::Binary(BinaryLayout {
            byte_width: 16,
            digits: DigitCount::try_new(30)?,
            scale: ScaleFactor::ZERO,
            sign: BinarySignMode::Signed,
            byte_order: BinaryByteOrder::NativeEndian,
            trunc: BinaryTruncMode::FullBinaryRange,
        }),
    )?;
    let zs = SortKeySpec::try_new(
        0,
        4,
        KeyDirection::Ascending,
        SortKeyType::Zoned(ZonedLayout {
            sign: SignPlacement::EmbeddedTrailing,
            ..z4_layout
        }),
    )?;
    let z20 = SortKeySpec::try_new(
        0,
        20,
        KeyDirection::Ascending,
        SortKeyType::Zoned(ZonedLayout {
            digits: DigitCount::try_new(20)?,
            ..z4_layout
        }),
    )?;
    for k in [p20, b16, zs, z20] {
        assert!(
            !CompositeKeyFastPrefix::compile(&[k], &AlphabetTable::native_ascii()).is_enabled()
        );
        let wide_cmp = SortComparator::try_new(
            vec![k],
            AlphabetTable::native_ascii(),
            DuplicatesOrder::Arbitrary,
        )?;
        assert_eq!(
            wide_cmp.compare_records(&[0xFF; 20], &[0xFF; 20]),
            Ordering::Equal
        );
    }
    let a16 = SortKeySpec::try_new(
        0,
        16,
        KeyDirection::Ascending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let a4 = SortKeySpec::try_new(
        16,
        4,
        KeyDirection::Ascending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let cp_full = CompositeKeyFastPrefix::compile(&[a16, a4], &AlphabetTable::native_ascii());
    assert!(!cp_full.is_exhaustive());
    assert_eq!(cp_full.first_uncovered_key(), 1);
    Ok(())
}

/// Exercises 3-key exhaustive `bench_12`-style sorting, `>2048`-entry `secondary_prefixes` growth, and non-exhaustive fallback.
///
/// # Arguments
///
/// * `p4_layout` - 5-digit `COMP-3` layout (`4`-byte normalized prefix).
/// * `p11_layout` - 11-digit `COMP-3` layout (`8`-byte normalized prefix).
/// * `b4_layout` - 4-byte unsigned binary layout.
/// * `z4_layout` - 4-digit unsigned ASCII zoned layout.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_composite_3key_sort_and_growth(
    p4_layout: PackedLayout,
    p11_layout: PackedLayout,
    b4_layout: BinaryLayout,
    z4_layout: ZonedLayout,
) -> Result<()> {
    let k_reg = SortKeySpec::try_new(
        0,
        4,
        KeyDirection::Ascending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let k_amt = SortKeySpec::try_new(
        4,
        6,
        KeyDirection::Descending,
        SortKeyType::Packed(p11_layout),
    )?;
    let k_seq = SortKeySpec::try_new(
        10,
        4,
        KeyDirection::Ascending,
        SortKeyType::Binary(b4_layout),
    )?;
    let cmp3 = SortComparator::try_new(
        vec![k_reg, k_amt, k_seq],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    assert!(cmp3.composite_fast_prefix().is_exhaustive());
    assert!(cmp3.composite_fast_prefix().uses_low_word());
    let r_hi = *b"APAC\x00\x00\x00\x00\x02\x0C\x00\x00\x00\x01";
    let r_lo = *b"APAC\x00\x00\x00\x00\x01\x0C\x00\x00\x00\x02";
    let r_tie = *b"APAC\x00\x00\x00\x00\x01\x0C\x00\x00\x00\x09";
    let r_bad_p = *b"APAC\xFF\xFF\xFF\xFF\xFF\xFF\x00\x00\x00\x02";
    let r_short_b = *b"APAC\x00\x00\x00\x00\x01\x0C\x01";
    assert_eq!(cmp3.compare_records(&r_hi, &r_lo), Ordering::Less);
    assert_eq!(cmp3.compare_records(&r_lo, &r_tie), Ordering::Less);
    assert_eq!(cmp3.compare_records(&r_lo, &r_bad_p), Ordering::Greater);
    assert_eq!(cmp3.compare_records(&r_bad_p, &r_lo), Ordering::Less);
    assert_eq!(cmp3.compare_records(&r_lo, &r_short_b), Ordering::Less);
    assert_eq!(cmp3.compare_records(&r_short_b, &r_lo), Ordering::Greater);

    // Short / invalid BCD / non-digit zoned segment fallback checks.
    let key_packed = SortKeySpec::try_new(
        0,
        3,
        KeyDirection::Ascending,
        SortKeyType::Packed(p4_layout),
    )?;
    let key_zoned = SortKeySpec::try_new(
        3,
        4,
        KeyDirection::Descending,
        SortKeyType::Zoned(z4_layout),
    )?;
    let key_binary = SortKeySpec::try_new(
        7,
        4,
        KeyDirection::Ascending,
        SortKeyType::Binary(b4_layout),
    )?;
    let k_tail = SortKeySpec::try_new(
        11,
        6,
        KeyDirection::Ascending,
        SortKeyType::alphanumeric_ascii(),
    )?;
    let cmp4 = SortComparator::try_new(
        vec![key_packed, key_zoned, key_binary, k_tail],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::Arbitrary,
    )?;
    let prefix_plan = cmp4.composite_fast_prefix();
    assert_eq!(
        prefix_plan
            .extract(b"\xFF", &AlphabetTable::native_ascii())
            .0,
        FastPrefixValidity::Fallback
    );
    assert_eq!(
        prefix_plan
            .extract(
                b"\x00\x12\x3C12X4\x00\x00\x00\x01ABCDEF",
                &AlphabetTable::native_ascii()
            )
            .0,
        FastPrefixValidity::Fallback
    );
    assert_eq!(
        prefix_plan
            .extract(b"\x00\x12\x3C1234\x01", &AlphabetTable::native_ascii())
            .0,
        FastPrefixValidity::Fallback
    );
    assert_eq!(
        prefix_plan
            .extract(
                b"\x00\x12\x3C1234\x00\x00\x00\x01ABCDEF",
                &AlphabetTable::native_ascii()
            )
            .0,
        FastPrefixValidity::Valid
    );

    // >2048 entries exercising secondary_prefixes step growth AND low_word + non-exhaustive tail comparison!
    exercise_composite_arena_growth_and_primary_ties(&cmp4)
}

/// Exercises `>2048`-entry `secondary_prefixes` growth and `!used_composite_prefix` non-exhaustive tie handling.
///
/// # Arguments
///
/// * `cmp4` - 4-key comparator whose first 3 keys occupy 12 prefix bytes and 4th key spills to payload comparison.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_composite_arena_growth_and_primary_ties(cmp4: &SortComparator) -> Result<()> {
    let prefix_plan = cmp4.composite_fast_prefix();
    let mut arena = RecordArena::new();
    let rec_a = *b"\x00\x12\x3C1234\x00\x00\x00\x02ZZZZZZ";
    let rec_b = *b"\x00\x12\x3C1234\x00\x00\x00\x01ZZZZZZ";
    let rec_c = *b"\x00\x12\x3C1234\x00\x00\x00\x01AAAAAA";
    arena.push_record_composite(&rec_a, prefix_plan, cmp4.alphabet());
    arena.push_record_composite(&rec_b, prefix_plan, cmp4.alphabet());
    for _ in 0..2048 {
        arena.push_record_composite(&rec_c, prefix_plan, cmp4.alphabet());
    }
    arena.sort_entries(cmp4);
    assert_eq!(arena.get_record(0), Some(&rec_c[..]));
    assert_eq!(arena.get_record(2049), Some(&rec_a[..]));

    // Also cover `!used_composite_prefix` + `!exhaustive` equal-prefix tie in `RecordArena::push_record`.
    let mut prim_arena = RecordArena::new();
    let non_ex_fp = PrimaryKeyFastPrefix::NativeAlphanumeric {
        offset: 0,
        length: 10,
        space_byte: b' ',
        direction: KeyDirection::Descending,
        exhaustive: false,
    };
    let cmp10 = SortComparator::try_new(
        vec![SortKeySpec::try_new(
            0,
            10,
            KeyDirection::Ascending,
            SortKeyType::alphanumeric_ascii(),
        )?],
        AlphabetTable::native_ascii(),
        DuplicatesOrder::InOrder,
    )?;
    prim_arena.push_record(b"ABCDEFGHZZ", non_ex_fp);
    prim_arena.push_record(b"ABCDEFGHAA", non_ex_fp);
    prim_arena.sort_entries(&cmp10);
    assert_eq!(prim_arena.get_record(0), Some(&b"ABCDEFGHAA"[..]));
    Ok(())
}
