//! Modularized integration tests for `decimal_suite`.

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{
    ArithmeticDialectMode, BinaryByteOrder, BinaryLayout, BinarySignMode, BinaryTruncMode,
    BlankZeroMode, Decimal64Bid, Decimal128Bid, DecimalSign, FixedDecimal, FloatBinary128,
    HighOrderPolicy, OverpunchDialect, PackedKind, PackedLayout, PackedSignPolicy, RoundingMode,
    SignPlacement, SignedInt256, SignednessPolicy, SizeErrorStatus, Uint256, ZonedLayout,
    decode_binary, decode_comp1_ne, decode_comp2_ne, decode_packed, decode_zoned, encode_binary,
    encode_comp1_ne, encode_comp2_ne, encode_packed, encode_zoned, format_f32_general,
    format_f64_general, format_f64_ibm_hfp, is_valid_packed_bcd, is_valid_zoned_numeric,
    pack_dpd_declet, round_quotient_with_remainder, unpack_dpd_declet,
};
use core::cmp::Ordering;

/// Child test slice `charset_and_ieee_float128_bid_dpd`.
mod charset_and_ieee_float128_bid_dpd;

/// Verifies `Uint256` multiplication overflow paths, binary long division across all 4 limbs, `pow10`, and `SignedInt256`.
///
/// # Errors
///
/// Returns `CoblangError` if `pow10`, `from_decimal_digits` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn wide_int_mul_div_and_pow10() -> Result<()> {
    assert_eq!(Uint256::ZERO.checked_mul(Uint256::ONE), Some(Uint256::ZERO));
    assert_eq!(Uint256::ONE.checked_mul(Uint256::ZERO), Some(Uint256::ZERO));
    assert_eq!(Uint256::MAX.checked_mul_u64(2), None);
    // Shift overflow at limb 1, 2, 3 and accumulation overflow.
    assert_eq!(
        Uint256::from_limbs([1, 0, 0, 1]).checked_mul(Uint256::from_limbs([0, 1, 0, 0])),
        None
    );
    assert_eq!(
        Uint256::from_limbs([1, 0, 1, 0]).checked_mul(Uint256::from_limbs([0, 0, 1, 0])),
        None
    );
    assert_eq!(
        Uint256::from_limbs([1, 0, 0, 1]).checked_mul(Uint256::from_limbs([0, 0, 1, 0])),
        None
    );
    assert_eq!(
        Uint256::from_limbs([1, 1, 0, 0]).checked_mul(Uint256::from_limbs([0, 0, 0, 1])),
        None
    );
    assert_eq!(
        Uint256::from_limbs([1, 0, 1, 0]).checked_mul(Uint256::from_limbs([0, 0, 0, 1])),
        None
    );
    assert_eq!(
        Uint256::from_limbs([1, 0, 0, 1]).checked_mul(Uint256::from_limbs([0, 0, 0, 1])),
        None
    );
    assert_eq!(
        Uint256::from_limbs([2, 0, 0, 0]).checked_mul(Uint256::from_limbs([1, 1, 1, 1])),
        Some(Uint256::from_limbs([2, 2, 2, 2]))
    );
    assert_eq!(
        Uint256::from_limbs([u64::MAX, u64::MAX, u64::MAX, u64::MAX / 2 + 1])
            .checked_mul(Uint256::from_limbs([1, 1, 0, 0])),
        None
    );

    // Division & cmp_double_to.
    assert_eq!(Uint256::ONE.div_rem_u64(0), None);
    assert!(Uint256::ONE.checked_div_rem(Uint256::ZERO).is_err());
    assert_eq!(
        Uint256::from_u64(3).checked_div_rem(Uint256::from_u64(7))?,
        (Uint256::ZERO, Uint256::from_u64(3))
    );
    for limb_pos in [
        Uint256::from_limbs([25, 0, 0, 0]),
        Uint256::from_limbs([0, 25, 0, 0]),
        Uint256::from_limbs([0, 0, 25, 0]),
        Uint256::from_limbs([0, 0, 0, 25]),
    ] {
        let (q, r) = limb_pos.checked_div_rem(Uint256::from_u64(7))?;
        let recomposed = q
            .checked_mul(Uint256::from_u64(7))
            .and_then(|p| p.checked_add(r));
        assert_eq!(recomposed, Some(limb_pos));
    }
    assert_eq!(Uint256::MAX.cmp_double_to(Uint256::MAX), Ordering::Greater);
    assert_eq!(
        Uint256::from_u64(5).cmp_double_to(Uint256::from_u64(10)),
        Ordering::Equal
    );

    // pow10 & decimal digits.
    assert!(Uint256::pow10(77).is_err());
    let p76 = Uint256::pow10(76)?;
    let s76 = p76.to_string();
    assert_eq!(s76.len(), 77);
    assert!(Uint256::from_decimal_digits(b"").is_err());
    assert!(Uint256::from_decimal_digits(b"12a").is_err());
    assert!(Uint256::from_decimal_digits(&[b'9'; 77]).is_err());
    let parsed_76 = Uint256::from_decimal_digits(&[b'9'; 76])?;
    assert_eq!(parsed_76.to_decimal_digits(), vec![b'9'; 76]);
    assert_eq!(
        Uint256::from_decimal_digits(b"00042")?,
        Uint256::from_u64(42)
    );

    signed_int256_edge_cases()
}

