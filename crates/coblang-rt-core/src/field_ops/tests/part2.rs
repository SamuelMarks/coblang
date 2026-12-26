//! Unit test slice `part2` for `field_ops`.

use super::*;

/// Covers collated `FigHigh`/`FigLow` moves, `DecimalAscii` float/fixed moves, and `MicroFocus` figurative zoned moves.
#[test]
fn collated_and_float_runtime_move_branches() {
    let a2_spec = RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: coblang_hir::JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    };
    let coll_a2 = encode_field_spec_with_collation(&a2_spec, b'A', b'9');
    let mut dst2 = [0_u8; 2];
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::FigHigh,
            &[],
            &[],
            &mut dst2,
            &coll_a2,
        )
        .is_ok(),
    );
    must(&dst2 == b"99");
    must(
        runtime_execute_move(RuntimeMoveSourceKind::FigLow, &[], &[], &mut dst2, &coll_a2).is_ok(),
    );
    must(&dst2 == b"AA");

    let f64_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let mut f8 = [0_u8; 8];
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1.5E1",
            &[],
            &mut f8,
            &f64_s,
        )
        .is_ok(),
    );
    must(f8 == 15.0_f64.to_ne_bytes());

    let mut mf_z2_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: dc(2),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    mf_z2_desc.overpunch = OverpunchDialect::MicroFocus;
    let mf_z2 = encode_field_spec(&RuntimeFieldSpec {
        desc: mf_z2_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    must(
        runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut dst2, &mf_z2).is_ok(),
    );
    must(&dst2 == b"00");
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1.5E1",
            &[],
            &mut dst2,
            &mf_z2,
        )
        .is_ok(),
    );
    must(&dst2 == b"15");
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E",
            &[],
            &mut dst2,
            &mf_z2,
        )
        .is_err(),
    );
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1E200",
            &[],
            &mut dst2,
            &mf_z2,
        )
        .is_err(),
    );
}

