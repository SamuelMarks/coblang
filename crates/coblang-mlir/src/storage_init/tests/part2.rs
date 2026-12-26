//! Unit test slice `part2` for `storage_init`.

use super::*;

/// Exercises `runtime_compare_alphanumeric_ex` and EBCDIC/float `runtime_execute_move` on the `rlib`.
#[test]
fn rt_core_rlib_alpha_cmp_union() {
    let mut eb_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 1,
        justified: JustifiedSpec::Left,
    });
    eb_desc.overpunch = OverpunchDialect::EbcdicIbm;
    eb_desc.display_style = HirDisplayStyle::IsoPicWidth;
    let eb_a1 = encode_field_spec(&RuntimeFieldSpec {
        desc: eb_desc,
        packed_sign_rule: PackedSignPolicy::Ibm,
    });
    let [_, f64_iso, _, _, _, _] = rlib_float_specs();
    let [z2_u, _] = rlib_z2_specs();
    let bad_bin = spec_bytes(
        HirType::BinaryInt {
            byte_width: 0,
            digits: dc(1),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut b1 = [0_u8; 1];
    let mut dst2 = [0_u8; 2];
    let mut f8 = [0_u8; 8];
    let _ignored = runtime_execute_move(RuntimeMoveSourceKind::FigQuote, &[], &[], &mut b1, &eb_a1);
    let _ignored = runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"1.5E1",
        &[],
        &mut f8,
        &f64_iso,
    );
    let _ignored =
        runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut dst2, &z2_u);

    let eb_op = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Field,
        bytes: b"A",
        spec_bytes: &eb_a1,
    };
    let lit_op = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::AlphanumericLiteral,
        bytes: b"A",
        spec_bytes: &[],
    };
    let bad_op = AlphaCmpOperand {
        kind: RuntimeMoveSourceKind::Field,
        bytes: b"",
        spec_bytes: &bad_bin,
    };
    let _ignored = runtime_compare_alphanumeric_ex(&eb_op, &eb_op, RelCmpOp::Eq, None);
    let _ignored = runtime_compare_alphanumeric_ex(&lit_op, &eb_op, RelCmpOp::Eq, None);
    let _ignored = runtime_compare_alphanumeric_ex(&bad_op, &lit_op, RelCmpOp::Eq, None);
    for (lk, rk) in [
        (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::Field),
        (RuntimeMoveSourceKind::Field, RuntimeMoveSourceKind::FigAll),
        (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::FigAll),
    ] {
        let l = AlphaCmpOperand {
            kind: lk,
            bytes: b"",
            spec_bytes: &[],
        };
        let r = AlphaCmpOperand {
            kind: rk,
            bytes: b"",
            spec_bytes: &[],
        };
        let _ignored = runtime_compare_alphanumeric_ex(&l, &r, RelCmpOp::Eq, None);
    }
}

/// Exercises `InitStagingState::execute_plan` filler and category-mask branches on the `rlib`.
#[test]
fn rt_core_rlib_init_staging_filler_union() {
    let mut b1 = [0_u8; 1];
    for (pol, mask) in [
        (FillerPolicy::SkipFiller, InitCategoryMask::from_bits(0)),
        (
            FillerPolicy::IncludeFiller,
            InitCategoryMask::from_category(DataCategory::Numeric),
        ),
        (
            FillerPolicy::IncludeFiller,
            InitCategoryMask::from_category(DataCategory::Alphanumeric),
        ),
    ] {
        let iplan = encode_init_plan(&DecodedInitPlan {
            filler_policy: pol,
            to_value_mask: mask,
            default_mode: DefaultInitMode::DefaultByteUnvalued(b' '),
            entries: vec![coblang_rt_core::desc_codec::RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: 1,
                desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                    byte_len: 1,
                    justified: JustifiedSpec::Left,
                }),
                filler: coblang_rt_core::desc_codec::FillerMembership::FillerField,
                redefines: coblang_rt_core::desc_codec::RedefinesMembership::PrimaryStorage,
                value_bytes: None,
            }],
        });
        let mut istag = coblang_rt_core::field_ops::InitStagingState::new();
        let _ignored = istag.execute_plan(&mut b1, &iplan);
    }
}

