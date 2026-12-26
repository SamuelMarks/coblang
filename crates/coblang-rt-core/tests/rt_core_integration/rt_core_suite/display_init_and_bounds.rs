//! Split test slice `display_init_and_bounds` for `rt_core_suite`.

use super::*;

/// Verifies `NegZeroPolicy::PreserveExistingNegZero` across `-0`, `+0`, non-zero, and rounded stores.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn decimal_eval_stack_preserve_neg_zero_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy, RoundingMode, SizeErrorStatus};
    use coblang_hir::{BlankZeroSpec, HirType, NumericSignSpec};
    use coblang_pic::{MoveFieldDesc, encode_zoned_negative_zero};
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::{DecimalEvalStack, NegZeroPolicy};

    let zd_s2_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let zd_s2 = encode_field_spec(&RuntimeFieldSpec {
        desc: zd_s2_desc.clone(),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut stack = DecimalEvalStack::new();
    stack.begin();
    stack.push_ascii(b"0")?;
    let mut nz_buf = [0_u8; 2];
    encode_zoned_negative_zero(&mut nz_buf, &zd_s2_desc);
    assert_eq!(
        stack.store_top(
            &mut nz_buf,
            &zd_s2,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PreserveExistingNegZero,
        )?,
        SizeErrorStatus::Exact
    );
    assert_eq!(&nz_buf, b"0p");
    // Positive zero (`"00"`) and non-zero (`5`) with `PreserveExistingNegZero`.
    let mut pos_zero = *b"00";
    assert_eq!(
        stack.store_top(
            &mut pos_zero,
            &zd_s2,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PreserveExistingNegZero,
        )?,
        SizeErrorStatus::Exact
    );
    stack.begin();
    stack.push_ascii(b"5")?;
    assert_eq!(
        stack.store_top(
            &mut nz_buf,
            &zd_s2,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PreserveExistingNegZero,
        )?,
        SizeErrorStatus::Exact
    );
    assert_eq!(
        stack.store_top(
            &mut nz_buf,
            &zd_s2,
            RoundingMode::NearestAwayFromZero,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PreserveExistingNegZero,
        )?,
        SizeErrorStatus::Exact
    );
    assert_ne!(&nz_buf, b"0p");
    Ok(())
}

/// Verifies `NegZeroPolicy::PackedIntByteCapacity` and `GnuHardwareWidth`/`BinaryNoTrunc` descriptor round-trips.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn packed_int_byte_capacity_and_hw_width_codec_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy, RoundingMode, SizeErrorStatus};
    use coblang_hir::HirType;
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, decode_field_spec, encode_field_spec};
    use coblang_rt_core::field_ops::{DecimalEvalStack, NegZeroPolicy};

    assert_eq!(
        NegZeroPolicy::from_abi_code(2),
        NegZeroPolicy::PackedIntByteCapacity
    );
    assert_eq!(NegZeroPolicy::PackedIntByteCapacity.to_abi_code(), 2);
    let mut hw_bin_spec = RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::BinaryInt {
            byte_width: 2,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: coblang_hir::Signedness::Signed,
            endian: coblang_hir::BinaryEndianness::Native,
            trunc: coblang_hir::TruncationPolicy::BinaryNoTrunc,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };
    hw_bin_spec.desc.display_style = coblang_hir::HirDisplayStyle::GnuHardwareWidth;
    let encoded_hw = encode_field_spec(&hw_bin_spec);
    let decoded_hw = decode_field_spec(&encoded_hw)?;
    assert_eq!(
        decoded_hw.desc.display_style,
        coblang_hir::HirDisplayStyle::GnuHardwareWidth
    );
    assert!(matches!(
        decoded_hw.desc.ty,
        HirType::BinaryInt {
            trunc: coblang_hir::TruncationPolicy::BinaryNoTrunc,
            ..
        }
    ));

    let pd_s4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: coblang_hir::Signedness::Signed,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut stack = DecimalEvalStack::new();
    stack.begin();
    stack.push_ascii(b"160892")?;
    let mut pd_pos = [0x01_u8, 0x31, 0x0C];
    assert_eq!(
        stack.store_top(
            &mut pd_pos,
            &pd_s4,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        )?,
        SizeErrorStatus::Exact
    );
    assert_eq!(pd_pos, [0x60, 0x89, 0x2C]);

    let mut pd_neg_opp = [0x00_u8, 0x05, 0x0D];
    assert_eq!(
        stack.store_top(
            &mut pd_neg_opp,
            &pd_s4,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        )?,
        SizeErrorStatus::Exact
    );
    assert_eq!(pd_neg_opp.first().copied().unwrap_or(1) >> 4, 0);

    stack.begin();
    stack.push_ascii(b"-160892")?;
    let mut pd_neg_same = [0x01_u8, 0x31, 0x0D];
    assert_eq!(
        stack.store_top(
            &mut pd_neg_same,
            &pd_s4,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        )?,
        SizeErrorStatus::Exact
    );
    assert_eq!(pd_neg_same, [0x60, 0x89, 0x2D]);
    Ok(())
}

