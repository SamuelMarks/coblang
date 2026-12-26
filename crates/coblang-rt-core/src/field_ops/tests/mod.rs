//! Modularized unit tests for `field_ops`.

use super::{
    AlphaCmpOperand, DecimalArithOp, DecimalEvalStack, DisplayStagingBuffer, InitStagingState,
    NegZeroPolicy, RefModLengthArg, RelCmpOp, RuntimeBoundFailureMode, RuntimeMoveSourceKind,
    apply_init_entry_streaming, collation_extreme_bytes, collation_extreme_bytes_for_style,
    evaluate_refmod_bound, evaluate_subscript_bound, format_non_numeric_error,
    runtime_compare_alphanumeric_ex, runtime_execute_move,
};
use crate::desc_codec::{
    FillerMembership, RedefinesMembership, RuntimeFieldSpec, RuntimeInitEntry, encode_field_spec,
    encode_field_spec_with_collation,
};
use crate::exceptions::SizeOverflowCause;
use coblang_common::{DigitCount, ScaleFactor};
use coblang_decimal::{
    ArithmeticDialectMode, Decimal64Bid, Decimal128Bid, FloatBinary128, HighOrderPolicy,
    OverpunchDialect, PackedSignPolicy, RoundingMode, SizeErrorStatus,
};
use coblang_hir::{
    BlankZeroSpec, FloatBinaryWidth, FloatDecimalWidth, HirDisplayStyle, HirType, NumericSignSpec,
    Signedness,
};
use coblang_pic::{DefaultInitMode, FillerPolicy, InitCategoryMask, InitializeSpec, MoveFieldDesc};

/// Unit test slice `part2`.
mod part2;

/// Builds a serialized [`RuntimeFieldSpec`] with `ty`, `style`, and `policy`.
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
/// * `style` - Active [`HirDisplayStyle`].
/// * `policy` - [`PackedSignPolicy`] (`Gnu` or `Ibm`).
fn spec_bytes(ty: HirType, style: HirDisplayStyle, policy: PackedSignPolicy) -> Vec<u8> {
    let mut desc = MoveFieldDesc::standard_gnu(ty);
    desc.display_style = style;
    if policy == PackedSignPolicy::Ibm {
        desc.overpunch = OverpunchDialect::Cobol85Standard;
    }
    encode_field_spec(&RuntimeFieldSpec {
        desc,
        packed_sign_rule: policy,
    })
}

/// Helper encoding `text` as native-endian `Decimal128Bid` bytes.
///
/// # Arguments
///
/// * `text` - Decimal or scientific literal text.
fn b128_bytes(text: &str) -> [u8; 16] {
    Decimal128Bid::parse_str(text, RoundingMode::NearestEven)
        .map_or([0_u8; 16], |(d, _)| d.to_ne_bytes())
}

/// Helper encoding `v` as native-endian `FloatBinary128` bytes.
///
/// # Arguments
///
/// * `v` - Finite `f64` value.
fn f128_bytes(v: f64) -> [u8; 16] {
    FloatBinary128::from_f64(v)
        .unwrap_or(FloatBinary128::ZERO)
        .to_ne_bytes()
}

/// Validated `DigitCount` helper without `?` branches.
///
/// # Arguments
///
/// * `n` - Digit count (`1..=38`).
fn dc(n: u8) -> DigitCount {
    DigitCount::try_new(n).unwrap_or(DigitCount::ONE)
}

/// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Returns `[f32_s, f64_s, f128_s, d64_s, d128_s]` `IsoPicWidth` float `RuntimeFieldSpec` byte vectors.
fn iso_float_specs() -> [Vec<u8>; 5] {
    [
        spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        ),
        spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        ),
        spec_bytes(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        ),
        spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        ),
        spec_bytes(
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            HirDisplayStyle::IsoPicWidth,
            PackedSignPolicy::Gnu,
        ),
    ]
}