/// Covers `Bits128 -> Decimal128`, edited/zoned `push_field`, and `divide_remainder` error edges.
#[test]
fn zoned_fallback_edited_and_refmod_zero_branches() {
    let mut st = DecimalEvalStack::new();
    let f128_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let d128_s = spec_bytes(
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_iso = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let ae_s = spec_bytes(
        HirType::AlphanumericEdited {
            byte_len: 2,
            edit_ops: vec![
                coblang_hir::PicEditOp::AnyCharSlot,
                coblang_hir::PicEditOp::AnyCharSlot,
            ],
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let ne_s = spec_bytes(
        HirType::NumericEdited {
            byte_len: 2,
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            edit_ops: vec![
                coblang_hir::PicEditOp::DigitSlot,
                coblang_hir::PicEditOp::DigitSlot,
            ],
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );

    let mut b16 = [0_u8; 16];
    let mut z2 = *b"00";
    let _ignored = st.push_field(&f128_bytes(3.25), &f128_s);
    let _ignored = st.store_top(
        &mut b16,
        &d128_s,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    st.begin();
    let _ignored = st.push_field(&b16, &d128_s);
    let _ignored = st.store_top(
        &mut z2,
        &z2_u,
        RoundingMode::Truncation,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );

    st.begin();
    must(st.push_field(b"12", &ae_s).is_err());
    let _ignored = st.push_field(b"12", &ne_s);
    let _ignored = st.push_field(b"12", &z2_iso);
    let _ignored = st.push_field(b"\x01\x02", &z2_u);
    let _ignored = st.pop_decimal();
    let _ignored = st.pop_decimal();
    let _ignored = st.pop_decimal();
}

/// Covers `divide_remainder` error propagation on NaN operands and malformed/non-numeric quotient specs.
#[test]
fn divide_remainder_error_branches() {
    let mut st = DecimalEvalStack::new();
    let d128_s = spec_bytes(
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let ae_s = spec_bytes(
        HirType::AlphanumericEdited {
            byte_len: 2,
            edit_ops: vec![
                coblang_hir::PicEditOp::AnyCharSlot,
                coblang_hir::PicEditOp::AnyCharSlot,
            ],
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let _ignored = st.push_ascii(b"10");
    let _ignored = st.push_field(&[0xFF; 16], &d128_s);
    must(
        st.divide_remainder(
            (b"00", &z2_u, RoundingMode::Truncation),
            (b"00", &z2_u),
            HighOrderPolicy::FlagOverflow,
        )
        .is_err(),
    );
    st.begin();
    let _ignored = st.push_field(&[0xFF; 16], &d128_s);
    let _ignored = st.push_ascii(b"2");
    must(
        st.divide_remainder(
            (b"00", &z2_u, RoundingMode::Truncation),
            (b"00", &z2_u),
            HighOrderPolicy::FlagOverflow,
        )
        .is_err(),
    );
    st.begin();
    let _ignored = st.push_ascii(b"10");
    let _ignored = st.push_ascii(b"3");
    must(
        st.divide_remainder(
            (b"00", &[0xFF], RoundingMode::Truncation),
            (b"00", &z2_u),
            HighOrderPolicy::FlagOverflow,
        )
        .is_err(),
    );
    st.begin();
    let _ignored = st.push_ascii(b"10");
    let _ignored = st.push_ascii(b"3");
    let _ignored = st.divide_remainder(
        (b"00", &ae_s, RoundingMode::Truncation),
        (b"00", &z2_u),
        HighOrderPolicy::FlagOverflow,
    );
}

/// Covers `Prohibited` fixed-decimal store, `-0` `ModuloTruncate`, and `ExplicitZeroAllowed`/`Omitted` refmod bounds.
#[test]
fn prohibited_decimal_neg_zero_and_refmod_zero_branches() {
    let mut st = DecimalEvalStack::new();
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_s = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut z2 = *b"00";
    let _ignored = st.push_ascii(b"1.5");
    must(
        st.store_top_with_cause(
            &mut z2,
            &z2_u,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        )
        .ok()
            == Some((
                SizeErrorStatus::Overflowed,
                SizeOverflowCause::ProhibitedTruncation,
            )),
    );

    st.begin();
    let _ignored = st.push_ascii(b"-100");
    let _ignored = st.store_top(
        &mut z2,
        &z2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );

    let mut sink = Vec::new();
    for (off, arg) in [
        (0_i64, RefModLengthArg::Omitted),
        (1, RefModLengthArg::Explicit(4)),
        (1, RefModLengthArg::Explicit(5)),
        (2, RefModLengthArg::Explicit(4)),
        (1, RefModLengthArg::ExplicitZeroAllowed(0)),
        (1, RefModLengthArg::ExplicitZeroAllowed(-1)),
        (2, RefModLengthArg::ExplicitZeroAllowed(5)),
        (5, RefModLengthArg::Omitted),
        (6, RefModLengthArg::Omitted),
    ] {
        let _ignored = evaluate_refmod_bound(
            4,
            off,
            arg,
            RuntimeBoundFailureMode::RecordOnly,
            "t.cob:1\tX",
            &mut sink,
        );
    }
}

/// Covers repeated sticky errors across float/scientific ops and short destination slices.
#[test]
fn float_sticky_short_slice_and_prohibited_edges() {
    let mut st = DecimalEvalStack::new();
    let f32_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let f64_iso = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let f64_gnu = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let f128_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let d64_s = spec_bytes(
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let d128_s = spec_bytes(
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );

    // Trigger sticky_status twice in a row on Bits128, FloatDec, Bits64 (`gnu_tol == true`), and SciExpr.
    let _ignored = st.push_field(&f128_bytes(1.0), &f128_s);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);

    st.begin();
    let _ignored = st.push_field(&b128_bytes("1"), &d128_s);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);

    st.begin();
    let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_gnu);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);

    st.begin();
    let _ignored = st.push_ascii(b"1E0");
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);

    // Short destination buffers (`len == 1`) across float store helpers.
    let mut tiny = [0_u8; 1];
    for spec in [&f32_s, &f64_iso, &f128_s, &d64_s, &d128_s] {
        let _ignored = st.store_top(
            &mut tiny,
            spec,
            RoundingMode::Prohibited,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
    st.begin();
    let _ignored = st.push_field(&b128_bytes("1E500"), &d128_s);
    for spec in [&f32_s, &f64_iso, &d64_s] {
        let _ignored = st.store_top(
            &mut tiny,
            spec,
            RoundingMode::Prohibited,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
}

/// Covers `Prohibited` exact and high-order-overflow fixed-point target conversions.
#[test]
fn prohibited_exact_and_overflow_target_edges() {
    let mut st = DecimalEvalStack::new();
    let f64_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let f128_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let mut z2 = *b"00";
    let huge128 = ((0x4100_u128 << 112) | 1).to_ne_bytes();
    for b128 in [f128_bytes(2.0), huge128] {
        st.begin();
        let _ignored = st.push_field(&b128, &f128_s);
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
    for v64 in [2.0_f64, 1e200_f64] {
        st.begin();
        let _ignored = st.push_field(&v64.to_ne_bytes(), &f64_s);
        let _ignored = st.store_top(
            &mut z2,
            &z2_u,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
    st.begin();
    let _ignored = st.push_ascii(b"200");
    let _ignored = st.store_top(
        &mut z2,
        &z2_u,
        RoundingMode::Prohibited,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
}

/// Covers `PackedIntByteCapacity` guard permutations.
#[test]
fn packed_capacity_guard_edges() {
    let mut st = DecimalEvalStack::new();
    let p2_s = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let p38_s = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(38),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut p_pos = [0x09_u8, 0x9C];
    let mut p_bad = [0xFF_u8, 0xFF];
    let mut p38 = [
        0_u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0C,
    ];
    let mut z2 = *b"00";
    let _ignored = st.push_ascii(b"50");
    let _ignored = st.store_top(
        &mut p_pos,
        &p2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );
    let _ignored = st.store_top(
        &mut p_pos,
        &p2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::PackedIntByteCapacity,
    );
    let _ignored = st.store_top(
        &mut p_bad,
        &p2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );
    let _ignored = st.store_top(
        &mut z2,
        &z2_u,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );
    let _ignored = st.store_top(
        &mut p38,
        &p38_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );
}

/// Covers `-0.0` IBM display and zero-vs-nonzero float comparisons.
#[test]
fn zero_float_comparison_and_neg_zero_ibm_display_edges() {
    let mut st = DecimalEvalStack::new();
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let f64_gnu = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let f32_iso = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Ibm,
    );
    let f64_iso = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Ibm,
    );

    let _ignored = st.push_field(b"  ", &z2_u);
    let _ignored = st.push_field(b"05", &z2_u);
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(b"05", &z2_u);
    let _ignored = st.push_field(b"  ", &z2_u);
    must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));

    st.begin();
    let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_gnu);
    let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_gnu);
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_gnu);
    let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_gnu);
    must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));

    st.begin();
    let _ignored = st.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
    let _ignored = st.push_ascii(b"1");
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_iso);
    let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_iso);
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));

    let mut disp = DisplayStagingBuffer::new();
    let _ignored = disp.push_field(&(-0.0_f32).to_ne_bytes(), &f32_iso);
    must(!disp.take_bytes().is_empty());
}