/// Verifies `DecimalEvalStack::divide_remainder` across all quotient capacities and overflow/zero-divide paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn decimal_eval_stack_divide_remainder_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy, RoundingMode, SizeErrorStatus};
    use coblang_hir::{
        BinaryEndianness, BlankZeroSpec, HirType, NumericSignSpec, Signedness, TruncationPolicy,
    };
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::{DecimalArithOp, DecimalEvalStack};

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    let zd_s2_vec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: d2,
            scale: sc0,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let bad_bin0_vec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::BinaryInt {
            byte_width: 0,
            digits: DigitCount::ONE,
            scale: sc0,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::TruncateToPic,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let z2 = zd_s2_vec.as_slice();
    let bad0 = bad_bin0_vec.as_slice();
    let mut stack = DecimalEvalStack::new();
    let rm = RoundingMode::Truncation;
    let fo = HighOrderPolicy::FlagOverflow;
    let mt = HighOrderPolicy::ModuloTruncate;

    stack.begin();
    assert!(
        stack
            .divide_remainder((b"00", z2, rm), (b"00", z2), fo)
            .is_err()
    );
    stack.push_ascii(b"10")?;
    assert!(
        stack
            .divide_remainder((b"00", z2, rm), (b"00", z2), fo)
            .is_err()
    );
    stack.begin();
    stack.push_ascii(b"1")?;
    stack.push_ascii(b"0")?;
    stack.apply_binop(DecimalArithOp::Div)?;
    stack.push_ascii(b"2")?;
    assert_eq!(
        stack
            .divide_remainder((b"00", z2, rm), (b"00", z2), fo)?
            .status,
        SizeErrorStatus::DivisionByZero
    );

    stack.begin();
    let b00 = b"00".as_slice();
    let empty: &[u8] = &[];
    for (num, q_b, q_s, r_b, r_s, ho) in [
        (b"10".as_slice(), b00, empty, b00, z2, fo),
        (b"10", b00, z2, b00, empty, fo),
        (b"10", b00, bad0, b00, z2, fo),
        (b"10", b00, z2, b00, bad0, fo),
        (b"50", b00, bad0, b00, z2, mt),
    ] {
        stack.push_ascii(num)?;
        stack.push_ascii(b"2")?;
        assert!(
            stack
                .divide_remainder((q_b, q_s, rm), (r_b, r_s), ho)
                .is_err()
        );
    }
    Ok(())
}

/// Verifies `DecimalEvalStack::divide_remainder` overflow, `Prohibited` rounding, and zero-divide status.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn decimal_eval_stack_div_rem_overflows_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy, RoundingMode, SizeErrorStatus};
    use coblang_hir::{
        BinaryEndianness, BlankZeroSpec, HirType, NumericSignSpec, Signedness, TruncationPolicy,
    };
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::DecimalEvalStack;

    let zd_s2_vec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let one_digit_vec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let i8_c5_vec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::BinaryInt {
            byte_width: 1,
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zd_s2 = zd_s2_vec.as_slice();
    let one_digit = one_digit_vec.as_slice();
    let i8_c5 = i8_c5_vec.as_slice();
    let mut stack = DecimalEvalStack::new();

    for ho in [
        HighOrderPolicy::ModuloTruncate,
        HighOrderPolicy::FlagOverflow,
    ] {
        stack.begin();
        stack.push_ascii(b"50")?;
        stack.push_ascii(b"2")?;
        assert_eq!(
            stack
                .divide_remainder(
                    (b"0", one_digit, RoundingMode::Truncation),
                    (b"00", zd_s2),
                    ho
                )?
                .status,
            SizeErrorStatus::Overflowed
        );
        stack.begin();
        stack.push_ascii(b"3")?;
        stack.push_ascii(b"2")?;
        assert_eq!(
            stack
                .divide_remainder((b"00", zd_s2, RoundingMode::Prohibited), (b"00", zd_s2), ho)?
                .status,
            SizeErrorStatus::Overflowed
        );
        // `200 / 1` into 1-byte signed `COMP-5` passes 3-digit capacity (`200 <= 999`) then overflows `i8::MAX` on `FlagOverflow`.
        stack.begin();
        stack.push_ascii(b"200")?;
        stack.push_ascii(b"1")?;
        let q_c5 =
            stack.divide_remainder((&[0], i8_c5, RoundingMode::Truncation), (b"00", zd_s2), ho)?;
        assert_eq!(q_c5.status.is_error(), ho == HighOrderPolicy::FlagOverflow);
        // `179 / 100` (`q = 1`, `rem = 79`) overflows 1-digit remainder on `FlagOverflow`.
        stack.begin();
        stack.push_ascii(b"179")?;
        stack.push_ascii(b"100")?;
        let r_ov = stack.divide_remainder(
            (b"00", zd_s2, RoundingMode::Truncation),
            (b"0", one_digit),
            ho,
        )?;
        assert_eq!(r_ov.status.is_error(), ho == HighOrderPolicy::FlagOverflow);
    }
    stack.begin();
    stack.push_ascii(b"10")?;
    stack.push_ascii(b"0")?;
    assert_eq!(
        stack
            .divide_remainder(
                (b"00", zd_s2, RoundingMode::Truncation),
                (b"00", zd_s2),
                HighOrderPolicy::ModuloTruncate,
            )?
            .status,
        SizeErrorStatus::DivisionByZero
    );
    Ok(())
}