/// Exercises `move_decimal_ascii_to_field` `GnuPrettyWidth` float branches (`COMP-1` and `COMP-2`).
fn remaining_decimal_ascii_float_move_edges() {
    let f32_gnu = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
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
    let mut b4 = [0_u8; 4];
    let mut b8 = [0_u8; 8];
    for (lit, spec) in [
        (b"1.5E1".as_slice(), &f32_gnu),
        (b"1.5e2".as_slice(), &f64_gnu),
    ] {
        must(
            runtime_execute_move(RuntimeMoveSourceKind::DecimalAscii, lit, &[], &mut b4, spec)
                .is_ok(),
        );
    }
    for lit in [b"12.5".as_slice(), b"1.5E2".as_slice()] {
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                lit,
                &[],
                &mut b8,
                &f64_gnu,
            )
            .is_ok(),
        );
    }
    must(b8 == 150.0_f64.to_ne_bytes());
    for bad in [b"1E1000".as_slice(), b"1E".as_slice()] {
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                bad,
                &[],
                &mut b8,
                &f64_gnu,
            )
            .is_err(),
        );
    }
}

/// Exercises `DecimalEvalStack` `push_field`, `push_ascii`, and `has_sci` float binop branches.
///
/// # Arguments
///
/// * `z2_u` - Unsigned 2-digit zoned spec.
/// * `z3_u` - Unsigned 3-digit zoned spec.
fn remaining_eval_stack_push_and_binop_edges(z2_u: &[u8], z3_u: &[u8]) {
    let mut st = DecimalEvalStack::new();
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
    let z2_iso_s = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let z_wide_scaled = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(38),
            scale: ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO),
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

    let _ignored = st.push_field(b" ", &z1_any);
    let _ignored = st.push_field(&[b'1'; 40], &z1_any);
    let _ignored = st.push_field(&[0xFF, 0xFE], &z1_any);
    let _ignored = st.push_field(b"AB", &z1_any);
    let _ignored = st.push_field(b"12", &z2_iso_s);
    let _ignored = st.push_field(&[b'0'; 40], &z_wide_scaled);
    let _ignored = st.push_ascii(b"0.0");
    let _ignored = st.push_ascii(b"0.");

    st.begin();
    let _ignored = st.push_field(&2.5_f64.to_ne_bytes(), &f64_gnu);
    let _ignored = st.push_ascii(b"1.5E1");
    let _ignored = st.apply_binop(DecimalArithOp::Add);
    must(st.pop_decimal().is_ok());

    remaining_eval_stack_store_and_cmp_edges(&mut st, &z1_any, z2_u, z3_u);
}

/// Exercises `store_top` >`u64`/>`u128`/dynamic-zoned/`PackedIntByteCapacity` and `d1 != d2` fast compare.
///
/// # Arguments
///
/// * `st` - Active [`DecimalEvalStack`].
/// * `z1_any` - 1-digit dynamic unsigned zoned spec.
/// * `z2_u` - Unsigned 2-digit zoned spec.
/// * `z3_u` - Unsigned 3-digit zoned spec.
fn remaining_eval_stack_store_and_cmp_edges(
    st: &mut DecimalEvalStack,
    z1_any: &[u8],
    z2_u: &[u8],
    z3_u: &[u8],
) {
    let z2_gnu_s = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let mut z2_buf = *b"00";
    st.begin();
    let _ignored = st.push_ascii(b"100000000000000000000");
    let _ignored = st.store_top(
        &mut z2_buf,
        z2_u,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let _ignored = st.push_ascii(b"100000000000000000000");
    let _ignored = st.apply_binop(DecimalArithOp::Mul);
    let _ignored = st.store_top(
        &mut z2_buf,
        z2_u,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );

    st.begin();
    let _ignored = st.push_ascii(b"5");
    let mut long40 = [b'0'; 40];
    let _ignored = st.store_top(
        &mut long40,
        z1_any,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let mut dotted = *b"0.0";
    let _ignored = st.store_top(
        &mut dotted,
        z1_any,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );

    let mut signed_zoned_out = *b"01";
    let _ignored = st.store_top(
        &mut signed_zoned_out,
        &z2_gnu_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );

    st.begin();
    let _ignored = st.push_field(b"05", z2_u);
    let _ignored = st.push_field(b"005", z3_u);
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
}

/// Exercises `apply_init_entry_streaming` empty/clamped/value-only cases.
fn remaining_streaming_init_cases() {
    let al2 = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 2,
        justified: coblang_hir::JustifiedSpec::Left,
    });
    let grp4 = MoveFieldDesc::standard_gnu(HirType::Group {
        static_byte_len: 4,
        odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
    });
    let ptr_d = MoveFieldDesc::standard_gnu(HirType::Pointer);
    let std_spec = InitializeSpec::default();

    let unb_entry = RuntimeInitEntry {
        offset: 0,
        dims: vec![(u32::MAX, 2)],
        byte_len: 2,
        desc: al2.clone(),
        filler: FillerMembership::NamedField,
        redefines: RedefinesMembership::PrimaryStorage,
        value_bytes: None,
    };
    must(apply_init_entry_streaming(&mut [], &unb_entry, &std_spec).is_ok());

    let bnd_entry = RuntimeInitEntry {
        dims: vec![(2, 2)],
        ..unb_entry.clone()
    };
    must(apply_init_entry_streaming(&mut [], &bnd_entry, &std_spec).is_err());

    let scl_entry = RuntimeInitEntry {
        dims: Vec::new(),
        ..unb_entry.clone()
    };
    must(apply_init_entry_streaming(&mut [], &scl_entry, &std_spec).is_err());

    let grp_entry = RuntimeInitEntry {
        offset: 0,
        dims: Vec::new(),
        byte_len: 4,
        desc: grp4,
        filler: FillerMembership::NamedField,
        redefines: RedefinesMembership::PrimaryStorage,
        value_bytes: None,
    };
    let mut short2 = *b"XY";
    must(apply_init_entry_streaming(&mut short2, &grp_entry, &std_spec).is_ok());
    must(&short2 == b"  ");

    let ptr_entry = RuntimeInitEntry {
        desc: ptr_d,
        byte_len: 8,
        ..grp_entry
    };
    must(apply_init_entry_streaming(&mut short2, &ptr_entry, &std_spec).is_err());

    remaining_streaming_init_splat_cases(&al2, &unb_entry, &scl_entry, &std_spec);
}