/// Verifies all `SignedInt256` constructors, conversions, arithmetic signs, and ordering branches.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn signed_int256_edge_cases() -> Result<()> {
    assert_eq!(
        SignedInt256::from_parts(Uint256::ZERO, DecimalSign::Negative),
        SignedInt256::ZERO
    );
    assert_eq!(
        SignedInt256::from_parts(Uint256::ONE, DecimalSign::UnsignedZero),
        SignedInt256::ZERO
    );
    assert_eq!(SignedInt256::from_i64(0), SignedInt256::ZERO);
    assert_eq!(SignedInt256::from_i64(-9).to_string(), "-9");
    assert_eq!(SignedInt256::from_i64(9).to_string(), "9");
    assert_eq!(SignedInt256::from_i128(0).to_i128(), Some(0));
    assert_eq!(
        SignedInt256::from_i128(i128::MIN).to_i128(),
        Some(i128::MIN)
    );
    assert_eq!(
        SignedInt256::from_i128(i128::MAX).to_i128(),
        Some(i128::MAX)
    );
    assert_eq!(SignedInt256::from_i128(-42).to_i128(), Some(-42));
    assert_eq!(SignedInt256::from_u128(0), SignedInt256::ZERO);
    assert_eq!(SignedInt256::from_u128(u128::MAX).to_i128(), None);
    assert_eq!(
        SignedInt256::from_parts(Uint256::from_u128(u128::MAX), DecimalSign::Negative).to_i128(),
        None
    );
    assert_eq!(
        SignedInt256::from_parts(Uint256::from_limbs([0, 0, 1, 0]), DecimalSign::Positive)
            .to_i128(),
        None
    );
    assert_eq!(SignedInt256::MINUS_ONE.to_u128(), None);
    assert_eq!(SignedInt256::ONE.to_u128(), Some(1));
    assert_eq!(SignedInt256::ZERO.abs(), SignedInt256::ZERO);
    assert_eq!(SignedInt256::MINUS_ONE.abs(), SignedInt256::ONE);

    // Signed add/sub/mul/div_rem/ord.
    assert_eq!(
        SignedInt256::ZERO.checked_add(SignedInt256::ONE),
        Some(SignedInt256::ONE)
    );
    assert_eq!(
        SignedInt256::ONE.checked_add(SignedInt256::ZERO),
        Some(SignedInt256::ONE)
    );
    assert_eq!(
        SignedInt256::ONE.checked_add(SignedInt256::MINUS_ONE),
        Some(SignedInt256::ZERO)
    );
    assert_eq!(
        SignedInt256::from_i64(10).checked_add(SignedInt256::from_i64(-3)),
        Some(SignedInt256::from_i64(7))
    );
    assert_eq!(
        SignedInt256::from_i64(3).checked_sub(SignedInt256::from_i64(10)),
        Some(SignedInt256::from_i64(-7))
    );
    let max_pos = SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive);
    assert_eq!(max_pos.checked_add(SignedInt256::ONE), None);
    assert_eq!(max_pos.checked_mul(SignedInt256::from_i64(2)), None);
    assert_eq!(
        SignedInt256::ZERO.checked_mul(SignedInt256::ONE),
        Some(SignedInt256::ZERO)
    );
    assert_eq!(
        SignedInt256::ZERO.checked_mul_pow10(5),
        Some(SignedInt256::ZERO)
    );
    assert_eq!(
        SignedInt256::ONE.checked_mul_pow10(0),
        Some(SignedInt256::ONE)
    );
    assert_eq!(SignedInt256::ONE.checked_mul_pow10(80), None);
    assert_eq!(max_pos.checked_mul_pow10(1), None);

    let (q, r) = SignedInt256::from_i64(-17).checked_div_rem(SignedInt256::from_i64(5))?;
    assert_eq!(
        (q, r),
        (SignedInt256::from_i64(-3), SignedInt256::from_i64(-2))
    );

    let items = [
        SignedInt256::from_i64(-5),
        SignedInt256::MINUS_ONE,
        SignedInt256::ZERO,
        SignedInt256::ONE,
        SignedInt256::from_i64(5),
    ];
    for (i, a) in items.iter().enumerate() {
        for (j, b) in items.iter().enumerate() {
            assert_eq!(a.partial_cmp(b), Some(i.cmp(&j)));
        }
    }
    Ok(())
}