/// Covers `EbcdicIbm` `FigQuote`, `Gnu` `FigSpace` zoned move, `IsoPicWidth` alpha cmp, `National` class check, and `INITIALIZE`.
#[test]
fn alpha_cmp_iso_style_and_odo_bound_edges() {
    let ebcdic_a1 = spec_bytes(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Ibm,
    );
    let nat_s = spec_bytes(
        HirType::National {
            char_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let _ignored =
        super::super::runtime_check_class(&[0x41], &nat_s, super::super::ClassTestKind::Alphabetic);

    let mut e_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 1,
        justified: coblang_hir::JustifiedSpec::Left,
    });
    e_desc.overpunch = OverpunchDialect::EbcdicIbm;
    let ebcdic_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: e_desc,
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    let mut b1 = [0_u8; 1];
    let _ignored = runtime_execute_move(
        RuntimeMoveSourceKind::FigQuote,
        &[],
        &[],
        &mut b1,
        &ebcdic_spec,
    );
    must(b1 == [0x7F]);
    let _ignored = runtime_execute_move(
        RuntimeMoveSourceKind::FigQuote,
        &[],
        &[],
        &mut b1,
        &ebcdic_a1,
    );

    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut z2 = *b"00";
    let _ignored = runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut z2, &z2_u);
    must(&z2 == b"  ");

    must(runtime_compare_alphanumeric_ex(
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::Field,
            bytes: b"A",
            spec_bytes: &ebcdic_a1,
        },
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::Field,
            bytes: b"A",
            spec_bytes: &ebcdic_a1,
        },
        RelCmpOp::Eq,
        None,
    ));
    must(runtime_compare_alphanumeric_ex(
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::AlphanumericLiteral,
            bytes: b"A",
            spec_bytes: &[],
        },
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::Field,
            bytes: b"A",
            spec_bytes: &ebcdic_a1,
        },
        RelCmpOp::Eq,
        None,
    ));
}