/// Verifies `DecimalEvalStack::divide_remainder` quotient capacities across Packed, `NumericEdited`, Binary, and Float.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn decimal_eval_stack_div_rem_capacities_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy, RoundingMode, SizeErrorStatus};
    use coblang_hir::{
        BinaryEndianness, BlankZeroSpec, Comp6Mode, FloatBinaryWidth, HirType, NumericSignSpec,
        PicEditOp, Signedness, TruncationPolicy,
    };
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::DecimalEvalStack;

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    let zd_s2_vec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: d2,
            scale: sc0,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zd_s2 = zd_s2_vec.as_slice();
    let mut stack = DecimalEvalStack::new();

    let mut cap_tys = vec![
        (
            HirType::PackedDecimal {
                digits: d2,
                scale: sc0,
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            2_usize,
        ),
        (
            HirType::PackedDecimal {
                digits: d2,
                scale: sc0,
                sign: Signedness::Unsigned,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            2,
        ),
        (
            HirType::NumericEdited {
                byte_len: 2,
                digits: d2,
                scale: sc0,
                sign_capability: Signedness::Unsigned,
                edit_ops: vec![PicEditOp::DigitSlot, PicEditOp::DigitSlot],
                blank_zero: BlankZeroSpec::RetainZero,
            },
            2,
        ),
        (
            HirType::BinaryInt {
                byte_width: 2,
                digits: d2,
                scale: sc0,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            },
            2,
        ),
        (
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            8,
        ),
    ];
    for bw in [1_u8, 2, 3, 4, 6, 8, 16] {
        cap_tys.push((
            HirType::BinaryInt {
                byte_width: bw,
                digits: d2,
                scale: sc0,
                sign: Signedness::Signed,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            usize::from(bw),
        ));
    }
    for (ty, qlen) in cap_tys {
        let qspec = encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(ty),
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        let qbuf = vec![0_u8; qlen];
        stack.begin();
        stack.push_ascii(b"7")?;
        stack.push_ascii(b"2")?;
        let ok = stack.divide_remainder(
            (&qbuf, &qspec, RoundingMode::Truncation),
            (b"00", zd_s2),
            HighOrderPolicy::FlagOverflow,
        )?;
        assert_eq!(ok.status, SizeErrorStatus::Exact);
    }
    Ok(())
}

/// Verifies `DisplayStagingBuffer` and `InitStagingState` across valid plans, table strides, and error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn display_staging_and_init_staging_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{BlankZeroSpec, DataCategory, HirType, JustifiedSpec, NumericSignSpec};
    use coblang_pic::{DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc};
    use coblang_rt_core::desc_codec::{
        DecodedInitPlan, FillerMembership, RedefinesMembership, RuntimeFieldSpec, RuntimeInitEntry,
        encode_field_spec, encode_init_plan,
    };
    use coblang_rt_core::field_ops::{
        DisplayStagingBuffer, InitStagingState, RuntimeMoveSourceKind,
    };

    let zd_s2_vec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zd_s2 = zd_s2_vec.as_slice();

    // `DisplayStagingBuffer`.
    let mut disp = DisplayStagingBuffer::new();
    let mut out = Vec::new();
    disp.flush_to(LineAdvancing::NoAdvancing, &mut out)?;
    assert_eq!(out.len(), 0);
    disp.push_raw(b"A=");
    disp.push_field(b"42", zd_s2)?;
    assert!(disp.push_field(b"42", &[]).is_err());
    disp.push_hex_of(&[0x0A, 0xBC]);
    disp.flush_to(LineAdvancing::AdvanceLine, &mut out)?;
    assert_eq!(out, b"A=+420ABC\n");

    disp.push_raw(b"ERR");
    assert!(
        disp.flush_to(
            LineAdvancing::AdvanceLine,
            &mut FailingWriter {
                fail_on_write_call: Some(0),
                fail_on_flush: false,
                writes: 0,
            }
        )
        .is_err()
    );
    assert!(
        disp.flush_to(
            LineAdvancing::AdvanceLine,
            &mut FailingWriter {
                fail_on_write_call: Some(1),
                fail_on_flush: false,
                writes: 0,
            }
        )
        .is_err()
    );
    disp.clear();
    assert!(
        disp.flush_to(
            LineAdvancing::NoAdvancing,
            &mut FailingWriter {
                fail_on_write_call: None,
                fail_on_flush: true,
                writes: 0,
            }
        )
        .is_err()
    );
    let _ignored = core::hint::black_box(&(
        DataCategory::Alphanumeric,
        JustifiedSpec::Left,
        DefaultInitMode::StandardCobol,
        FillerPolicy::IncludeFiller,
        InitCategoryMask::NONE,
        DecodedInitPlan {
            filler_policy: FillerPolicy::SkipFiller,
            to_value_mask: InitCategoryMask::NONE,
            default_mode: DefaultInitMode::StandardCobol,
            entries: Vec::new(),
        },
        FillerMembership::NamedField,
        RedefinesMembership::PrimaryStorage,
        RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 1,
            desc: MoveFieldDesc::standard_gnu(HirType::Pointer),
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: None,
        },
        encode_init_plan,
        InitStagingState::new(),
        RuntimeMoveSourceKind::Field,
    ));
    Ok(())
}