/// Verifies `FixedDecimal` extreme scale bounds, `fit_to_picture`, `checked_div`, `checked_pow`, and `cmp_numeric`.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new`, `rescale` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn fixed_decimal_rescale_div_pow_and_cmp() -> Result<()> {
    assert!(
        FixedDecimal::ZERO
            .rescale(77, RoundingMode::Truncation)
            .is_err()
    );
    let hi_s = FixedDecimal::try_new(SignedInt256::ONE, 50)?;
    let (r_down, _) = hi_s.rescale(-40, RoundingMode::AwayFromZero)?;
    assert_eq!(r_down.mantissa(), SignedInt256::ONE);
    let (z_down, _) =
        FixedDecimal::try_new(SignedInt256::ZERO, 50)?.rescale(-40, RoundingMode::AwayFromZero)?;
    assert!(z_down.is_zero());
    let (_, st_up_ovf) =
        FixedDecimal::try_new(SignedInt256::ONE, -50)?.rescale(50, RoundingMode::Truncation)?;
    assert_eq!(st_up_ovf, SizeErrorStatus::Overflowed);

    // Add overflow & rescale overflow inside checked_add.
    let max_d = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        0,
    )?;
    assert_eq!(
        max_d.checked_add(&FixedDecimal::from_i64(1))?.1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        FixedDecimal::try_new(SignedInt256::ONE, -50)?
            .checked_add(&FixedDecimal::try_new(SignedInt256::ONE, 50)?)?
            .1,
        SizeErrorStatus::Overflowed
    );

    // Mul scale clamping (> 76 and < -76) and mantissa overflow.
    assert_eq!(
        max_d.checked_mul(&FixedDecimal::from_i64(2))?.1,
        SizeErrorStatus::Overflowed
    );
    let pos_s50 = FixedDecimal::try_new(SignedInt256::from_i64(25), 50)?;
    let (m_hi, status_hi) = pos_s50.checked_mul(&pos_s50)?;
    assert_eq!((m_hi.scale(), status_hi), (76, SizeErrorStatus::Exact));
    let neg_s50 = FixedDecimal::try_new(SignedInt256::from_i64(2), -50)?;
    let (m_lo, status_lo) = neg_s50.checked_mul(&neg_s50)?;
    assert_eq!((m_lo.scale(), status_lo), (-76, SizeErrorStatus::Exact));
    let sn50_huge = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::pow10(60)?, DecimalSign::Positive),
        -50,
    )?;
    assert_eq!(
        sn50_huge.checked_mul(&neg_s50)?.1,
        SizeErrorStatus::Overflowed
    );

    // fit_to_picture: Prohibited, FlagOverflow, ModuloTruncate, Unsigned/Signed.
    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    assert_eq!(
        FixedDecimal::parse_str("1.5")?
            .fit_to_picture(
                d2,
                sc0,
                SignednessPolicy::Signed,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow
            )?
            .1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        FixedDecimal::from_i64(123)
            .fit_to_picture(
                d2,
                sc0,
                SignednessPolicy::Signed,
                RoundingMode::Truncation,
                HighOrderPolicy::FlagOverflow
            )?
            .1,
        SizeErrorStatus::Overflowed
    );
    let (mod_u, _) = FixedDecimal::from_i64(-123).fit_to_picture(
        d2,
        sc0,
        SignednessPolicy::Unsigned,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(mod_u.to_string(), "23");
    let (mod_z, _) = FixedDecimal::from_i64(100).fit_to_picture(
        d2,
        sc0,
        SignednessPolicy::Unsigned,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert!(mod_z.is_zero());

    fixed_decimal_div_pow_f64_and_cmp(max_d, d2, sc0)
}

/// Verifies `checked_div`, `checked_div_rem_cobol`, `checked_pow`, `from_f64`, and `cmp_numeric`.
///
/// # Arguments
///
/// * `max_d` - Test `FixedDecimal` max d argument.
/// * `d2` - Test `DigitCount` d2 argument.
/// * `sc0` - Test `ScaleFactor` sc0 argument.
///
/// # Errors
///
/// Returns `CoblangError` if `checked_div`, `try_new` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn fixed_decimal_div_pow_f64_and_cmp(
    max_d: FixedDecimal,
    d2: DigitCount,
    sc0: ScaleFactor,
) -> Result<()> {
    assert!(
        FixedDecimal::ZERO
            .checked_div(&FixedDecimal::from_i64(1), 77, RoundingMode::Truncation)
            .is_err()
    );
    assert_eq!(
        FixedDecimal::from_i64(1)
            .checked_div(&FixedDecimal::ZERO, 2, RoundingMode::Truncation)?
            .1,
        SizeErrorStatus::DivisionByZero
    );
    assert_eq!(
        FixedDecimal::ZERO
            .checked_div(&FixedDecimal::from_i64(5), 2, RoundingMode::Truncation)?
            .0
            .to_string(),
        "0.00"
    );
    assert_eq!(
        max_d
            .checked_div(&FixedDecimal::from_i64(1), 10, RoundingMode::Truncation)?
            .1,
        SizeErrorStatus::Overflowed
    );
    let (tiny_q, _) = FixedDecimal::try_new(SignedInt256::ONE, 50)?.checked_div(
        &FixedDecimal::try_new(SignedInt256::ONE, -40)?,
        0,
        RoundingMode::AwayFromZero,
    )?;
    assert_eq!(tiny_q.to_string(), "1");
    let (neg_sh_q, _) = FixedDecimal::try_new(SignedInt256::from_i64(50), 1)?.checked_div(
        &FixedDecimal::from_i64(2),
        0,
        RoundingMode::NearestAwayFromZero,
    )?;
    assert_eq!(neg_sh_q.to_string(), "3");

    // DIVIDE ... GIVING ... REMAINDER
    let spec = (d2, sc0, SignednessPolicy::Signed);
    let (q_cb, r_cb, st_cb) = FixedDecimal::from_i64(17).checked_div_rem_cobol(
        &FixedDecimal::from_i64(5),
        spec,
        RoundingMode::NearestAwayFromZero,
    )?;
    assert_eq!(
        (q_cb.to_string().as_str(), r_cb.to_string().as_str(), st_cb),
        ("3", "2", SizeErrorStatus::Exact)
    );
    assert_eq!(
        FixedDecimal::from_i64(17)
            .checked_div_rem_cobol(&FixedDecimal::ZERO, spec, RoundingMode::Truncation)?
            .2,
        SizeErrorStatus::DivisionByZero
    );
    assert_eq!(
        FixedDecimal::from_i64(500)
            .checked_div_rem_cobol(&FixedDecimal::from_i64(2), spec, RoundingMode::Truncation)?
            .2,
        SizeErrorStatus::Overflowed
    );
    let huge_div = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        0,
    )?;
    let spec38 = (DigitCount::try_new(38)?, sc0, SignednessPolicy::Signed);
    assert_eq!(
        FixedDecimal::try_new(
            SignedInt256::from_parts(Uint256::pow10(40)?, DecimalSign::Positive),
            -38
        )?
        .checked_div_rem_cobol(&huge_div, spec38, RoundingMode::AwayFromZero)?
        .2,
        SizeErrorStatus::Overflowed
    );

    let huge_s1 = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::MAX, DecimalSign::Positive),
        1,
    )?;
    let (half_max, _) = Uint256::MAX.checked_div_rem(Uint256::from_u64(2))?;
    let half_s2 =
        FixedDecimal::try_new(SignedInt256::from_parts(half_max, DecimalSign::Positive), 2)?;
    assert_eq!(
        huge_s1
            .checked_div_rem_cobol(&half_s2, spec38, RoundingMode::AwayFromZero)?
            .2,
        SizeErrorStatus::Overflowed
    );
    let (rq, rrem, rst) = FixedDecimal::parse_str("3.14159")?.checked_div_rem_cobol(
        &FixedDecimal::parse_str("10.0")?,
        (
            DigitCount::try_new(4)?,
            ScaleFactor::try_new(3)?,
            SignednessPolicy::Unsigned,
        ),
        RoundingMode::NearestAwayFromZero,
    )?;
    assert_eq!(rst, SizeErrorStatus::Exact);
    assert_eq!(rq, FixedDecimal::parse_str("0.314")?);
    assert_eq!(rrem, FixedDecimal::parse_str("0.00159")?);

    fixed_decimal_pow_f64_and_cmp(max_d)
}