/// Covers `FigAll` empty comparisons, `byte_width: 0` integer alpha coercion, and `FillerField` `INITIALIZE`.
#[test]
fn alpha_cmp_fig_all_and_filler_init_edges() {
    let f64_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let bad_bin_s = spec_bytes(
        HirType::BinaryInt {
            byte_width: 0,
            digits: dc(1),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: coblang_hir::BinaryEndianness::Native,
            trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let _ignored = runtime_compare_alphanumeric_ex(
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::Field,
            bytes: &1.0_f64.to_ne_bytes(),
            spec_bytes: &f64_s,
        },
        &AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::Field,
            bytes: b"",
            spec_bytes: &bad_bin_s,
        },
        RelCmpOp::Eq,
        None,
    );
    for (lk, rk) in [
        (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::Field),
        (RuntimeMoveSourceKind::Field, RuntimeMoveSourceKind::FigAll),
        (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::FigAll),
    ] {
        let _ignored = runtime_compare_alphanumeric_ex(
            &AlphaCmpOperand {
                kind: lk,
                bytes: b"",
                spec_bytes: &[],
            },
            &AlphaCmpOperand {
                kind: rk,
                bytes: b"",
                spec_bytes: &[],
            },
            RelCmpOp::Eq,
            None,
        );
    }

    let e_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 1,
        justified: coblang_hir::JustifiedSpec::Left,
    });
    let entry = RuntimeInitEntry {
        offset: 0,
        byte_len: 1,
        dims: Vec::new(),
        filler: FillerMembership::FillerField,
        redefines: RedefinesMembership::PrimaryStorage,
        desc: e_desc,
        value_bytes: None,
    };
    for (pol, mask) in [
        (FillerPolicy::SkipFiller, InitCategoryMask::from_bits(0)),
        (FillerPolicy::IncludeFiller, InitCategoryMask::from_bits(0)),
        (
            FillerPolicy::IncludeFiller,
            InitCategoryMask::from_category(coblang_hir::DataCategory::Numeric),
        ),
        (
            FillerPolicy::IncludeFiller,
            InitCategoryMask::from_category(coblang_hir::DataCategory::Alphanumeric),
        ),
    ] {
        let spec = InitializeSpec {
            filler_policy: pol,
            to_value_mask: mask,
            replacements: &[],
            default_mode: DefaultInitMode::DefaultByteUnvalued(b' '),
        };
        let mut buf = *b"X";
        let _ignored = apply_init_entry_streaming(&mut buf, &entry, &spec);
    }
}

