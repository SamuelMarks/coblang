//! Split test slice `part2` for `stage11_pic_cov_suite`.

use super::*;

/// Covers `move_engine` `Utf8Chars`, edited, bit, and index error/decode branches.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or valid `MOVE`/`decode_numeric_field` calls fail.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_engine_utf8_chars_edited_bit_and_index_error_paths() -> Result<()> {
    use coblang_hir::{Comp6Mode, JustifiedSpec};

    let alpha_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    });
    let packed_desc = MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    });
    let ae_desc = MoveFieldDesc::standard_gnu(HirType::AlphanumericEdited {
        byte_len: 2,
        edit_ops: vec![PicEditOp::AnyCharSlot, PicEditOp::InsertBlank],
    });
    let ne_nat_desc = MoveFieldDesc::standard_gnu(HirType::NationalEdited {
        char_len: 1,
        edit_ops: vec![PicEditOp::AnyCharSlot],
    });
    let utf8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 4 });
    let utf8_chars_desc = MoveFieldDesc::standard_gnu(HirType::Utf8Chars {
        max_chars: 2,
        byte_len: 8,
    });
    let bit_desc = MoveFieldDesc::standard_gnu(HirType::Bit { bit_len: 4 });
    let idx_desc = MoveFieldDesc::standard_gnu(HirType::Index);
    let bad_packed = MoveSource::Field {
        bytes: &[0xFF, 0xFF],
        desc: &packed_desc,
    };
    assert!(execute_move(bad_packed.clone(), &mut [0_u8; 2], &ae_desc).is_err());
    assert!(
        execute_move(
            MoveSource::Utf8Literal(&[0xFF]),
            &mut [0_u8; 2],
            &ne_nat_desc
        )
        .is_err()
    );
    assert!(
        execute_move(
            MoveSource::NationalLiteralUtf16Le(&[0x00]),
            &mut [0_u8; 4],
            &utf8_desc
        )
        .is_err()
    );
    assert!(execute_move(bad_packed.clone(), &mut [0_u8; 3], &alpha_desc).is_err());
    assert!(execute_move(bad_packed, &mut [0_u8; 1], &bit_desc).is_err());
    assert!(format_field_for_display(&[], &idx_desc).is_err());
    assert_eq!(
        decode_numeric_field(b"42      ", &utf8_chars_desc)?,
        FixedDecimal::from_i64(42)
    );
    let mut dst_alpha = [0_u8; 3];
    execute_move(
        MoveSource::Field {
            bytes: b"AB      ",
            desc: &utf8_chars_desc,
        },
        &mut dst_alpha,
        &alpha_desc,
    )?;
    assert_eq!(&dst_alpha, b"AB ");
    let mut dst_u8c = [0_u8; 8];
    execute_move(
        MoveSource::Utf8Literal("éZ".as_bytes()),
        &mut dst_u8c,
        &utf8_chars_desc,
    )?;
    assert_eq!(
        format_field_for_display(&dst_u8c, &utf8_chars_desc)?,
        "éZ".as_bytes()
    );
    let raw_4b = [0xF0_u8, 0x9F, 0x98, 0x80, 0xFF];
    assert_eq!(coblang_pic::utf8_active_prefix(&raw_4b, 4), &raw_4b[..]);
    Ok(())
}

/// Covers non-finite and out-of-range IEEE binary/decimal floating-point error propagations in `move_engine`.
///
/// # Errors
///
/// Returns `CoblangError` if `FixedDecimal::try_new` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn move_engine_float_binary_and_decimal_error_paths() -> Result<()> {
    use coblang_decimal::{DecimalSign, SignedInt256, Uint256};
    use coblang_hir::{FloatBinaryWidth, FloatDecimalWidth};
    use coblang_pic::encode_ascii_into_float_field;

    let f32_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    });
    let f64_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    });
    let f128_desc = MoveFieldDesc::standard_gnu(HirType::FloatBinary {
        width: FloatBinaryWidth::Bits128,
    });
    let d64_desc = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal64,
    });
    let d128_desc = MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal128,
    });

    assert!(decode_numeric_field(&f32::NAN.to_ne_bytes(), &f32_desc).is_err());
    assert!(decode_numeric_field(&f64::NAN.to_ne_bytes(), &f64_desc).is_err());
    let nan_d64 = MoveSource::Field {
        bytes: &[0xFF; 8],
        desc: &d64_desc,
    };
    let nan_d128 = MoveSource::Field {
        bytes: &[0xFF; 16],
        desc: &d128_desc,
    };
    let bin_nan128 = MoveSource::Field {
        bytes: &[0xFF; 16],
        desc: &f128_desc,
    };
    let bin_nan64 = MoveSource::Field {
        bytes: &f64::NAN.to_ne_bytes(),
        desc: &f64_desc,
    };
    assert!(execute_move(nan_d64.clone(), &mut [0_u8; 16], &d128_desc).is_err());
    assert!(execute_move(nan_d128.clone(), &mut [0_u8; 8], &d64_desc).is_err());
    assert!(execute_move(bin_nan128.clone(), &mut [0_u8; 8], &f64_desc).is_err());
    assert!(execute_move(bin_nan64, &mut [0_u8; 16], &f128_desc).is_err());
    assert!(execute_move(bin_nan128, &mut [0_u8; 8], &d64_desc).is_err());
    assert!(execute_move(nan_d64, &mut [0_u8; 8], &f64_desc).is_err());
    assert!(execute_move(nan_d128, &mut [0_u8; 8], &f64_desc).is_err());

    assert!(encode_ascii_into_float_field("bad", &mut [0_u8; 16], &f128_desc.ty).is_err());
    assert!(encode_ascii_into_float_field("bad", &mut [0_u8; 8], &d64_desc.ty).is_err());
    assert!(encode_ascii_into_float_field("bad", &mut [0_u8; 16], &d128_desc.ty).is_err());

    let extreme = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        -76,
    )?;
    assert!(execute_move(MoveSource::Decimal(extreme), &mut [0_u8; 8], &d64_desc).is_err());
    assert!(execute_move(MoveSource::Decimal(extreme), &mut [0_u8; 16], &d128_desc).is_err());
    Ok(())
}