/// Verifies `checked_pow`, `from_f64`, and `cmp_numeric` branches.
///
/// # Arguments
///
/// * `max_d` - Maximum unscaled `FixedDecimal`.
///
/// # Errors
///
/// Returns `CoblangError` if `checked_pow`, `pow10` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn fixed_decimal_pow_f64_and_cmp(max_d: FixedDecimal) -> Result<()> {
    assert_eq!(
        FixedDecimal::from_i64(42).negated(),
        FixedDecimal::from_i64(-42)
    );
    assert_eq!(FixedDecimal::ZERO.negated(), FixedDecimal::ZERO);
    // Exponentiation (`**`).
    assert_eq!(
        FixedDecimal::ZERO
            .checked_pow(&FixedDecimal::ZERO, 0, RoundingMode::Truncation)?
            .1,
        SizeErrorStatus::InvalidExponent
    );
    assert_eq!(
        FixedDecimal::ZERO
            .checked_pow(&FixedDecimal::from_i64(-2), 0, RoundingMode::Truncation)?
            .1,
        SizeErrorStatus::DivisionByZero
    );
    assert!(
        FixedDecimal::ZERO
            .checked_pow(&FixedDecimal::from_i64(3), 2, RoundingMode::Truncation)?
            .0
            .is_zero()
    );
    assert_eq!(
        FixedDecimal::from_i64(5)
            .checked_pow(&FixedDecimal::ZERO, 0, RoundingMode::Truncation)?
            .0
            .to_string(),
        "1"
    );
    assert_eq!(
        FixedDecimal::from_i64(2)
            .checked_pow(&FixedDecimal::from_i64(10), 0, RoundingMode::Truncation)?
            .0
            .to_string(),
        "1024"
    );
    assert_eq!(
        FixedDecimal::from_i64(2)
            .checked_pow(&FixedDecimal::from_i64(-2), 2, RoundingMode::Truncation)?
            .0
            .to_string(),
        "0.25"
    );
    assert_eq!(
        max_d
            .checked_pow(&FixedDecimal::from_i64(2), 0, RoundingMode::Truncation)?
            .1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        FixedDecimal::try_new(
            SignedInt256::from_parts(Uint256::pow10(30)?, DecimalSign::Positive),
            0
        )?
        .checked_pow(&FixedDecimal::from_i64(3), 0, RoundingMode::Truncation)?
        .1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        FixedDecimal::from_i64(-4)
            .checked_pow(
                &FixedDecimal::parse_str("0.5")?,
                2,
                RoundingMode::Truncation
            )?
            .1,
        SizeErrorStatus::InvalidExponent
    );
    let (sqrt9, _) = FixedDecimal::from_i64(9).checked_pow(
        &FixedDecimal::parse_str("0.5")?,
        1,
        RoundingMode::NearestAwayFromZero,
    )?;
    assert_eq!(sqrt9.to_string(), "3.0");
    assert_eq!(
        FixedDecimal::from_i64(10)
            .checked_pow(&FixedDecimal::from_i64(1000), 0, RoundingMode::Truncation)?
            .1,
        SizeErrorStatus::Overflowed
    );
    assert!(FixedDecimal::from_f64(f64::NAN, 0, RoundingMode::Truncation).is_err());
    assert_eq!(FixedDecimal::ZERO.to_f64(), 0.0);

    fixed_decimal_cmp_edges()
}

/// Verifies `cmp_numeric` across signs, equal scales, aligned scales, and >76 scale spans.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new`, `parse_str` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn fixed_decimal_cmp_edges() -> Result<()> {
    let z0 = FixedDecimal::ZERO;
    let z2 = FixedDecimal::try_new(SignedInt256::ZERO, 2)?;
    let n1 = FixedDecimal::from_i64(-1);
    let p_half_a = FixedDecimal::parse_str("0.5")?;
    let p_half_b = FixedDecimal::parse_str("0.500")?;
    assert_eq!(z0.cmp_numeric(&z2), Ordering::Equal);
    assert_eq!(n1.cmp_numeric(&z0), Ordering::Less);
    assert_eq!(z0.cmp_numeric(&p_half_a), Ordering::Less);
    assert_eq!(p_half_a.cmp_numeric(&n1), Ordering::Greater);
    assert_eq!(p_half_a.cmp_numeric(&z0), Ordering::Greater);
    assert_eq!(
        n1.cmp_numeric(&FixedDecimal::from_i64(-2)),
        Ordering::Greater
    );
    assert_eq!(p_half_a.cmp_numeric(&p_half_b), Ordering::Equal);
    assert_eq!(p_half_b.cmp_numeric(&p_half_a), Ordering::Equal);
    let s_hi = FixedDecimal::try_new(SignedInt256::ONE, 50)?;
    let s_lo = FixedDecimal::try_new(SignedInt256::ZERO, -40)?;
    let s_lo_big = FixedDecimal::try_new(SignedInt256::ONE, -40)?;
    assert_eq!(s_hi.cmp_numeric(&s_lo), Ordering::Greater);
    assert_eq!(s_hi.cmp_numeric(&s_lo_big), Ordering::Less);
    assert_eq!(
        FixedDecimal::parse_str("-0.5")?.cmp_numeric(&FixedDecimal::parse_str("-0.500")?),
        Ordering::Equal
    );
    let neg_hi = FixedDecimal::try_new(SignedInt256::MINUS_ONE, 50)?;
    let neg_lo = FixedDecimal::try_new(SignedInt256::MINUS_ONE, -40)?;
    assert_eq!(neg_hi.cmp_numeric(&neg_lo), Ordering::Greater);
    Ok(())
}