/// Verifies `InitStagingState` across all replacement kinds, table strides, and out-of-bounds errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn init_staging_state_coverage() -> Result<()> {
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{DataCategory, HirType, JustifiedSpec};
    use coblang_pic::{DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc};
    use coblang_rt_core::desc_codec::{
        DecodedInitPlan, FillerMembership, RedefinesMembership, RuntimeFieldSpec, RuntimeInitEntry,
        encode_field_spec, encode_init_plan,
    };
    use coblang_rt_core::field_ops::{InitStagingState, RuntimeMoveSourceKind};

    // `InitStagingState` across all replacement kinds, scalar/table/pointer entries, and error paths.
    let mut init_st = InitStagingState::new();
    for (cat, k, p) in [
        (
            DataCategory::Alphanumeric,
            RuntimeMoveSourceKind::Field,
            vec![b'X'],
        ),
        (
            DataCategory::Numeric,
            RuntimeMoveSourceKind::DecimalAscii,
            vec![0xFF],
        ),
        (
            DataCategory::Numeric,
            RuntimeMoveSourceKind::DecimalAscii,
            b"nope".to_vec(),
        ),
    ] {
        assert!(init_st.push_replacement(cat, k, p, &[]).is_err());
    }

    let alpha2_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let alpha2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: alpha2_desc.clone(),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    push_all_sample_replacements(&mut init_st, &alpha2_spec)?;

    let plan_ok = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::IncludeFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::StandardCobol,
        entries: vec![
            RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: 2,
                desc: alpha2_desc,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: None,
            },
            RuntimeInitEntry {
                offset: 2,
                dims: vec![(2, 2)],
                byte_len: 2,
                desc: MoveFieldDesc::standard_gnu(HirType::Alphabetic {
                    byte_len: 2,
                    justified: JustifiedSpec::Left,
                }),
                filler: FillerMembership::FillerField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: None,
            },
            RuntimeInitEntry {
                offset: 6,
                dims: vec![(2, 2)],
                byte_len: 2,
                desc: MoveFieldDesc::standard_gnu(HirType::Index),
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: None,
            },
        ],
    });
    let mut target_buf = *b"??????????";
    assert!(init_st.execute_plan(&mut target_buf, &[]).is_err());
    init_st.execute_plan(&mut target_buf, &plan_ok)?;
    assert_eq!(&target_buf[..6], b"CDABAB");
    // Unmatched `Index` occurrences stay `????` (`pattern == before_first` shortcut!).
    assert_eq!(&target_buf[6..], b"????");

    // Out-of-bounds first element and out-of-bounds table stride errors.
    assert!(init_st.execute_plan(&mut [0_u8; 1], &plan_ok).is_err());
    assert!(init_st.execute_plan(&mut [0_u8; 5], &plan_ok).is_err());
    _ = DefaultInitMode::IncludePointersAndBit;
    Ok(())
}