/// Exercises `DecimalEvalStack` push and negate paths on the `rlib`.
#[test]
fn rt_core_rlib_eval_stack_push_and_negate_union() {
    let [f32_iso, f64_iso, _, f128_iso, d64_s, d128_s] = rlib_float_specs();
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
    let bz_ne = spec_bytes(
        HirType::NumericEdited {
            byte_len: 2,
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Signed,
            edit_ops: vec![PicEditOp::DigitSlot, PicEditOp::DigitSlot],
            blank_zero: BlankZeroSpec::BlankWhenZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut st = DecimalEvalStack::new();
    must(st.pop_decimal().is_err());
    st.negate_top();
    must(st.push_field(&[0; 3], &f32_iso).is_err());
    must(st.push_field(&[0; 7], &f64_iso).is_err());
    must(st.push_field(&[0; 9], &f128_iso).is_err());
    must(st.push_field(&[0; 7], &d64_s).is_err());
    must(st.push_field(&[0xFF; 8], &d64_s).is_err());
    must(st.push_field(&[0; 9], &d128_s).is_err());
    must(st.push_ascii(b"1E").is_err());
    must(st.push_ascii(b"1e999999999999").is_err());

    let b64 = Decimal64Bid::parse_str("3.5", RoundingMode::NearestEven)
        .map_or([0_u8; 8], |(d, _)| d.to_ne_bytes());
    let f128_two = FloatBinary128::from_f64(2.5)
        .unwrap_or(FloatBinary128::ZERO)
        .to_ne_bytes();
    let _ignored = st.push_field(&b64, &d64_s);
    st.negate_top();
    let _ignored = st.pop_decimal();
    let _ignored = st.push_field(&f128_two, &f128_iso);
    st.negate_top();
    let _ignored = st.pop_decimal();
    let _ignored = st.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
    st.negate_top();
    let _ignored = st.pop_decimal();
    let _ignored = st.push_ascii(b"1E50");
    st.negate_top();
    let _ignored = st.push_ascii(b"1E100");
    st.negate_top();
    let _ignored = st.push_ascii(b"1.25E1");
    st.negate_top();
    let _ignored = st.pop_decimal();
    let _ignored = st.push_field(&[], &z2_u);
    let _ignored = st.push_field(b"12", &bz_ne);
    let _ignored = st.push_field(b"\x01\x02", &z2_u);
    let _ignored = st.push_field(b"00", &z2_s);
}

/// Exercises `DecimalEvalStack` Osvs, float/decimal binops, and sticky error paths on the `rlib`.
#[test]
fn rt_core_rlib_eval_stack_binop_and_sticky_union() {
    let [_, f64_iso, f64_gnu, f128_iso, _, d128_s] = rlib_float_specs();
    let b128_two = Decimal128Bid::parse_str("2", RoundingMode::NearestEven)
        .map_or([0_u8; 16], |(d, _)| d.to_ne_bytes());
    let f128_two = FloatBinary128::from_f64(2.5)
        .unwrap_or(FloatBinary128::ZERO)
        .to_ne_bytes();
    let mut st = DecimalEvalStack::new();
    st.set_arithmetic_mode(ArithmeticDialectMode::Osvs, 2, true);
    st.begin();
    let _ignored = st.push_ascii(b"1");
    let _ignored = st.push_ascii(b"3");
    let _ignored = st.apply_binop(DecimalArithOp::Div);

    for op in [
        DecimalArithOp::Add,
        DecimalArithOp::Sub,
        DecimalArithOp::Mul,
        DecimalArithOp::Div,
        DecimalArithOp::Pow,
    ] {
        st.begin();
        let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_iso);
        let _ignored = st.push_field(&b128_two, &d128_s);
        let _ignored = st.apply_binop(op);
        st.begin();
        let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_ascii(b"3");
        let _ignored = st.apply_binop(op);
        st.begin();
        let _ignored = st.push_ascii(b"2E0");
        let _ignored = st.push_ascii(b"3");
        let _ignored = st.apply_binop(op);
    }
    st.begin();
    let _ignored = st.push_field(&b128_two, &d128_s);
    let _ignored = st.push_field(&b128_two, &d128_s);
    let _ignored = st.apply_binop(DecimalArithOp::Add);
    for spec_err in [
        (d128_s.as_slice(), b128_two.as_slice()),
        (f64_gnu.as_slice(), &1.0_f64.to_ne_bytes()[..]),
        (f128_iso.as_slice(), &f128_two[..]),
    ] {
        st.begin();
        let _ignored = st.push_field(spec_err.1, spec_err.0);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
    }
    st.begin();
    let _ignored = st.push_ascii(b"1E0");
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Div);
    st.begin();
    let _ignored = st.push_ascii(b"1E100");
    let _ignored = st.push_ascii(b"2E0");
    let _ignored = st.apply_binop(DecimalArithOp::Add);
}