/// Verifies `IS NUMERIC` sign-nibble dialect rules and invalid BCD rejection on `COMP-3` / `COMP-6`.
///
/// # Arguments
///
/// * `sc0` - Zero scale factor.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new`, `decode_packed` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn packed_bcd_invalid_and_sign_policy_edges(sc0: ScaleFactor) -> Result<()> {
    let s3 = PackedLayout {
        digits: DigitCount::try_new(3)?,
        scale: sc0,
        kind: PackedKind::Comp3Signed,
    };
    let u3 = PackedLayout {
        kind: PackedKind::Comp3Unsigned,
        ..s3
    };
    assert!(!is_valid_packed_bcd(&[0x00], s3, PackedSignPolicy::Gnu));
    assert!(!is_valid_packed_bcd(
        &[0x00, 0x0F],
        s3,
        PackedSignPolicy::Gnu
    ));
    assert!(is_valid_packed_bcd(
        &[0x00, 0x0F],
        s3,
        PackedSignPolicy::Ibm
    ));
    assert!(is_valid_packed_bcd(
        &[0x00, 0x0F],
        u3,
        PackedSignPolicy::Gnu
    ));
    assert!(!is_valid_packed_bcd(
        &[0x00, 0x0C],
        u3,
        PackedSignPolicy::Gnu
    ));
    assert!(!is_valid_packed_bcd(
        &[0xA0, 0x0C],
        s3,
        PackedSignPolicy::Gnu
    ));
    assert!(!is_valid_packed_bcd(
        &[0x00, 0xAC],
        s3,
        PackedSignPolicy::Gnu
    ));

    let s2 = PackedLayout {
        digits: DigitCount::try_new(2)?,
        scale: sc0,
        kind: PackedKind::Comp3Signed,
    };
    assert!(!is_valid_packed_bcd(
        &[0x10, 0x0C],
        s2,
        PackedSignPolicy::Gnu
    ));

    let c6_odd = PackedLayout {
        digits: DigitCount::try_new(3)?,
        scale: sc0,
        kind: PackedKind::Comp6Unsigned,
    };
    assert!(is_valid_packed_bcd(
        &[0x12, 0x34],
        c6_odd,
        PackedSignPolicy::Gnu
    ));
    assert!(!is_valid_packed_bcd(
        &[0x0A, 0x34],
        c6_odd,
        PackedSignPolicy::Gnu
    ));
    let c6_even = PackedLayout {
        digits: DigitCount::try_new(2)?,
        scale: sc0,
        kind: PackedKind::Comp6Unsigned,
    };
    assert!(is_valid_packed_bcd(&[0x12], c6_even, PackedSignPolicy::Gnu));
    assert!(!is_valid_packed_bcd(
        &[0xA0],
        c6_even,
        PackedSignPolicy::Gnu
    ));
    assert!(!is_valid_packed_bcd(
        &[0x0A, 0x0C],
        s3,
        PackedSignPolicy::Gnu
    ));
    assert!(decode_packed(&[0x00, 0x0D], s3)?.is_zero());

    assert!(decode_packed(&[0x00], s3).is_err());
    assert!(decode_packed(&[0xA0, 0x0C], s3).is_err());
    assert!(decode_packed(&[0x0A, 0x0C], s3).is_err());
    assert!(decode_packed(&[0x00, 0x09], s3).is_err());
    assert!(decode_packed(&[0x00, 0xAC], s3).is_err());
    assert!(decode_packed(&[0x0A, 0x12], c6_odd).is_err());
    assert!(decode_packed(&[0xA0, 0x12], c6_odd).is_err());
    Ok(())
}