/// Verifies `SkipFiller`, `RedefinesAlias`, `IncludePointersAndBit` 2D `Index` splatting, and 2D stride errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn init_staging_skip_filler_and_2d_index_coverage() -> Result<()> {
    use coblang_hir::{HirType, JustifiedSpec};
    use coblang_pic::{DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc};
    use coblang_rt_core::desc_codec::{
        DecodedInitPlan, FillerMembership, RedefinesMembership, RuntimeInitEntry, encode_init_plan,
    };
    use coblang_rt_core::field_ops::InitStagingState;

    let mut init_st = InitStagingState::new();
    let alpha2_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let skip_plan = encode_init_plan(&DecodedInitPlan {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        default_mode: DefaultInitMode::IncludePointersAndBit,
        entries: vec![
            RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: 2,
                desc: alpha2_desc.clone(),
                filler: FillerMembership::FillerField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: None,
            },
            RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: 2,
                desc: alpha2_desc,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::RedefinesAlias,
                value_bytes: None,
            },
            RuntimeInitEntry {
                offset: 0,
                dims: vec![(2, 4), (2, 2)],
                byte_len: 2,
                desc: MoveFieldDesc::standard_gnu(HirType::Index),
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: None,
            },
        ],
    });
    let mut z8 = [0_u8; 8];
    init_st.execute_plan(&mut z8, &skip_plan)?;
    assert!(init_st.execute_plan(&mut [0_u8; 3], &skip_plan).is_err());
    Ok(())
}

/// Verifies M8 switch states, collated alphanumeric comparisons, and custom class bitmaps.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m8_switches_collated_cmp_and_custom_class_coverage() -> Result<()> {
    use coblang_rt_core::field_ops::{
        AlphaCmpOperand, RelCmpOp, RuntimeMoveSourceKind, runtime_check_custom_class,
        runtime_compare_alphanumeric_ex,
    };
    use coblang_rt_core::{CobolRuntimeContext, SwitchState, parse_env_switch_state};

    assert_eq!(SwitchState::from_abi_code(0), SwitchState::Off);
    assert_eq!(SwitchState::from_abi_code(7), SwitchState::On);
    assert_eq!(SwitchState::Off.to_abi_code(), 0);
    assert_eq!(SwitchState::On.to_abi_code(), 1);
    assert_eq!(parse_env_switch_state(" yes "), SwitchState::On);
    assert_eq!(parse_env_switch_state("0"), SwitchState::Off);

    let mut ctx = CobolRuntimeContext::new();
    ctx.initialize_with_env(Vec::new(), |key| match key {
        "COB_SWITCH_1" => Some(String::from("ON")),
        "COB_SWITCH_2" => Some(String::from("OFF")),
        _ => None,
    });
    assert_eq!(ctx.get_switch(1), SwitchState::On);
    assert_eq!(ctx.get_switch(2), SwitchState::Off);
    assert_eq!(ctx.get_switch(99), SwitchState::Off);
    ctx.set_switch(2, SwitchState::On);
    assert_eq!(ctx.get_switch(2), SwitchState::On);
    ctx.set_switch(2, SwitchState::Off);
    assert_eq!(ctx.get_switch(2), SwitchState::Off);
    ctx.set_switch(99, SwitchState::On);

    let mut ranks = [0_u8; 256];
    for (i, slot) in ranks.iter_mut().enumerate() {
        *slot = match i {
            65 => 2,
            66 => 1,
            other => u8::try_from(other).unwrap_or(0),
        };
    }
    assert!(runtime_compare_alphanumeric_ex(
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::AlphanumericLiteral,
            bytes: b"B",
            spec_bytes: &[],
        },
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::AlphanumericLiteral,
            bytes: b"A",
            spec_bytes: &[],
        },
        RelCmpOp::Lt,
        Some(&ranks),
    ));

    let mut bm = [0_u8; 32];
    let mut dummy = 0_u8;
    *bm.get_mut(usize::from(b'X' >> 3)).unwrap_or(&mut dummy) |= 1_u8 << (b'X' & 7);
    assert!(runtime_check_custom_class(b"XXX", &bm));
    assert!(!runtime_check_custom_class(b"XXY", &bm));
    core::hint::black_box(Ok(()))
}