/// Exercises `DecimalEvalStack::store_top` `PackedIntByteCapacity` paths on the `rlib`.
#[test]
fn rt_core_rlib_store_top_packed_capacity_union() {
    let [z2_u, z2_s] = rlib_z2_specs();
    let p2_s = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let p38_s = spec_bytes(
        HirType::PackedDecimal {
            digits: dc(38),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut dst2 = *b"01";
    let mut st = DecimalEvalStack::new();
    let mut p_pos = [0x09_u8, 0x9C];
    let mut p_pos2 = [0x09_u8, 0x9C];
    let mut p_neg = [0x09_u8, 0x9D];
    let mut p_bad = [0xFF_u8, 0xFF];
    let mut p38 = [
        0_u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0C,
    ];
    st.begin();
    let _ignored = st.push_ascii(b"150");
    for (buf, spec, pol) in [
        (
            &mut p_pos[..],
            p2_s.as_slice(),
            HighOrderPolicy::ModuloTruncate,
        ),
        (
            &mut p_pos2[..],
            p2_s.as_slice(),
            HighOrderPolicy::FlagOverflow,
        ),
        (
            &mut p_bad[..],
            p2_s.as_slice(),
            HighOrderPolicy::ModuloTruncate,
        ),
        (
            &mut dst2[..],
            z2_u.as_slice(),
            HighOrderPolicy::ModuloTruncate,
        ),
        (
            &mut p38[..],
            p38_s.as_slice(),
            HighOrderPolicy::ModuloTruncate,
        ),
    ] {
        let _ignored = st.store_top(
            buf,
            spec,
            RoundingMode::Truncation,
            pol,
            NegZeroPolicy::PackedIntByteCapacity,
        );
    }
    for (lit, buf) in [(b"50".as_slice(), &mut p_pos), (b"-150", &mut p_neg)] {
        st.begin();
        let _ignored = st.push_ascii(lit);
        let _ignored = st.store_top(
            buf,
            &p2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::PackedIntByteCapacity,
        );
    }
    st.begin();
    let _ignored = st.push_ascii(b"-100");
    let _ignored = st.store_top(
        &mut dst2,
        &z2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );
}

/// Exercises `DecimalEvalStack::store_top` float and short-slice target paths on the `rlib`.
#[test]
fn rt_core_rlib_store_top_float_targets_union() {
    let [f32_iso, f64_iso, _, f128_iso, d64_s, d128_s] = rlib_float_specs();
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
    let bad_bin = spec_bytes(
        HirType::BinaryInt {
            byte_width: 0,
            digits: dc(1),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let f128_two = FloatBinary128::from_f64(2.5)
        .unwrap_or(FloatBinary128::ZERO)
        .to_ne_bytes();
    let mut dst2 = [0_u8; 2];
    let mut st = DecimalEvalStack::new();
    st.begin();
    let _ignored = st.push_field(&f128_two, &f128_iso);
    let _ignored = st.store_top(
        &mut dst2,
        &z2_u,
        RoundingMode::Prohibited,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let _ignored = st.store_top(
        &mut dst2,
        &z2_u,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let mut b4 = [0_u8; 4];
    let mut b8 = [0_u8; 8];
    let mut b16 = [0_u8; 16];
    let mut tiny = [0_u8; 1];
    for (buf, spec) in [
        (&mut b4[..], f32_iso.as_slice()),
        (&mut b8[..], f64_iso.as_slice()),
        (&mut b16[..], f128_iso.as_slice()),
    ] {
        let _ignored = st.store_top(
            buf,
            spec,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
    let _ignored = st.store_top(
        &mut b8,
        &d64_s,
        RoundingMode::Prohibited,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let _ignored = st.store_top(
        &mut b16,
        &d128_s,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    for spec in [&f32_iso, &f64_iso, &f128_iso, &d64_s, &d128_s, &bad_bin] {
        let _ignored = st.store_top(
            &mut tiny,
            spec,
            RoundingMode::Prohibited,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
}

/// Exercises `DecimalEvalStack` overflow and `divide_remainder` paths on the `rlib`.
#[test]
fn rt_core_rlib_overflow_and_div_rem_union() {
    let [f32_iso, f64_iso, _, f128_iso, d64_s, d128_s] = rlib_float_specs();
    let [z2_u, _] = rlib_z2_specs();
    let b128_huge = Decimal128Bid::parse_str("1E500", RoundingMode::NearestEven)
        .map_or([0_u8; 16], |(d, _)| d.to_ne_bytes());
    let mut b8 = [0_u8; 8];
    let mut b16 = [0_u8; 16];
    let mut dst2 = [0_u8; 2];
    let mut st = DecimalEvalStack::new();
    let _ignored = st.push_field(&b128_huge, &d128_s);
    for (len, spec, pol) in [
        (4_usize, f32_iso.as_slice(), HighOrderPolicy::ModuloTruncate),
        (4, f32_iso.as_slice(), HighOrderPolicy::FlagOverflow),
        (8, f64_iso.as_slice(), HighOrderPolicy::ModuloTruncate),
        (8, f64_iso.as_slice(), HighOrderPolicy::FlagOverflow),
        (8, d64_s.as_slice(), HighOrderPolicy::ModuloTruncate),
        (8, d64_s.as_slice(), HighOrderPolicy::FlagOverflow),
        (2, z2_u.as_slice(), HighOrderPolicy::FlagOverflow),
    ] {
        let mut tmp = vec![b'0'; len];
        let _ignored = st.store_top(
            &mut tmp,
            spec,
            RoundingMode::NearestEven,
            pol,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
    let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
    st.begin();
    let _ignored = st.push_field(&inf128.to_ne_bytes(), &f128_iso);
    let _ignored = st.store_top(
        &mut b16,
        &f128_iso,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let _ignored = st.store_top(
        &mut b16,
        &f128_iso,
        RoundingMode::NearestEven,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let _ignored = st.store_top(
        &mut dst2,
        &z2_u,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    st.begin();
    let _ignored = st.push_field(&f64::INFINITY.to_ne_bytes(), &f64_iso);
    let _ignored = st.store_top(
        &mut dst2,
        &z2_u,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    st.begin();
    let _ignored = st.push_field(&[0xFF; 16], &d128_s);
    let _ignored = st.store_top(
        &mut b8,
        &d64_s,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    for lit in [b"50".as_slice(), b"1.5", b"200"] {
        st.begin();
        let _ignored = st.push_ascii(lit);
        let _ignored = st.store_top(
            &mut dst2,
            &z2_u,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
    st.begin();
    let _ignored = st.push_ascii(b"10");
    let _ignored = st.push_field(&[0xFF; 16], &d128_s);
    let _ignored = st.divide_remainder(
        (b"00", &z2_u, RoundingMode::Truncation),
        (b"00", &z2_u),
        HighOrderPolicy::FlagOverflow,
    );
    st.begin();
    let _ignored = st.push_field(&[0xFF; 16], &d128_s);
    let _ignored = st.push_ascii(b"2");
    let _ignored = st.divide_remainder(
        (b"00", &z2_u, RoundingMode::Truncation),
        (b"00", &z2_u),
        HighOrderPolicy::FlagOverflow,
    );
}

/// Exercises `DecimalEvalStack` comparisons, IBM display, and bound helpers on the `rlib`.
#[test]
fn rt_core_rlib_compare_display_and_bounds_union() {
    let [f32_iso, f64_iso, f64_gnu, f128_iso, _, _] = rlib_float_specs();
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
    let f128_two = FloatBinary128::from_f64(2.5)
        .unwrap_or(FloatBinary128::ZERO)
        .to_ne_bytes();
    let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
    let mut st = DecimalEvalStack::new();
    for (lv, rv, op) in [
        (0.0_f64, -0.0_f64, RelCmpOp::Eq),
        (1.0_f64, 1.000_000_05_f64, RelCmpOp::Eq),
        (1.0_f64, 2.0_f64, RelCmpOp::Lt),
        (0.0_f64, 1.0_f64, RelCmpOp::Lt),
        (1.0_f64, 0.0_f64, RelCmpOp::Gt),
    ] {
        st.begin();
        let _ignored = st.push_field(&lv.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_field(&rv.to_ne_bytes(), &f64_gnu);
        let _ignored = st.compare_top_two(op);
    }
    st.begin();
    let _ignored = st.push_field(b"  ", &z2_u);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.compare_top_two(RelCmpOp::Lt);
    st.begin();
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.push_field(b"  ", &z2_u);
    let _ignored = st.compare_top_two(RelCmpOp::Gt);
    st.begin();
    let _ignored = st.push_field(b"  ", &z2_u);
    let _ignored = st.push_field(b"05", &z2_u);
    let _ignored = st.compare_top_two(RelCmpOp::Lt);
    st.begin();
    let _ignored = st.push_field(b"05", &z2_u);
    let _ignored = st.push_field(b"  ", &z2_u);
    let _ignored = st.compare_top_two(RelCmpOp::Gt);
    st.begin();
    let _ignored = st.push_ascii(b"1E1");
    let _ignored = st.push_ascii(b"10");
    let _ignored = st.compare_top_two(RelCmpOp::Eq);

    let mut disp = DisplayStagingBuffer::new();
    let _ignored = disp.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
    let _ignored = disp.push_field(&(-0.0_f32).to_ne_bytes(), &f32_iso);
    let _ignored = disp.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
    let _ignored = disp.push_field(&(-0.01_f64).to_ne_bytes(), &f64_iso);
    let _ignored = disp.push_field(&f128_two, &f128_iso);
    must(disp.push_field(&[0; 2], &f32_iso).is_err());
    must(disp.push_field(&[0; 2], &f64_iso).is_err());
    must(disp.push_field(&[0; 2], &f128_iso).is_err());
    must(
        disp.push_field(&f32::INFINITY.to_ne_bytes(), &f32_iso)
            .is_err(),
    );
    must(disp.push_field(&inf128.to_ne_bytes(), &f128_iso).is_err());

    let mut sink = Vec::new();
    let _ignored = evaluate_subscript_bound(
        9,
        5,
        RuntimeBoundFailureMode::RecordOnly,
        "t.cob:1\tTBL\todo",
        &mut sink,
    );
    for (off, arg) in [
        (0_i64, RefModLengthArg::Omitted),
        (1, RefModLengthArg::Explicit(4)),
        (1, RefModLengthArg::Explicit(5)),
        (2, RefModLengthArg::Explicit(4)),
        (2, RefModLengthArg::Explicit(5)),
        (1, RefModLengthArg::ExplicitZeroAllowed(0)),
        (1, RefModLengthArg::ExplicitZeroAllowed(-1)),
        (2, RefModLengthArg::ExplicitZeroAllowed(5)),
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

/// Exercises `m10_staging` and backward `m17_unicode_ops` clause evaluation on the `rlib`.
#[test]
fn rt_core_rlib_m10_staging_and_unicode_backward_clauses_union() {
    let bad_bin = spec_bytes(
        HirType::BinaryInt {
            byte_width: 0,
            digits: dc(1),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut b1 = [0_u8; 1];
    let op = StagedInspectOperand::from_raw(2, b"XY", None);
    must(
        op.as_ref().map(StagedInspectOperand::as_ref).ok()
            == Some(InspectOperand::FigurativeAll(b"XY")),
    );
    let u8_spec = spec_bytes(
        HirType::Utf8 { byte_len: 4 },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut st10 = M10StringInspectStaging::default();
    must(st10.string_set_dst_spec(Some(&[0xFF])).is_err());
    must(st10.unstring_begin(b"ab", Some(&u8_spec), 1).is_ok());
    must(st10.unstring_step_into(&mut b1, &bad_bin, None).is_err());
    st10.inspect_begin(1);
    st10.inspect_set_direction(InspectDirection::Backward);
    st10.inspect_set_operand(
        InspectRegSlot::PatternOrFrom,
        StagedInspectOperand::Bytes(b"ab".to_vec()),
    );
    st10.inspect_push_tally_from_regs(0, InspectMatchKind::All);
    let mut u_t = *b"abab";
    let _ignored = st10.inspect_exec_tally_replace(&mut u_t, Some(&u8_spec));
    st10.inspect_set_direction(InspectDirection::Backward);
    st10.inspect_set_window(
        InspectWindowEdge::After,
        StagedInspectOperand::Bytes(b"b".to_vec()),
    );
    st10.inspect_set_operand(
        InspectRegSlot::PatternOrFrom,
        StagedInspectOperand::Bytes(b"a".to_vec()),
    );
    st10.inspect_set_operand(
        InspectRegSlot::ByOrTo,
        StagedInspectOperand::Bytes(b"A".to_vec()),
    );
    let _ignored = st10.inspect_exec_converting_from_regs(&mut u_t, Some(&u8_spec));

    let u8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 8 });
    must(CharUnitMode::from_desc(Some(&u8_desc)) == CharUnitMode::Utf8Scalars);
    let mut ubuf = *b"ABABXABYAB";
    let mut d2 = [0_i64; 2];
    execute_unicode_inspect_tally_replace_with_direction(
        &mut ubuf,
        CharUnitMode::Utf8Scalars,
        &[
            tally_b(0, InspectMatchKind::Leading, b"AB", (None, None)),
            tally_b(1, InspectMatchKind::Trailing, b"AB", (None, None)),
            tally_b(
                5,
                InspectMatchKind::Characters,
                b"",
                (Some(b"Y"), Some(b"X")),
            ),
            tally_b(1, InspectMatchKind::All, b"A", (Some(b"NOPE"), None)),
            tally_b(1, InspectMatchKind::All, b"A", (None, Some(b""))),
            tally_b(1, InspectMatchKind::All, b"A", (None, Some(b"Z"))),
        ],
        &[
            repl_b(
                InspectMatchKind::Leading,
                b"AB",
                StagedInspectOperand::FigurativeAll(b"!".to_vec()),
                (Some(b"Y"), Some(b"X")),
            ),
            repl_b(
                InspectMatchKind::Characters,
                b"Q",
                StagedInspectOperand::FigurativeAll(Vec::new()),
                (Some(b"X"), Some(b"Y")),
            ),
        ],
        &mut d2,
        InspectDirection::Backward,
    );
}

/// Exercises backward leading/trailing state transitions on `m17_unicode_ops` `rlib`.
#[test]
fn rt_core_rlib_unicode_backward_transitions_union() {
    let mut d2 = [0_i64; 2];
    let mut fwd_lead = *b"ABXY";
    execute_unicode_inspect_tally_replace_with_direction(
        &mut fwd_lead,
        CharUnitMode::Utf8Scalars,
        &[],
        &[
            repl_b(
                InspectMatchKind::All,
                b"AB",
                StagedInspectOperand::Bytes(b"!!".to_vec()),
                (None, Some(b"")),
            ),
            repl_b(
                InspectMatchKind::Leading,
                b"AB",
                StagedInspectOperand::Bytes(b"??".to_vec()),
                (None, Some(b"Y")),
            ),
            repl_b(
                InspectMatchKind::All,
                b"Q",
                StagedInspectOperand::Bytes(b"!".to_vec()),
                (Some(b"Y"), Some(b"X")),
            ),
            repl_b(
                InspectMatchKind::All,
                b"Q",
                StagedInspectOperand::Bytes(b"!".to_vec()),
                (None, Some(b"Z")),
            ),
        ],
        &mut d2,
        InspectDirection::Forward,
    );
    let mut lead_all = *b"ABAB";
    execute_unicode_inspect_tally_replace_with_direction(
        &mut lead_all,
        CharUnitMode::Utf8Scalars,
        &[tally_b(0, InspectMatchKind::Leading, b"AB", (None, None))],
        &[repl_b(
            InspectMatchKind::Trailing,
            b"",
            StagedInspectOperand::Bytes(b"Z".to_vec()),
            (None, None),
        )],
        &mut d2[..1],
        InspectDirection::Backward,
    );
    for mut b_in in [*b"XYZAB", *b"ABABC"] {
        execute_unicode_inspect_tally_replace_with_direction(
            &mut b_in,
            CharUnitMode::Utf8Scalars,
            &[
                tally_b(0, InspectMatchKind::All, b"B", (None, None)),
                tally_b(1, InspectMatchKind::Leading, b"AB", (None, None)),
                tally_b(1, InspectMatchKind::Trailing, b"AB", (None, None)),
            ],
            &[],
            &mut d2,
            InspectDirection::Backward,
        );
    }
    let mut skip_np = *b"XYZAB";
    execute_unicode_inspect_tally_replace_with_direction(
        &mut skip_np,
        CharUnitMode::Utf8Scalars,
        &[
            tally_b(0, InspectMatchKind::All, b"AB", (None, None)),
            tally_b(1, InspectMatchKind::Leading, b"AB", (None, None)),
        ],
        &[],
        &mut d2,
        InspectDirection::Backward,
    );
}

/// Exercises forward `m17_unicode_ops`, `CONVERTING`, `step_unicode_unstring`, and `eval_collated_*` on the `rlib`.
#[test]
fn rt_core_rlib_unicode_forward_unstring_and_collated_union() {
    let mut d2 = [0_i64; 2];
    let mut fwd_xba = *b"XBA";
    execute_unicode_inspect_tally_replace_with_direction(
        &mut fwd_xba,
        CharUnitMode::Utf8Scalars,
        &[
            StagedTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::First,
                pattern: StagedInspectOperand::Bytes(Vec::new()),
                after: None,
                before: Some(StagedInspectOperand::Bytes(Vec::new())),
            },
            StagedTallyClause {
                counter_slot: 5,
                kind: InspectMatchKind::Trailing,
                pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
                after: None,
                before: None,
            },
            StagedTallyClause {
                counter_slot: 5,
                kind: InspectMatchKind::All,
                pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
                after: None,
                before: None,
            },
        ],
        &[
            StagedReplaceClause {
                kind: InspectMatchKind::All,
                pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
                by: StagedInspectOperand::Bytes(b"!".to_vec()),
                after: None,
                before: None,
            },
            StagedReplaceClause {
                kind: InspectMatchKind::Trailing,
                pattern: StagedInspectOperand::Bytes(b"BA".to_vec()),
                by: StagedInspectOperand::Bytes(b"??".to_vec()),
                after: None,
                before: None,
            },
            StagedReplaceClause {
                kind: InspectMatchKind::Trailing,
                pattern: StagedInspectOperand::Bytes(b"LONGPAT".to_vec()),
                by: StagedInspectOperand::Bytes(b"!!!!!!!".to_vec()),
                after: None,
                before: None,
            },
        ],
        &mut d2,
        InspectDirection::Forward,
    );
    let mut short_f = *b"X";
    execute_unicode_inspect_tally_replace_with_direction(
        &mut short_f,
        CharUnitMode::Utf8Scalars,
        &[StagedTallyClause {
            counter_slot: 0,
            kind: InspectMatchKind::First,
            pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
            after: None,
            before: None,
        }],
        &[],
        &mut d2,
        InspectDirection::Forward,
    );
    let mut fwd_c = *b"Axy";
    execute_unicode_inspect_converting(
        &mut fwd_c,
        CharUnitMode::Utf8Scalars,
        &StagedInspectOperand::Bytes(b"Ax".to_vec()),
        &StagedInspectOperand::Bytes(b"a".to_vec()),
        (None, None),
    );
    let mut nat_c = [b'A', 0];
    execute_unicode_inspect_converting_with_direction(
        &mut nat_c,
        CharUnitMode::NationalUtf16Le,
        &StagedInspectOperand::Bytes(vec![b'A', 0]),
        &StagedInspectOperand::Bytes(vec![b'Z', 0]),
        (None, None),
        InspectDirection::Backward,
    );
}

/// Exercises `step_unicode_unstring` and `eval_collated_*` on the `rlib`.
#[test]
fn rt_core_rlib_unicode_unstring_and_collated_intrinsics_union() {
    let u2_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 2 });
    let u1_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 1 });
    let bad_desc = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
        byte_width: 0,
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    });
    let mut into_buf = [0_u8; 2];
    let mut delim_buf = [0_u8; 1];
    let mut p = 1_i64;
    let _ignored = step_unicode_unstring(
        &['A', 'B', ',', 'C'],
        &[(UnstringMatchMode::Single, vec![','])],
        &mut p,
        (&mut into_buf, &u2_desc),
        Some((&mut delim_buf, &u1_desc)),
    );
    for (src, delims, use_d) in [
        (&['A'][..], Vec::new(), false),
        (&['A'][..], Vec::new(), true),
        (
            &['A'][..],
            vec![(UnstringMatchMode::Single, vec![','])],
            false,
        ),
        (
            &['A'][..],
            vec![(UnstringMatchMode::Single, vec![','])],
            true,
        ),
        (
            &['A', ','][..],
            vec![(UnstringMatchMode::Single, vec![','])],
            false,
        ),
        (
            &['A', ','][..],
            vec![(UnstringMatchMode::Single, vec![','])],
            true,
        ),
    ] {
        let mut ptr_i = 1_i64;
        if use_d {
            let _ignored = step_unicode_unstring(
                src,
                &delims,
                &mut ptr_i,
                (&mut into_buf, &u2_desc),
                Some((&mut delim_buf, &bad_desc)),
            );
        } else {
            let _ignored =
                step_unicode_unstring(src, &delims, &mut ptr_i, (&mut delim_buf, &bad_desc), None);
        }
    }

    let _ignored = eval_collated_char(0, None);
    let _ignored = eval_collated_char(257, None);
    let _ignored = eval_collated_char(66, None);
    let mut r_arr = [0_u8; 256];
    for (i, slot) in r_arr.iter_mut().enumerate() {
        *slot = if i == usize::from(b'Z') {
            0
        } else if i == usize::from(b'A') {
            1
        } else {
            2
        };
    }
    let _ignored = eval_collated_char(1, Some(&r_arr));
    let _ignored = eval_collated_char(256, Some(&r_arr));
    let _ignored = eval_collated_ord(b"", None);
    let _ignored = eval_collated_ord(b"A", None);
    let _ignored = eval_collated_ord(b"Z", Some(&r_arr));
    let _ignored = compare_alphanumeric_with_ranks(b"A", b"A ", None, b' ');
    let _ignored = compare_alphanumeric_with_ranks(b"AB", b"A", Some(&r_arr), b' ');
    let _ignored = compare_alphanumeric_with_ranks(b"A", b"AB", Some(&r_arr), b' ');
    let _ignored = eval_collated_ord_min(&[], None, b' ');
    let _ignored = eval_collated_ord_max(&[], None, b' ');
    let items: [&[u8]; 3] = [b"A", b"Z", b"A "];
    let _ignored = eval_collated_ord_min(&items, Some(&r_arr), b' ');
    let _ignored = eval_collated_ord_min(&items, None, b' ');
    let _ignored = eval_collated_ord_min(&[b"Z", b"A"], None, b' ');
    let _ignored = eval_collated_ord_max(&items, None, b' ');
    let _ignored = eval_collated_ord_max(&items, Some(&r_arr), b' ');
    let _ignored = eval_collated_ord_max(&[b"Z", b"A"], Some(&r_arr), b' ');
    let _ignored = eval_collated_ord_max(&[b"Z", b"A"], None, b' ');
}

/// Verifies cross-endian (`TargetEndianness::Big` vs `TargetEndianness::Little`) 4-byte/8-byte `Index`,
/// `COMP-5` (`BinaryEndianness::Native`), `FloatBinary`, and `FloatDecimal` compile-time initialization.
#[test]
fn storage_init_cross_target_big_and_little_endian_scalars() {
    let mut interner = SymbolInterner::new();
    let sym_num = interner.intern("305419896").unwrap_or(SymbolId::new(0));
    let sym_flt = interner.intern("1.5E0").unwrap_or(SymbolId::new(0));
    let mut idx4 = [0_u8; 4];
    let mut idx8 = [0_u8; 8];
    super::super::encode_target_index_bytes(7, &mut idx4, coblang_common::TargetEndianness::Big);
    must(idx4 == [0, 0, 0, 7]);
    super::super::encode_target_index_bytes(7, &mut idx4, coblang_common::TargetEndianness::Little);
    must(idx4 == [7, 0, 0, 0]);
    super::super::encode_target_index_bytes(7, &mut idx8, coblang_common::TargetEndianness::Big);
    must(idx8 == [0, 0, 0, 0, 0, 0, 0, 7]);
    super::super::encode_target_index_bytes(7, &mut idx8, coblang_common::TargetEndianness::Little);
    must(idx8 == [7, 0, 0, 0, 0, 0, 0, 0]);

    let comp5_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: dc(9),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let f64_ty = HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    };
    let d64_ty = HirType::FloatDecimal {
        width: FloatDecimalWidth::Decimal64,
    };
    for target_end in [
        coblang_common::TargetEndianness::Big,
        coblang_common::TargetEndianness::Little,
    ] {
        let fmt = HirProgramFormatting {
            target_endianness: target_end,
            ..iso_fmt()
        };
        let c5_desc = make_runtime_field_spec(comp5_ty.clone(), fmt).desc;
        let f64_desc = make_runtime_field_spec(f64_ty.clone(), fmt).desc;
        let d64_desc = make_runtime_field_spec(d64_ty.clone(), fmt).desc;
        let idx_desc = make_runtime_field_spec(HirType::Index, fmt).desc;
        let mut b4 = [0_u8; 4];
        let mut b8 = [0_u8; 8];
        super::super::encode_default_category_bytes_for_endian(&mut b4, &c5_desc, target_end);
        super::super::encode_default_category_bytes_for_endian(&mut b8, &idx_desc, target_end);
        let dec_cv = HirConstValue::Decimal {
            text: sym_num,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Positive,
        };
        must(
            super::super::encode_const_into_slice_for_endian(
                &dec_cv, &mut b4, &c5_desc, target_end, &interner,
            )
            .is_ok(),
        );
        if target_end.is_big_endian() {
            must(b4 == 0x1234_5678_i32.to_be_bytes());
        } else {
            must(b4 == 0x1234_5678_i32.to_le_bytes());
        }
        must(
            super::super::encode_const_into_slice_for_endian(
                &dec_cv, &mut b8, &idx_desc, target_end, &interner,
            )
            .is_ok(),
        );
        must(
            super::super::encode_const_into_slice_for_endian(
                &dec_cv, &mut b8, &f64_desc, target_end, &interner,
            )
            .is_ok(),
        );
        must(
            super::super::encode_const_into_slice_for_endian(
                &HirConstValue::Float(sym_flt),
                &mut b8,
                &d64_desc,
                target_end,
                &interner,
            )
            .is_ok(),
        );
        must(
            super::super::encode_const_into_slice_for_endian(
                &HirConstValue::Float(sym_flt),
                &mut b4,
                &c5_desc,
                target_end,
                &interner,
            )
            .is_ok(),
        );
    }
}