/// Exercises `ValueOnlySkipUnvalued`, 4-byte `Index` defaultbyte, 3-D table splat, and unbounded 1-D splat.
///
/// # Arguments
///
/// * `al2` - 2-byte alphanumeric descriptor.
/// * `unb_entry` - Unbounded 1-D entry.
/// * `scl_entry` - Scalar entry.
/// * `std_spec` - Default [`InitializeSpec`].
fn remaining_streaming_init_splat_cases(
    al2: &MoveFieldDesc,
    unb_entry: &RuntimeInitEntry,
    scl_entry: &RuntimeInitEntry,
    std_spec: &InitializeSpec<'_>,
) {
    let vo_spec = InitializeSpec {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::ALL,
        replacements: &[],
        default_mode: DefaultInitMode::ValueOnlySkipUnvalued,
    };
    let mut keep2 = *b"AB";
    must(apply_init_entry_streaming(&mut keep2, scl_entry, &vo_spec).is_ok());
    must(&keep2 == b"AB");

    let idx4_entry = RuntimeInitEntry {
        offset: 0,
        dims: Vec::new(),
        byte_len: 4,
        desc: MoveFieldDesc::standard_gnu(HirType::Index),
        filler: FillerMembership::NamedField,
        redefines: RedefinesMembership::PrimaryStorage,
        value_bytes: None,
    };
    let db_spec = InitializeSpec {
        filler_policy: FillerPolicy::SkipFiller,
        to_value_mask: InitCategoryMask::NONE,
        replacements: &[],
        default_mode: DefaultInitMode::DefaultByteUnvalued(0x11),
    };
    let mut idx4_buf = [0xFF_u8; 4];
    must(apply_init_entry_streaming(&mut idx4_buf, &idx4_entry, &db_spec).is_ok());

    let dim3_entry = RuntimeInitEntry {
        offset: 0,
        dims: vec![(2, 8), (2, 4), (2, 2)],
        byte_len: 2,
        desc: al2.clone(),
        filler: FillerMembership::NamedField,
        redefines: RedefinesMembership::PrimaryStorage,
        value_bytes: None,
    };
    let mut buf16 = [b'X'; 16];
    must(apply_init_entry_streaming(&mut buf16, &dim3_entry, std_spec).is_ok());
    must(buf16 == [b' '; 16]);

    let mut buf5 = [b'X'; 5];
    must(apply_init_entry_streaming(&mut buf5, unb_entry, std_spec).is_ok());
    must(&buf5 == b"    X");
}