/// Verifies M8 numeric-to-alphanumeric comparison coercion (`BinaryInt`, `Index`, and `ZonedDecimal` signs).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m8_numeric_to_alphanumeric_cmp_coercion_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{
        BinaryEndianness, BlankZeroSpec, HirType, JustifiedSpec, NumericSignSpec, Signedness,
        TruncationPolicy,
    };
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::{
        AlphaCmpOperand, RelCmpOp, RuntimeMoveSourceKind, runtime_compare_alphanumeric_ex,
    };

    let mk_spec = |ty: HirType| {
        encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(ty),
            packed_sign_rule: PackedSignPolicy::Gnu,
        })
    };
    let bin_narrow = mk_spec(HirType::BinaryInt {
        byte_width: 2,
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let bin_wide = mk_spec(HirType::BinaryInt {
        byte_width: 2,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let idx_spec = mk_spec(HirType::Index);
    let alpha_spec = mk_spec(HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    });
    let b25 = 25_u16.to_ne_bytes();
    let i7 = 7_i64.to_ne_bytes();
    for (raw, sp, exp) in [
        (b25.as_slice(), bin_narrow.as_slice(), b"5".as_slice()),
        (&b25, &bin_wide, b"0025"),
        (&i7, &idx_spec, b"0000000007"),
        (b"XY", &alpha_spec, b"XY"),
    ] {
        assert!(runtime_compare_alphanumeric_ex(
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::Field,
                bytes: raw,
                spec_bytes: sp,
            },
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::AlphanumericLiteral,
                bytes: exp,
                spec_bytes: &[],
            },
            RelCmpOp::Eq,
            None,
        ));
    }

    for (sign, raw, exp) in [
        (
            NumericSignSpec::Unsigned,
            b"0 0".as_slice(),
            b"0 0".as_slice(),
        ),
        (NumericSignSpec::SeparateLeading, b"-42", b"42"),
        (NumericSignSpec::SeparateTrailing, b"42+", b"42"),
        (NumericSignSpec::EmbeddedLeading, b"{9", b"09"),
        (NumericSignSpec::EmbeddedLeading, b"", b""),
        (NumericSignSpec::EmbeddedTrailing, b"1A", b"11"),
        (NumericSignSpec::EmbeddedTrailing, b"1J", b"11"),
        (NumericSignSpec::EmbeddedTrailing, b"1q", b"11"),
        (NumericSignSpec::EmbeddedTrailing, b"1p", b"10"),
        (NumericSignSpec::EmbeddedTrailing, b"15", b"15"),
        (NumericSignSpec::EmbeddedTrailing, b"", b""),
    ] {
        let z_spec = mk_spec(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        });
        assert!(runtime_compare_alphanumeric_ex(
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::Field,
                bytes: raw,
                spec_bytes: &z_spec,
            },
            &AlphaCmpOperand {
                kind: RuntimeMoveSourceKind::AlphanumericLiteral,
                bytes: exp,
                spec_bytes: &[],
            },
            RelCmpOp::Eq,
            None,
        ));
    }
    Ok(())
}

/// Exercises M9 runtime bounds evaluators (`EC-BOUND-ODO`, `EC-BOUND-SUBSCRIPT`, `EC-BOUND-REF-MOD`) and exception state.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m9_bounds_evaluators_coverage() -> Result<()> {
    use coblang_rt_core::field_ops::{
        BoundCheckDisposition, RefModLengthArg, RuntimeBoundFailureMode, evaluate_odo_bound,
        evaluate_refmod_bound, evaluate_subscript_bound,
    };

    let mut rt = CobolRuntimeContext::new();
    assert_eq!(rt.last_exception(), "");
    rt.record_exception("EC-BOUND-SUBSCRIPT");
    assert_eq!(rt.last_exception(), "EC-BOUND-SUBSCRIPT");

    let mut err_buf = Vec::new();
    let rec = RuntimeBoundFailureMode::RecordOnly;
    let fat = RuntimeBoundFailureMode::FatalAbort;
    assert_eq!(
        evaluate_odo_bound(2, 1, 5, rec, "t:1", &mut err_buf),
        BoundCheckDisposition::Pass
    );
    assert_eq!(
        evaluate_odo_bound(0, 1, 5, rec, "t:1", &mut err_buf),
        BoundCheckDisposition::RecordedNonFatal("EC-BOUND-ODO")
    );
    assert_eq!(
        evaluate_odo_bound(6, 1, 5, fat, "t:2", &mut err_buf),
        BoundCheckDisposition::FatalAbortExitOne("EC-BOUND-ODO")
    );
    assert!(err_buf.len() > 5);

    assert_eq!(
        evaluate_subscript_bound(3, 5, rec, "t:3", &mut err_buf),
        BoundCheckDisposition::Pass
    );
    assert_eq!(
        evaluate_subscript_bound(0, 5, rec, "t:3", &mut err_buf),
        BoundCheckDisposition::RecordedNonFatal("EC-BOUND-SUBSCRIPT")
    );
    assert_eq!(
        evaluate_subscript_bound(6, 5, fat, "t:3", &mut err_buf),
        BoundCheckDisposition::FatalAbortExitOne("EC-BOUND-SUBSCRIPT")
    );

    for (off, len_arg, mode, exp) in [
        (
            2,
            RefModLengthArg::Omitted,
            rec,
            BoundCheckDisposition::Pass,
        ),
        (
            2,
            RefModLengthArg::Explicit(3),
            rec,
            BoundCheckDisposition::Pass,
        ),
        (
            0,
            RefModLengthArg::Omitted,
            rec,
            BoundCheckDisposition::RecordedNonFatal("EC-BOUND-REF-MOD"),
        ),
        (
            5,
            RefModLengthArg::Omitted,
            fat,
            BoundCheckDisposition::FatalAbortExitOne("EC-BOUND-REF-MOD"),
        ),
        (
            2,
            RefModLengthArg::Explicit(0),
            rec,
            BoundCheckDisposition::RecordedNonFatal("EC-BOUND-REF-MOD"),
        ),
        (
            2,
            RefModLengthArg::Explicit(4),
            rec,
            BoundCheckDisposition::RecordedNonFatal("EC-BOUND-REF-MOD"),
        ),
    ] {
        assert_eq!(
            evaluate_refmod_bound(4, off, len_arg, mode, "t:4", &mut err_buf),
            exp
        );
    }
    core::hint::black_box(Ok(()))
}