/// Covers `NearestEven` float->fixed target conversion, empty/signed zoned `push_field`, and `odo` bounds.
#[test]
fn float_nearest_even_target_and_odo_bound_edges() {
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_s = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let f64_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let f128_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let mut z2 = *b"00";
    let mut st = DecimalEvalStack::new();
    let _ignored = st.push_field(&[], &z2_u);
    let _ignored = st.push_field(b"00", &z2_s);
    st.begin();
    let _ignored = st.push_field(&f128_bytes(2.5), &f128_s);
    let _ignored = st.store_top(
        &mut z2,
        &z2_u,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    st.begin();
    let _ignored = st.push_field(&2.5_f64.to_ne_bytes(), &f64_s);
    let _ignored = st.store_top(
        &mut z2,
        &z2_u,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    z2 = *b"01";
    st.begin();
    let _ignored = st.push_ascii(b"5");
    let _ignored = st.store_top(
        &mut z2,
        &z2_u,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );

    let mut sink = Vec::new();
    let _ignored = evaluate_subscript_bound(
        9,
        5,
        RuntimeBoundFailureMode::RecordOnly,
        "t.cob:1\tTBL\todo",
        &mut sink,
    );
    let _ignored = evaluate_refmod_bound(
        4,
        1,
        RefModLengthArg::Explicit(5),
        RuntimeBoundFailureMode::RecordOnly,
        "t.cob:1\tX",
        &mut sink,
    );
}

/// Covers `-ffast-compare` vs `-fno-fast-compare` (`0208`), `ANY NUMERIC` dynamic width (`0152`),
/// `DefaultByteUnvalued` index init (`0011`), and `format_non_numeric_error` (`0030`).
#[test]
fn fast_compare_any_numeric_index_defaultbyte_and_non_numeric_diag() {
    let z6_int = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(6),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let z6_dec = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(6),
            scale: ScaleFactor::try_new(4).unwrap_or(ScaleFactor::ZERO),
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut st = DecimalEvalStack::default();
    must(st.fast_compare());
    let _ignored = st.push_field(b"      ", &z6_int);
    let _ignored = st.push_ascii(b"0");
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.push_field(b"      ", &z6_int);
    must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(b"      ", &z6_int);
    let _ignored = st.push_field(b"000000", &z6_int);
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(b"      ", &z6_dec);
    let _ignored = st.push_ascii(b"0");
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(b"      ", &z6_dec);
    let _ignored = st.push_field(b"000000", &z6_int);
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(b"      ", &z6_dec);
    let _ignored = st.push_field(b"000000", &z6_dec);
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));

    st.set_fast_compare(false);
    must(!st.fast_compare());
    st.begin();
    let _ignored = st.push_field(b"      ", &z6_int);
    let _ignored = st.push_ascii(b"0");
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(b"000000", &z6_int);
    let _ignored = st.push_ascii(b"0");
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
}

/// Covers `ANY NUMERIC` dynamic width (`0152`) and `DefaultByteUnvalued` index init (`0011`).
#[test]
fn any_numeric_dynamic_width_and_index_defaultbyte_coverage() {
    let mut st = DecimalEvalStack::default();
    let z1_any = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(1),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut any_u = *b"000000000";
    st.begin();
    let _ignored = st.push_field(&any_u, &z1_any);
    let _ignored = st.push_ascii(b"1");
    let _ignored = st.apply_binop(DecimalArithOp::Add);
    let _ignored = st.store_top(
        &mut any_u,
        &z1_any,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );
    must(&any_u == b"000000001");

    let mut any_s = *b"+000004096";
    st.begin();
    let _ignored = st.push_field(&any_s, &z1_any);
    let _ignored = st.push_ascii(b"1");
    let _ignored = st.apply_binop(DecimalArithOp::Sub);
    let _ignored = st.store_top(
        &mut any_s,
        &z1_any,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );
    must(&any_s == b"+000004095");

    // `DefaultByteUnvalued(0)` on `HirType::Index` (`0011`):
    let idx_plan = crate::desc_codec::encode_init_plan(&crate::desc_codec::DecodedInitPlan {
        filler_policy: FillerPolicy::IncludeFiller,
        to_value_mask: InitCategoryMask::ALL,
        default_mode: DefaultInitMode::DefaultByteUnvalued(0),
        entries: vec![RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: 8,
            desc: MoveFieldDesc::standard_gnu(HirType::Index),
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: None,
        }],
    });
    let mut idx_buf = 99_i64.to_ne_bytes();
    let mut init_st = InitStagingState::new();
    must(init_st.execute_plan(&mut idx_buf, &idx_plan).is_ok());
    must(i64::from_ne_bytes(idx_buf) == 0);
}

