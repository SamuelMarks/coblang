//! Split test slice `stage11_gnu_dump_and_streaming` for `stage11_rt_core_cov_suite`.

use super::*;

/// Covers remaining `field_ops` `rlib` error propagation and `ArithmeticDialectMode` / `Utf8Chars` branches.
///
/// # Errors
///
/// Returns `CoblangError` if valid test setup or expected `Ok` arithmetic fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rt_core_field_ops_rlib_region_and_branch_closure() -> Result<()> {
    use coblang_hir::FloatDecimalWidth;
    use coblang_rt_core::field_ops::{AlphaCmpOperand, runtime_compare_alphanumeric_ex};

    let f64_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let d64_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let d128_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zoned_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let u8c_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Utf8Chars {
            max_chars: 2,
            byte_len: 8,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E+",
            &[],
            &mut [0_u8; 8],
            &f64_spec
        )
        .is_err()
    );
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E+",
            &[],
            &mut [b'0'; 4],
            &zoned_spec
        )
        .is_err()
    );
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E+2000",
            &[],
            &mut [b'0'; 4],
            &zoned_spec
        )
        .is_err()
    );

    let lhs_u8 = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Utf8Literal,
        bytes: b"AB",
        spec_bytes: &[],
    };
    let rhs_u8c = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Field,
        bytes: b"AB      ",
        spec_bytes: &u8c_spec,
    };
    assert!(runtime_compare_alphanumeric_ex(
        &lhs_u8,
        &rhs_u8c,
        RelCmpOp::Eq,
        None
    ));

    exercise_eval_stack_rlib_edges(&f64_spec, &d64_spec, &d128_spec, &zoned_spec)
}