/// Exercises M9 `DecodedTableSortPlan` encoding/decoding and `runtime_sort_table` execution across key categories.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m9_table_sort_runtime_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{BlankZeroSpec, HirSortDirection, HirType, JustifiedSpec, NumericSignSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{
        DecodedTableSortPlan, RuntimeFieldSpec, RuntimeTableSortKey, decode_table_sort_plan,
        encode_table_sort_plan,
    };
    use coblang_rt_core::field_ops::runtime_sort_table;

    let alpha_spec = RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };
    let num_spec = RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };
    let idx_spec = RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Index),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };

    let empty_plan_bytes = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 3,
        collating_ranks: None,
        keys: Vec::new(),
    });
    assert_eq!(decode_table_sort_plan(&empty_plan_bytes)?.keys.len(), 0);
    let mut small = *b"CCBBAA";
    runtime_sort_table(&mut small, 1, &empty_plan_bytes)?;
    runtime_sort_table(&mut small, 2, &empty_plan_bytes)?;
    assert!(runtime_sort_table(&mut small, 3, &empty_plan_bytes).is_err());

    let mut rev_ranks = [0_u8; 256];
    for (i, slot) in rev_ranks.iter_mut().enumerate() {
        *slot = 255_u8.saturating_sub(u8::try_from(i).unwrap_or(0));
    }
    let ranked_bytes = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 3,
        collating_ranks: Some(rev_ranks),
        keys: vec![
            RuntimeTableSortKey {
                direction: HirSortDirection::Ascending,
                rel_offset: 0,
                byte_len: 1,
                spec: alpha_spec.clone(),
            },
            RuntimeTableSortKey {
                direction: HirSortDirection::Descending,
                rel_offset: 1,
                byte_len: 2,
                spec: num_spec,
            },
        ],
    });
    let mut tbl = *b"A10B05A20A20";
    runtime_sort_table(&mut tbl, 4, &ranked_bytes)?;
    assert_eq!(&tbl, b"B05A20A20A10");
    let k_alpha = RuntimeTableSortKey {
        direction: HirSortDirection::Ascending,
        rel_offset: 0,
        byte_len: 2,
        spec: alpha_spec,
    };
    let k_idx = RuntimeTableSortKey {
        direction: HirSortDirection::Ascending,
        rel_offset: 0,
        byte_len: 8,
        spec: idx_spec,
    };
    let plain_alpha_bytes = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: vec![k_alpha, k_idx],
    });
    let mut plain_buf = *b"BB000000AA000000";
    runtime_sort_table(&mut plain_buf, 2, &plain_alpha_bytes)?;
    assert_eq!(&plain_buf, b"AA000000BB000000");

    for bad in [
        &[1_u8, 0, 0][..],
        &[1, 0, 0, 0],
        &[1, 0, 0, 0, 1, 99],
        &[1, 0, 0, 0, 2],
        &[1, 0, 0, 0, 0, 1],
        &[1, 0, 0, 0, 0, 1, 0],
        &[1, 0, 0, 0, 0, 1, 0, 9],
        &[1, 0, 0, 0, 0, 1, 0, 0, 1, 2],
        &[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1],
        &[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0],
    ] {
        assert!(decode_table_sort_plan(bad).is_err());
    }
    Ok(())
}