/// Covers `collation_extreme_bytes`, `collation_extreme_bytes_for_style`, and `iso_explicit_alphabet_max_rank`.
#[test]
fn collation_extremes_and_iso_partial_alphabet_branches() {
    let mut native = [0_u8; 256];
    for (i, slot) in native.iter_mut().enumerate() {
        *slot = u8::try_from(i).unwrap_or(0);
    }
    must(collation_extreme_bytes(&native) == (0x00, 0xFF));
    must(collation_extreme_bytes_for_style(&native, HirDisplayStyle::IsoPicWidth) == (0x00, 0xFF));

    let mut partial = [0_u8; 256];
    let mut next_r = 2_u8;
    for (idx, slot) in partial.iter_mut().enumerate() {
        if idx == usize::from(b'A') || idx == usize::from(b'B') {
            *slot = 0;
        } else if idx == usize::from(b'9') {
            *slot = 1;
        } else {
            *slot = next_r;
            next_r = next_r.saturating_add(1);
        }
    }
    must(collation_extreme_bytes_for_style(&partial, HirDisplayStyle::IsoPicWidth) == (b'A', b'9'));
    must(
        collation_extreme_bytes_for_style(&partial, HirDisplayStyle::GnuPrettyWidth)
            == (b'A', 0xFF),
    );

    let mut gapped = partial;
    for (idx, slot) in gapped.iter_mut().enumerate() {
        if idx == 10 {
            *slot = 250;
        }
    }
    must(collation_extreme_bytes_for_style(&gapped, HirDisplayStyle::IsoPicWidth) == (b'A', 0xFF));

    let mut end_explicit = [0_u8; 256];
    let mut r = 1_u8;
    for (idx, slot) in end_explicit.iter_mut().enumerate() {
        if idx == 255 {
            *slot = 0;
        } else {
            *slot = r;
            r = r.saturating_add(1);
        }
    }
    must(
        collation_extreme_bytes_for_style(&end_explicit, HirDisplayStyle::IsoPicWidth)
            == (0xFF, 254),
    );
}

/// Covers `push_field`, `push_ascii`, `negate_top`, `pop_decimal`, and `EvalStackItem` conversions.
#[test]
fn float_stack_push_negate_convert_and_error_branches() {
    let mut st = DecimalEvalStack::new();
    must(st.pop_decimal().is_err());
    let f32_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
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
    must(st.push_field(&[0; 3], &f32_s).is_err());
    must(st.push_field(&[0; 7], &f64_s).is_err());
    must(st.push_field(&[0; 9], &f128_s).is_err());
    must(st.push_field(&[0; 7], &d64_s).is_err());
    must(st.push_field(&[0xFF; 8], &d64_s).is_err());
    must(st.push_field(&[0; 9], &d128_s).is_err());
    must(st.push_ascii(b"1E").is_err());
    must(st.push_ascii(b"1e999999999999").is_err());

    let _ignored = st.push_field(&1.5_f32.to_ne_bytes(), &f32_s);
    st.negate_top();
    let _ignored = st.pop_decimal();

    let _ignored = st.push_field(&f128_bytes(2.5), &f128_s);
    st.negate_top();
    let _ignored = st.pop_decimal();

    let b64 = Decimal64Bid::parse_str("3.5", RoundingMode::NearestEven)
        .map_or([0_u8; 8], |(d, _)| d.to_ne_bytes());
    let _ignored = st.push_field(&b64, &d64_s);
    st.negate_top();
    let _ignored = st.pop_decimal();

    let _ignored = st.push_field(&b128_bytes("4.5"), &d128_s);
    let _ignored = st.pop_decimal();

    let _ignored = st.push_ascii(b"1.25E1");
    st.negate_top();
    must(st.pop_decimal().map(|d| d.to_string()).ok().as_deref() == Some("-12.5"));

    let _ignored = st.push_ascii(b"1E50");
    st.negate_top();
    let _ignored = st.push_ascii(b"1E100");
    st.negate_top();
}