/// Verifies `TruncateToPic`, `Prohibited` rounding, and hardware overflow/wrap edges on `encode_binary`.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new`, `decode_binary` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn binary_overflow_and_trunc_edges() -> Result<()> {
    // TruncateToPic, Prohibited rounding error, and hardware overflow (1-byte signed/unsigned & >128-bit).
    let pic2 = BinaryLayout {
        byte_width: 1,
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: BinarySignMode::Signed,
        byte_order: BinaryByteOrder::BigEndian,
        trunc: BinaryTruncMode::TruncateToPic,
    };
    assert!(decode_binary(&[0, 0], pic2).is_err());
    assert_eq!(
        encode_binary(
            &FixedDecimal::from_i64(150),
            pic2,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow
        )?
        .1,
        SizeErrorStatus::Overflowed
    );
    let (wrapped_pic, _) = encode_binary(
        &FixedDecimal::from_i64(123),
        pic2,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(
        decode_binary(&wrapped_pic, pic2)?,
        FixedDecimal::from_i64(23)
    );

    let full1_s = BinaryLayout {
        trunc: BinaryTruncMode::FullBinaryRange,
        ..pic2
    };
    assert_eq!(
        encode_binary(
            &FixedDecimal::parse_str("1.5")?,
            full1_s,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow
        )?
        .1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        encode_binary(
            &FixedDecimal::from_i64(200),
            full1_s,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow
        )?
        .1,
        SizeErrorStatus::Overflowed
    );
    let (_, _) = encode_binary(
        &FixedDecimal::from_i64(-200),
        full1_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    let (_, _) = encode_binary(
        &FixedDecimal::from_i64(200),
        full1_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;

    let (_, st_pic_proh) = encode_binary(
        &FixedDecimal::parse_str("1.5")?,
        pic2,
        RoundingMode::Prohibited,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(st_pic_proh, SizeErrorStatus::Overflowed);

    let full1_u = BinaryLayout {
        sign: BinarySignMode::Unsigned,
        ..full1_s
    };
    let (_, _) = encode_binary(
        &FixedDecimal::from_i64(300),
        full1_u,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    let gt128 = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::from_limbs([1, 0, 1, 0]), DecimalSign::Positive),
        0,
    )?;
    let _ignored = encode_binary(
        &gt128,
        full1_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    let _ignored = encode_binary(
        &gt128,
        full1_u,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    Ok(())
}

/// Exercises `FloatBinary128` binary operators (`+`, `-`, `*`, `/`) and `cmp_numeric` branches.
///
/// # Arguments
///
/// * `inf_b` - Test `FloatBinary128` inf b argument.
/// * `z_pos` - Test `FloatBinary128` z pos argument.
/// * `z_neg` - Test `FloatBinary128` z neg argument.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_str` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn m10e_float_binary128_ops_and_cmp(
    inf_b: FloatBinary128,
    z_pos: FloatBinary128,
    z_neg: FloatBinary128,
) -> Result<()> {
    let a = FloatBinary128::parse_str("10.5")?;
    let b = FloatBinary128::parse_str("2.5")?;
    let tiny = FloatBinary128::parse_str("1E-50")?;

    assert_eq!(inf_b.checked_add(a).1, SizeErrorStatus::Overflowed);
    assert_eq!(z_pos.checked_add(a).0, a);
    assert_eq!(a.checked_add(z_pos).0, a);
    assert_eq!(b.checked_add(a).0, a.checked_add(b).0);
    assert_eq!(a.checked_add(tiny).0, a);
    assert_eq!(a.checked_sub(a).0, FloatBinary128::ZERO);
    let (diff_sticky, _) = a.checked_sub(tiny);
    assert!(diff_sticky.is_finite());

    assert_eq!(inf_b.checked_mul(a).1, SizeErrorStatus::Overflowed);
    assert_eq!(z_neg.checked_mul(a).1, SizeErrorStatus::Exact);
    assert_eq!(a.checked_mul(z_pos).1, SizeErrorStatus::Exact);
    let all_ones =
        FloatBinary128::from_ne_bytes(((0x3FFF_u128 << 112) | ((1_u128 << 112) - 1)).to_ne_bytes());
    let _ignored = all_ones.checked_mul(all_ones);

    assert_eq!(inf_b.checked_div(a).1, SizeErrorStatus::Overflowed);
    assert_eq!(a.checked_div(z_pos).1, SizeErrorStatus::DivisionByZero);
    assert_eq!(z_neg.checked_div(a).1, SizeErrorStatus::Exact);
    assert_eq!(z_pos.checked_div(a).1, SizeErrorStatus::Exact);
    let _ignored = FloatBinary128::parse_str("1")?.checked_div(FloatBinary128::parse_str("3")?);

    let neg_a = a.negated();
    let neg_b = b.negated();
    assert_eq!(inf_b.cmp_numeric(a), Ordering::Equal);
    assert_eq!(z_pos.cmp_numeric(z_neg), Ordering::Equal);
    assert_eq!(z_pos.cmp_numeric(a), Ordering::Less);
    assert_eq!(z_pos.cmp_numeric(neg_a), Ordering::Greater);
    assert_eq!(a.cmp_numeric(z_pos), Ordering::Greater);
    assert_eq!(neg_a.cmp_numeric(z_pos), Ordering::Less);
    assert_eq!(neg_a.cmp_numeric(a), Ordering::Less);
    assert_eq!(a.cmp_numeric(neg_a), Ordering::Greater);
    assert_eq!(a.cmp_numeric(b), Ordering::Greater);
    assert_eq!(neg_a.cmp_numeric(neg_b), Ordering::Less);
    Ok(())
}

/// Exercises `Decimal128Bid` arithmetic, comparisons, quantum formatting, and IEEE/IBM float formatters.
///
/// # Arguments
///
/// * `nan128` - Test `Decimal128Bid` nan128 argument.
/// * `z128` - Test `Decimal128Bid` z128 argument.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_str`, `format_general` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn m10e_decimal128_arith_and_formatters(nan128: Decimal128Bid, z128: Decimal128Bid) -> Result<()> {
    let mode = RoundingMode::NearestEven;
    let (a, _) = Decimal128Bid::parse_str("125.50", mode)?;
    let (b, _) = Decimal128Bid::parse_str("-25.5", mode)?;
    let (huge, _) = Decimal128Bid::parse_str("1E100", mode)?;
    let (tiny, _) = Decimal128Bid::parse_str("1E-100", mode)?;
    let (mid, _) = Decimal128Bid::parse_str("1E40", mode)?;
    let (one, _) = Decimal128Bid::parse_str("3", mode)?;

    assert_eq!(nan128.checked_add(a, mode).1, SizeErrorStatus::Overflowed);
    assert_eq!(z128.checked_add(a, mode).0, a);
    assert_eq!(a.checked_add(z128, mode).0, a);
    let _ignored = b.checked_add(a, mode);
    let _ignored = a.checked_add(b, mode);
    let _ignored = a.checked_sub(a, mode);
    let _ignored = huge.checked_add(tiny, mode);
    let _ignored = mid.checked_add(one, mode);

    assert_eq!(nan128.checked_mul(a, mode).1, SizeErrorStatus::Overflowed);
    let _ignored = a.checked_mul(b, mode);
    assert_eq!(nan128.checked_div(a, mode).1, SizeErrorStatus::Overflowed);
    assert_eq!(a.checked_div(z128, mode).1, SizeErrorStatus::DivisionByZero);
    assert_eq!(z128.checked_div(a, mode).1, SizeErrorStatus::Exact);
    let _ignored = one.checked_div(a, mode);

    assert_eq!(nan128.cmp_numeric(a), Ordering::Equal);
    assert_eq!(a.cmp_numeric(nan128), Ordering::Equal);
    assert_eq!(a.cmp_numeric(a), Ordering::Equal);
    assert_eq!(b.cmp_numeric(a), Ordering::Less);
    assert_eq!(a.cmp_numeric(b), Ordering::Greater);

    for lit in ["1200", "12E2", "12.34", "0.00012", "-1E-9", "5E-6", "1E25"] {
        let (d, _) = Decimal128Bid::parse_str(lit, mode)?;
        let _ignored = d.format_general(1, b'.')?;
        let _ignored = d.format_general(2, b',')?;
    }

    assert_eq!(format_f32_general(f32::INFINITY, 8, 1, b'.'), b"inf");
    assert_eq!(format_f32_general(0.0, 8, 1, b'.'), b"0");
    assert_eq!(format_f32_general(-0.0, 10, 2, b','), b"-0");
    assert_eq!(format_f32_general(1.5, 8, 1, b'.'), b"1.5");
    assert_eq!(format_f32_general(1.5, 10, 2, b','), b"1,5");

    assert_eq!(format_f64_general(f64::INFINITY, 16, 1, b'.'), b"inf");
    assert_eq!(format_f64_general(1200.0, 16, 1, b'.'), b"1200");
    assert_eq!(format_f64_general(0.0005, 16, 1, b'.'), b"0.0005");
    assert_eq!(format_f64_general(-5e-6, 16, 2, b','), b"-5E-06");
    assert_eq!(format_f64_general(1.25e20, 16, 1, b'.'), b"1.25E+20");

    assert_eq!(format_f64_ibm_hfp(0.0, 8, b'.'), b" .00000000E 00");
    assert_eq!(
        format_f64_ibm_hfp(f64::INFINITY, 8, b','),
        b" ,00000000E 00"
    );
    assert_eq!(format_f64_ibm_hfp(1.5, 8, b'.'), b" .15000000E 01");
    assert_eq!(format_f64_ibm_hfp(-0.015, 8, b','), b"-,15000000E-01");
    Ok(())
}

/// Failing `fmt::Write` target exercising `SignedInt256::fmt` write-error propagation.
struct AlwaysFailFmtWriter;

impl core::fmt::Write for AlwaysFailFmtWriter {
    /// Rejects every write attempt with [`core::fmt::Error`].
    ///
    /// # Arguments
    ///
    /// * `_s` - Ignored string slice.
    fn write_str(&mut self, _s: &str) -> core::fmt::Result {
        Err(core::fmt::Error)
    }
}

/// Verifies `DecimalSign` helpers, `Uint256` limb arithmetic, borrow/carry chains, division, and decimal formatting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wide_int_uint256_and_sign_operations() -> Result<()> {
    assert!(DecimalSign::Positive.is_positive());
    assert!(!DecimalSign::Positive.is_negative());
    assert!(!DecimalSign::Positive.is_zero());
    assert!(DecimalSign::Negative.is_negative());
    assert!(DecimalSign::UnsignedZero.is_zero());
    assert_eq!(DecimalSign::Positive.negate(), DecimalSign::Negative);
    assert_eq!(DecimalSign::Negative.negate(), DecimalSign::Positive);
    assert_eq!(
        DecimalSign::UnsignedZero.negate(),
        DecimalSign::UnsignedZero
    );
    assert_eq!(
        DecimalSign::Positive.mul_sign(DecimalSign::Negative),
        DecimalSign::Negative
    );
    assert_eq!(
        DecimalSign::Negative.mul_sign(DecimalSign::Negative),
        DecimalSign::Positive
    );
    assert_eq!(
        DecimalSign::UnsignedZero.mul_sign(DecimalSign::Negative),
        DecimalSign::UnsignedZero
    );
    assert_eq!(
        DecimalSign::Positive.mul_sign(DecimalSign::UnsignedZero),
        DecimalSign::UnsignedZero
    );

    let z = Uint256::ZERO;
    assert!(z.is_zero());
    assert!(!z.is_odd());
    assert!(Uint256::ONE.is_odd());
    assert_eq!(z.to_string(), "0");
    assert_eq!(z.limbs(), [0, 0, 0, 0]);

    let u128_max = Uint256::from_u128(u128::MAX);
    assert_eq!(u128_max.to_u128(), Some(u128::MAX));
    assert_eq!(Uint256::from_limbs([0, 0, 1, 0]).to_u128(), None);
    assert_eq!(Uint256::from_limbs([0, 0, 0, 1]).to_u128(), None);

    // Addition & subtraction across all 4 limb carry/borrow propagation edges.
    assert_eq!(Uint256::MAX.checked_add(Uint256::ONE), None);
    let carry_chain = Uint256::from_limbs([u64::MAX, u64::MAX, u64::MAX, 0]);
    let added = carry_chain.checked_add(Uint256::ONE);
    assert_eq!(added, Some(Uint256::from_limbs([0, 0, 0, 1])));
    assert_eq!(
        added.and_then(|v| v.checked_sub(Uint256::ONE)),
        Some(carry_chain)
    );
    assert_eq!(Uint256::ZERO.checked_sub(Uint256::ONE), None);
    assert_eq!(
        Uint256::from_limbs([5, 0, 0, 1]).checked_sub(Uint256::from_limbs([0, 1, 1, 0])),
        Some(Uint256::from_limbs([5, u64::MAX, u64::MAX - 1, 0]))
    );
    assert_eq!(
        Uint256::from_limbs([5, 0, 0, 0]).checked_sub(Uint256::from_limbs([0, 0, 0, 1])),
        None
    );

    // Ordering across limbs 3, 2, 1, 0.
    assert!(Uint256::from_limbs([0, 0, 0, 2]) > Uint256::from_limbs([9, 9, 9, 1]));
    assert!(Uint256::from_limbs([0, 0, 2, 1]) > Uint256::from_limbs([9, 9, 1, 1]));
    assert!(Uint256::from_limbs([0, 2, 1, 1]) > Uint256::from_limbs([9, 1, 1, 1]));
    assert_eq!(
        Uint256::ONE.partial_cmp(&Uint256::ZERO),
        Some(Ordering::Greater)
    );

    wide_int_mul_div_and_pow10()
}

/// Verifies all 8 ISO/IEC 1989:2023 `RoundingMode`s across positive, negative, tie, even/odd, exact, and MAX overflow cases.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn all_eight_iso2023_rounding_modes() -> Result<()> {
    let d10 = Uint256::from_u64(10);
    let u2 = Uint256::from_u64(2);
    let u4 = Uint256::from_u64(4);
    let u6 = Uint256::from_u64(6);

    assert_eq!(
        round_quotient_with_remainder(
            u2,
            Uint256::ZERO,
            d10,
            DecimalSign::Positive,
            RoundingMode::Prohibited
        ),
        (SignedInt256::from_i64(2), SizeErrorStatus::Exact)
    );
    assert_eq!(
        round_quotient_with_remainder(u2, u4, d10, DecimalSign::Positive, RoundingMode::Prohibited)
            .1,
        SizeErrorStatus::Overflowed
    );
    assert_eq!(
        round_quotient_with_remainder(
            Uint256::MAX,
            u6,
            d10,
            DecimalSign::Positive,
            RoundingMode::AwayFromZero
        )
        .1,
        SizeErrorStatus::Overflowed
    );

    let cases = [
        (2_u64, 6_u64, false, RoundingMode::Truncation, 2_i64),
        (2, 4, true, RoundingMode::AwayFromZero, -3),
        (2, 4, false, RoundingMode::TowardGreater, 3),
        (2, 4, true, RoundingMode::TowardGreater, -2),
        (2, 4, false, RoundingMode::TowardLesser, 2),
        (2, 4, true, RoundingMode::TowardLesser, -3),
        (2, 5, false, RoundingMode::NearestAwayFromZero, 3),
        (2, 4, false, RoundingMode::NearestAwayFromZero, 2),
        (2, 5, false, RoundingMode::NearestTowardZero, 2),
        (2, 6, false, RoundingMode::NearestTowardZero, 3),
        (2, 5, false, RoundingMode::NearestEven, 2),
        (3, 5, false, RoundingMode::NearestEven, 4),
        (2, 6, false, RoundingMode::NearestEven, 3),
        (2, 4, false, RoundingMode::NearestEven, 2),
    ];
    for (q, r, neg, mode, exp) in cases {
        let sign = if neg {
            DecimalSign::Negative
        } else {
            DecimalSign::Positive
        };
        let (res, st) = round_quotient_with_remainder(
            Uint256::from_u64(q),
            Uint256::from_u64(r),
            d10,
            sign,
            mode,
        );
        assert_eq!(
            (res, st),
            (SignedInt256::from_i64(exp), SizeErrorStatus::Exact)
        );
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `FixedDecimal` parsing, rescaling, 38/76-digit arithmetic, `DIVIDE ... REMAINDER`, `**`, `f64`, and `cmp_numeric`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fixed_decimal_arithmetic_and_edge_cases() -> Result<()> {
    assert!(FixedDecimal::try_new(SignedInt256::ONE, 77).is_err());
    assert!(FixedDecimal::parse_str("1.2.3").is_err());
    assert!(FixedDecimal::parse_str("12x").is_err());
    assert!(FixedDecimal::parse_str("").is_err());

    let pos = FixedDecimal::parse_str(" +123.45 ")?;
    let neg = FixedDecimal::parse_str("-0.005")?;
    assert_eq!(pos.to_string(), "123.45");
    assert_eq!(neg.to_string(), "-0.005");
    assert_eq!(FixedDecimal::ZERO.to_string(), "0");
    assert_eq!(
        FixedDecimal::try_new(SignedInt256::ZERO, 2)?.to_string(),
        "0.00"
    );
    assert_eq!(
        FixedDecimal::try_new(SignedInt256::from_i64(91), -3)?.to_string(),
        "91000"
    );
    assert_eq!(
        FixedDecimal::from_i128_scaled(42, ScaleFactor::ZERO).to_exact_i32(),
        Some(42)
    );
    assert_eq!(pos.to_exact_i32(), None);
    assert_eq!(pos.abs(), pos);

    // Fast-path i128 addition & 256-bit escalation addition.
    let (sum_fast, st) = pos.checked_add(&FixedDecimal::parse_str("0.55")?)?;
    assert_eq!(
        (sum_fast.to_string().as_str(), st),
        ("124.00", SizeErrorStatus::Exact)
    );
    let d37 = FixedDecimal::parse_str("9999999999999999999999999999999999999")?;
    assert_eq!(
        FixedDecimal::from_i64(1).checked_add(&d37)?.1,
        SizeErrorStatus::Exact
    );
    assert_eq!(
        d37.checked_add(&FixedDecimal::from_i64(1))?.1,
        SizeErrorStatus::Exact
    );
    let d45 = FixedDecimal::try_new(
        SignedInt256::from_parts(Uint256::pow10(45)?, DecimalSign::Positive),
        0,
    )?;
    assert_eq!(
        FixedDecimal::from_i64(1).checked_add(&d45)?.1,
        SizeErrorStatus::Exact
    );
    assert_eq!(
        FixedDecimal::try_new(SignedInt256::ONE, 50)?
            .checked_add(&FixedDecimal::try_new(SignedInt256::ONE, -50)?)?
            .1,
        SizeErrorStatus::Overflowed
    );
    let (diff, _) = pos.checked_sub(&neg)?;
    assert_eq!(diff.to_string(), "123.455");

    let big38 = FixedDecimal::parse_str("99999999999999999999999999999999999999")?;
    let (prod76, st_mul) = big38.checked_mul(&big38)?;
    assert_eq!(st_mul, SizeErrorStatus::Exact);
    assert_eq!(prod76.to_string().len(), 76);

    fixed_decimal_rescale_div_pow_and_cmp()
}

/// Verifies zoned decimal (`USAGE DISPLAY`) encoding, decoding, and `IS NUMERIC` across all 4 dialects & 5 sign placements.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn zoned_decimal_all_dialects_and_placements() -> Result<()> {
    let d3 = DigitCount::try_new(3)?;
    let sc0 = ScaleFactor::ZERO;

    for dialect in [
        OverpunchDialect::AsciiGnu,
        OverpunchDialect::Cobol85Standard,
        OverpunchDialect::EbcdicIbm,
        OverpunchDialect::MicroFocus,
    ] {
        for sign in [
            SignPlacement::Unsigned,
            SignPlacement::EmbeddedTrailing,
            SignPlacement::EmbeddedLeading,
            SignPlacement::SeparateTrailing,
            SignPlacement::SeparateLeading,
        ] {
            let layout = ZonedLayout {
                digits: d3,
                scale: sc0,
                sign,
                dialect,
                blank_zero: BlankZeroMode::RetainZero,
            };
            for sample in [0_i64, 1, 5, 123, -1, -10, -129] {
                let v = FixedDecimal::from_i64(sample);
                let (enc, st) = encode_zoned(
                    &v,
                    layout,
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                )?;
                assert_eq!(st, SizeErrorStatus::Exact);
                assert!(is_valid_zoned_numeric(&enc, layout));
                let dec = decode_zoned(&enc, layout)?;
                let expected = if sign.is_signed() {
                    sample
                } else {
                    sample.abs()
                };
                assert_eq!(dec, FixedDecimal::from_i64(expected));
            }
            assert!(!is_valid_zoned_numeric(&[0xFF], layout));
            assert!(!is_valid_zoned_numeric(
                &vec![0xFF; layout.byte_len()],
                layout
            ));
        }
    }

    // BlankWhenZero + space leading padding + invalid byte errors.
    let bwz_layout = ZonedLayout {
        digits: d3,
        scale: sc0,
        sign: SignPlacement::EmbeddedTrailing,
        dialect: OverpunchDialect::AsciiGnu,
        blank_zero: BlankZeroMode::BlankWhenZero,
    };
    let (bwz_bytes, _) = encode_zoned(
        &FixedDecimal::ZERO,
        bwz_layout,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    )?;
    assert_eq!(bwz_bytes, b"   ");
    assert!(decode_zoned(b"   ", bwz_layout)?.is_zero());
    assert_eq!(
        decode_zoned(b" 4 ", bwz_layout)?,
        FixedDecimal::from_i64(40)
    );
    assert!(decode_zoned(b"12", bwz_layout).is_err());
    assert!(decode_zoned(b"12~", bwz_layout).is_err());
    assert!(decode_zoned(b"1~2", bwz_layout).is_err());

    let sep_layout = ZonedLayout {
        sign: SignPlacement::SeparateLeading,
        ..bwz_layout
    };
    assert_eq!(
        decode_zoned(b"  12", sep_layout)?,
        FixedDecimal::from_i64(12)
    );
    assert!(decode_zoned(b"?012", sep_layout).is_err());
    let ebc_signed = ZonedLayout {
        digits: d3,
        scale: sc0,
        sign: SignPlacement::EmbeddedTrailing,
        dialect: OverpunchDialect::EbcdicIbm,
        blank_zero: BlankZeroMode::RetainZero,
    };
    assert_eq!(
        decode_zoned(&[0xF0, 0xF1, 0xF5], ebc_signed)?,
        FixedDecimal::from_i64(15)
    );
    Ok(())
}