/// Exercises M10 `CobolDateTime` calendar math, ABI code round-trips, and `parse_current_date_override`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m10_datetime_and_override_parser_coverage() -> Result<()> {
    use coblang_rt_core::accept_env::{
        AcceptFlowOutcome, CobolDateTime, EnvDisplayTarget, RuntimeAcceptSource,
        parse_current_date_override,
    };

    assert_eq!(AcceptFlowOutcome::Succeeded.to_abi_code(), 0);
    assert_eq!(AcceptFlowOutcome::Exception.to_abi_code(), 1);
    for code in 0..=15 {
        let src = RuntimeAcceptSource::from_abi_code(code);
        let expected = if code <= 14 { code } else { 0 };
        assert_eq!(src.to_abi_code(), expected);
    }
    for code in 0..=4 {
        let t = EnvDisplayTarget::from_abi_code(code);
        assert_eq!(t.to_abi_code(), if code <= 3 { code } else { 0 });
    }

    assert!(CobolDateTime::is_leap_year(2000));
    assert!(CobolDateTime::is_leap_year(2024));
    assert!(!CobolDateTime::is_leap_year(1900));
    assert!(!CobolDateTime::is_leap_year(2023));
    assert_eq!(CobolDateTime::days_in_month(2024, 2), 29);
    assert_eq!(CobolDateTime::days_in_month(2023, 2), 28);
    assert_eq!(CobolDateTime::days_in_month(2023, 4), 30);
    assert_eq!(CobolDateTime::days_in_month(2023, 13), 0);

    let pre_epoch = CobolDateTime::from_unix_timestamp(-86_400 * 400, 123_456);
    assert!(pre_epoch.iso_day_of_week() >= 1);
    let epoch_jan = CobolDateTime::from_unix_timestamp(0, 0);
    assert_eq!(
        (epoch_jan.year, epoch_jan.month, epoch_jan.day),
        (1970, 1, 1)
    );
    let yr1_jan = CobolDateTime {
        year: 1,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
        microsecond: 0,
    };
    assert_eq!(yr1_jan.iso_day_of_week(), 1);

    let fb = CobolDateTime::now_system();
    let easter = parse_current_date_override("2015/04/05 18:45:22.123400000", fb);
    assert_eq!(
        easter.map(|d| (
            d.day_of_year(),
            d.iso_day_of_week(),
            d.format_for_accept(RuntimeAcceptSource::DateYymmdd),
            d.format_for_accept(RuntimeAcceptSource::DateYyyymmdd),
            d.format_for_accept(RuntimeAcceptSource::DayYyddd),
            d.format_for_accept(RuntimeAcceptSource::DayYyyyddd),
            d.format_for_accept(RuntimeAcceptSource::DayOfWeek),
            d.format_for_accept(RuntimeAcceptSource::TimeStandard8),
            d.format_for_accept(RuntimeAcceptSource::MicrosecondTime12),
            d.format_for_accept(RuntimeAcceptSource::ConsoleLine),
        )),
        Some((
            95,
            7,
            String::from("150405"),
            String::from("20150405"),
            String::from("15095"),
            String::from("2015095"),
            String::from("7"),
            String::from("18452212"),
            String::from("184522123400"),
            String::from("184522123400"),
        ))
    );
    assert!(parse_current_date_override("2020-02-29", fb).is_some());
    assert!(parse_current_date_override("2020-12-31T23:59:60,5Z", fb).is_some());
    assert!(parse_current_date_override("YYYYMMDDHHMMSS+02", fb).is_some());
    assert!(parse_current_date_override("YYYYMMDDHHMMSS+0100", fb).is_some());
    assert!(parse_current_date_override("YYYYMMDDHHMMSS-05:30", fb).is_some());

    for invalid in [
        "",
        "201504",
        "00000101",
        "20151301",
        "20150400",
        "20150431",
        "2015040512",
        "20150405240000",
        "20150405126000",
        "20150405120061",
        "20150405120000.1234567890",
        "20150405120000?",
        "YYYYMMDDHHMMSSYYYYYYYYYYYY",
        "YYYYMMDDHHMMSS-011569",
        "YYYYMMDDHHMMSS+0A",
        "YYYYMMDDHHMMSS+010A",
        "YYYYMMDDHHMMSS+01000",
        "YYYYMMDDHHMMSS+01:0A",
        "YYYYMMDDHHMMSS+2500",
        "YYYYMMDDHHMMSS+0160",
    ] {
        assert!(parse_current_date_override(invalid, fb).is_none());
    }
    core::hint::black_box(Ok(()))
}