/// Covers `format_non_numeric_error` across `NUMERIC DISPLAY`, `COMP-3`, `COMP-6`, and non-numeric specs (`0030`).
#[test]
fn non_numeric_error_formatting_coverage() {
    let z6_int = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(6),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    must(format_non_numeric_error(b"000123", &z6_int, "prog.cob:16\tX-NUM").is_none());
    must(
        format_non_numeric_error(b"0\x00\x01123", &z6_int, "prog.cob:16\tX-NUM").as_deref()
            == Some(
                "libcob: prog.cob:16: error: 'X-NUM' (Type: NUMERIC DISPLAY) not numeric: '0\\000\\001123'\n",
            ),
    );
    let pk_u = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(6),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let pk_s = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(6),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let pk_c6 = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(6),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: coblang_hir::Comp6Mode::UnsignedComp6,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    must(
        format_non_numeric_error(&[0x00, 0x0A, 0x12, 0x3F], &pk_u, "prog2.cob:13\tX-NUM")
            .as_deref()
            == Some(
                "libcob: prog2.cob:13: error: 'X-NUM' (Type: PACKED-DECIMAL (unsigned)) not numeric: '0x000a123f'\n",
            ),
    );
    must(format_non_numeric_error(&[0xFF; 4], &pk_s, "p.cob:1\tP").is_some());
    must(format_non_numeric_error(&[0xFF; 3], &pk_c6, "p.cob:1\tC6").is_some());
    must(format_non_numeric_error(b"x", &[0xFF], "p.cob:1\tB").is_none());
    let al_s = spec_bytes(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    must(format_non_numeric_error(b"x", &al_s, "p.cob:1\tA").is_none());
}

/// Closes remaining `MOVE` fast-path and `runtime_check_class` gaps in `field_ops`.
#[test]
fn remaining_field_ops_branch_and_streaming_init_closure() {
    let al4 = spec_bytes(
        HirType::Alphanumeric {
            byte_len: 4,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let z2_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let z3_u = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(3),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let pk2_s = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );

    let mut dst4 = [0_u8; 4];
    must(runtime_execute_move(RuntimeMoveSourceKind::Field, b"42", &z2_u, &mut dst4, &al4).is_ok());
    must(&dst4 == b"42  ");
    must(runtime_execute_move(RuntimeMoveSourceKind::Field, b"4 ", &z2_u, &mut dst4, &al4).is_ok());
    must(
        runtime_execute_move(
            RuntimeMoveSourceKind::Field,
            &[0x04, 0x2C],
            &pk2_s,
            &mut dst4,
            &al4,
        )
        .is_ok(),
    );

    must(
        super::super::runtime_check_class(b"", &al4, super::super::ClassTestKind::Numeric).ok()
            == Some(false),
    );
    must(
        super::super::runtime_check_class(b"1234", &al4, super::super::ClassTestKind::Numeric).ok()
            == Some(true),
    );
    must(
        super::super::runtime_check_class(b"12A4", &al4, super::super::ClassTestKind::Numeric).ok()
            == Some(false),
    );

    remaining_decimal_ascii_float_move_edges();
    remaining_eval_stack_push_and_binop_edges(&z2_u, &z3_u);
    remaining_streaming_init_cases();
}