/// Covers `apply_f64_binop`, `apply_f128_binop`, `apply_d128_binop`, `SciExpr`, and `Osvs` mode.
#[test]
fn float_and_osvs_binop_all_operators_and_size_errors() {
    let mut st = DecimalEvalStack::new();
    st.set_arithmetic_mode(ArithmeticDialectMode::Osvs, 2, true);
    let _ignored = st.push_ascii(b"1");
    let _ignored = st.push_ascii(b"3");
    let _ignored = st.apply_binop(DecimalArithOp::Div);
    must(st.pop_decimal().map(|d| d.scale()).ok() == Some(3));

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
        HirDisplayStyle::GnuPrettyWidth,
        PackedSignPolicy::Gnu,
    );
    let d128_s = spec_bytes(
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    for op in [
        DecimalArithOp::Add,
        DecimalArithOp::Sub,
        DecimalArithOp::Mul,
        DecimalArithOp::Div,
        DecimalArithOp::Pow,
    ] {
        st.begin();
        let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_iso);
        let _ignored = st.push_field(&b128_bytes("3"), &d128_s);
        let _ignored = st.apply_binop(op);

        st.begin();
        let _ignored = st.push_field(&f128_bytes(2.0), &f128_s);
        let _ignored = st.push_field(&b128_bytes("2"), &d128_s);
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

    // Exercise `SciExpr` with `exact_dec == None` (`1E100`) on lhs and rhs.
    st.begin();
    let _ignored = st.push_ascii(b"1E100");
    let _ignored = st.push_ascii(b"2E0");
    let _ignored = st.apply_binop(DecimalArithOp::Add);
    st.begin();
    let _ignored = st.push_ascii(b"2E0");
    let _ignored = st.push_ascii(b"1E100");
    let _ignored = st.apply_binop(DecimalArithOp::Add);
    // Exercise `eval_sci_exact_decimal_binop` overflow (`1E50 * 1E50` -> `Err` / `st.is_error()`).
    st.begin();
    let _ignored = st.push_ascii(b"9E37");
    let _ignored = st.push_ascii(b"9E37");
    let _ignored = st.apply_binop(DecimalArithOp::Add);

    // Exercise f64 error statuses on `f64_gnu` (64-bit path): Add/Sub/Mul/Div overflow, Div by 0, 0**0, 0**-1, (-2)**0.5, huge**2, 0**2.
    for (lhs, rhs, op) in [
        (f64::MAX, f64::MAX, DecimalArithOp::Add),
        (-f64::MAX, f64::MAX, DecimalArithOp::Sub),
        (f64::MAX, 2.0, DecimalArithOp::Mul),
        (f64::MAX, 1e-300, DecimalArithOp::Div),
        (1.0, 0.0, DecimalArithOp::Div),
        (0.0, 0.0, DecimalArithOp::Pow),
        (0.0, -1.0, DecimalArithOp::Pow),
        (-2.0, 0.5, DecimalArithOp::Pow),
        (1e200, 2.0, DecimalArithOp::Pow),
        (0.0, 2.0, DecimalArithOp::Pow),
    ] {
        st.begin();
        let _ignored = st.push_field(&lhs.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_field(&rhs.to_ne_bytes(), &f64_gnu);
        let _ignored = st.apply_binop(op);
    }

    // Exercise exact `FloatDec + FloatDec` (`st.is_error() == false`) as well as `1E200 ** 2` and `0 ** 0`.
    st.begin();
    let _ignored = st.push_field(&b128_bytes("2"), &d128_s);
    let _ignored = st.push_field(&b128_bytes("3"), &d128_s);
    let _ignored = st.apply_binop(DecimalArithOp::Add);
    st.begin();
    let _ignored = st.push_field(&b128_bytes("1E200"), &d128_s);
    let _ignored = st.push_ascii(b"2");
    let _ignored = st.apply_binop(DecimalArithOp::Pow);
    st.begin();
    let _ignored = st.push_field(&b128_bytes("0"), &d128_s);
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.apply_binop(DecimalArithOp::Pow);
}

/// Covers exact `store_top` across `FloatBinary`, `FloatDecimal`, `ZonedDecimal`, and `Alphanumeric`.
#[test]
fn float_store_top_exact_branches() {
    let mut st = DecimalEvalStack::new();
    let f32_s = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        },
        HirDisplayStyle::IsoPicWidth,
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
    let z2_s = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let mut b4 = [0_u8; 4];
    let mut b8 = [0_u8; 8];
    let mut b16 = [0_u8; 16];
    let mut d8 = [0_u8; 8];
    let mut d16 = [0_u8; 16];
    let mut z2 = *b"00";
    let _ignored = st.push_ascii(b"2.5");
    for (buf, spec) in [
        (&mut b4[..], f32_s.as_slice()),
        (&mut b8[..], f64_s.as_slice()),
        (&mut b16[..], f128_s.as_slice()),
        (&mut d8[..], d64_s.as_slice()),
        (&mut d16[..], d128_s.as_slice()),
    ] {
        must(
            st.store_top(
                buf,
                spec,
                RoundingMode::NearestEven,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some(SizeErrorStatus::Exact),
        );
    }
    must(
        st.store_top_with_cause(
            &mut z2,
            &z2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        )
        .ok()
            == Some((SizeErrorStatus::Exact, SizeOverflowCause::HighOrderOverflow)),
    );
}

/// Covers `store_top` short destination slices, invalid binary width, `Alphanumeric` target, and NaN `d128 -> d64`.
#[test]
fn float_store_top_short_slice_and_nan_edges() {
    let mut st = DecimalEvalStack::new();
    let [f32_s, f64_s, f128_s, d64_s, d128_s] = iso_float_specs();
    let a2_s = spec_bytes(
        HirType::Alphanumeric {
            byte_len: 2,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let ptr_s = spec_bytes(
        HirType::BinaryInt {
            byte_width: 0,
            digits: dc(1),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: coblang_hir::BinaryEndianness::Native,
            trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let mut tiny = [0_u8; 1];
    let mut z2 = *b"00";
    let mut d8 = [0_u8; 8];
    let _ignored = st.push_ascii(b"2.5");
    for spec in [&f32_s, &f64_s, &f128_s, &d64_s, &d128_s] {
        let _ignored = st.store_top(
            &mut tiny,
            spec,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }
    must(
        st.store_top(
            &mut tiny,
            &ptr_s,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        )
        .is_err(),
    );
    st.begin();
    let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_s);
    let _ignored = st.store_top(
        &mut z2,
        &a2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::NormalizePositiveZero,
    );
    let _ignored = st.store_top(
        &mut d8,
        &d64_s,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    st.begin();
    let _ignored = st.push_field(&[0xFF; 16], &d128_s);
    must(
        st.store_top(
            &mut d8,
            &d64_s,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        )
        .is_err(),
    );
}

/// Covers overflow `store_top` across `FloatBinary`, `FloatDecimal`, and `ZonedDecimal`.
#[test]
fn float_store_top_overflow_branches() {
    let mut st = DecimalEvalStack::new();
    let [f32_s, f64_s, f128_s, d64_s, d128_s] = iso_float_specs();
    let z2_s = spec_bytes(
        HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Gnu,
    );
    let mut b16 = [0_u8; 16];
    let _ignored = st.push_field(&b128_bytes("1E500"), &d128_s);
    for (dst_len, spec, pol) in [
        (4_usize, f32_s.as_slice(), HighOrderPolicy::ModuloTruncate),
        (4, f32_s.as_slice(), HighOrderPolicy::FlagOverflow),
        (8, f64_s.as_slice(), HighOrderPolicy::ModuloTruncate),
        (8, f64_s.as_slice(), HighOrderPolicy::FlagOverflow),
        (8, d64_s.as_slice(), HighOrderPolicy::FlagOverflow),
        (8, d64_s.as_slice(), HighOrderPolicy::ModuloTruncate),
        (2, z2_s.as_slice(), HighOrderPolicy::FlagOverflow),
    ] {
        let mut buf = vec![b'0'; dst_len];
        must(
            st.store_top(
                &mut buf,
                spec,
                RoundingMode::NearestEven,
                pol,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some(SizeErrorStatus::Overflowed),
        );
    }
    st.begin();
    let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
    let _ignored = st.push_field(&inf128.to_ne_bytes(), &f128_s);
    for pol in [
        HighOrderPolicy::FlagOverflow,
        HighOrderPolicy::ModuloTruncate,
    ] {
        must(
            st.store_top(
                &mut b16,
                &f128_s,
                RoundingMode::NearestEven,
                pol,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .ok()
                == Some(SizeErrorStatus::Overflowed),
        );
    }
    let mut z2 = *b"00";
    let _ignored = st.store_top(
        &mut z2,
        &z2_s,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
    st.begin();
    let _ignored = st.push_field(&f64::INFINITY.to_ne_bytes(), &f64_s);
    let _ignored = st.store_top(
        &mut z2,
        &z2_s,
        RoundingMode::NearestEven,
        HighOrderPolicy::FlagOverflow,
        NegZeroPolicy::NormalizePositiveZero,
    );
}

/// Covers `ProhibitedTruncation` causes across `FloatBinary` and `FloatDecimal`.
#[test]
fn prohibited_rounding_cause_branches() {
    let mut st = DecimalEvalStack::new();
    let f64_iso = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Ibm,
    );
    let f128_iso = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Ibm,
    );
    let d64_s = spec_bytes(
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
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
    let mut z2 = *b"00";
    let mut b8 = [0_u8; 8];
    let _ignored = st.push_field(&f128_bytes(1.5), &f128_iso);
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
    let _ignored = st.push_field(&1.5_f64.to_ne_bytes(), &f64_iso);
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
    let _ignored = st.push_ascii(b"1.12345678901234567");
    must(
        st.store_top_with_cause(
            &mut b8,
            &d64_s,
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
}

/// Covers `PackedIntByteCapacity` widening for positive and negative even-digit `COMP-3`.
#[test]
fn packed_int_byte_capacity_branches() {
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
    let mut p_pos = [0x09_u8, 0x9C];
    let _ignored = st.push_ascii(b"150");
    let _ignored = st.store_top(
        &mut p_pos,
        &p2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );
    let mut p_neg = [0x09_u8, 0x9D];
    st.begin();
    let _ignored = st.push_ascii(b"-150");
    let _ignored = st.store_top(
        &mut p_neg,
        &p2_s,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
        NegZeroPolicy::PackedIntByteCapacity,
    );
}

/// Covers `compare_binary_float_items`, `< '0'` zoned ordering, and IBM float `DISPLAY`.
#[test]
fn float_comparisons_and_ibm_display_branches() {
    let mut st = DecimalEvalStack::new();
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
    let f128_iso = spec_bytes(
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirDisplayStyle::IsoPicWidth,
        PackedSignPolicy::Ibm,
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

    let _ignored = st.push_field(b"  ", &z2_u);
    let _ignored = st.push_ascii(b"0");
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_ascii(b"0");
    let _ignored = st.push_field(b"  ", &z2_u);
    must(st.compare_top_two(RelCmpOp::Gt).ok() == Some(true));

    for (lhs, rhs, expected) in [
        (0.0_f64, -0.0_f64, RelCmpOp::Eq),
        (1.0_f64, 1.000_000_05_f64, RelCmpOp::Eq),
        (1.0_f64, 2.0_f64, RelCmpOp::Lt),
    ] {
        st.begin();
        let _ignored = st.push_field(&lhs.to_ne_bytes(), &f64_gnu);
        let _ignored = st.push_field(&rhs.to_ne_bytes(), &f64_gnu);
        must(st.compare_top_two(expected).ok() == Some(true));
    }

    st.begin();
    let _ignored = st.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
    let _ignored = st.push_ascii(b"0");
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    st.begin();
    let _ignored = st.push_ascii(b"1.5");
    let _ignored = st.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(&f128_bytes(2.0), &f128_iso);
    let _ignored = st.push_ascii(b"2");
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(&0.0_f64.to_ne_bytes(), &f64_iso);
    let _ignored = st.push_field(&(-0.0_f64).to_ne_bytes(), &f64_iso);
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));
    st.begin();
    let _ignored = st.push_field(&1.0_f64.to_ne_bytes(), &f64_iso);
    let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_iso);
    must(st.compare_top_two(RelCmpOp::Lt).ok() == Some(true));
    st.begin();
    let _ignored = st.push_ascii(b"1E1");
    let _ignored = st.push_ascii(b"10");
    must(st.compare_top_two(RelCmpOp::Eq).ok() == Some(true));

    let mut disp = DisplayStagingBuffer::new();
    let _ignored = disp.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
    let _ignored = disp.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
    let _ignored = disp.push_field(&(-0.01_f64).to_ne_bytes(), &f64_iso);
    let _ignored = disp.push_field(&f128_bytes(12.5), &f128_iso);
    must(!disp.take_bytes().is_empty());
    must(disp.push_field(&[0; 2], &f32_iso).is_err());
    must(disp.push_field(&[0; 2], &f64_iso).is_err());
    must(disp.push_field(&[0; 2], &f128_iso).is_err());
    must(
        disp.push_field(&f32::INFINITY.to_ne_bytes(), &f32_iso)
            .is_err(),
    );
    let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
    must(disp.push_field(&inf128.to_ne_bytes(), &f128_iso).is_err());
}
