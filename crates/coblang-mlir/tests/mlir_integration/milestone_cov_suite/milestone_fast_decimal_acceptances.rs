//! Split test slice `milestone_fast_decimal_acceptances` for `milestone_cov_suite`.

use super::*;

/// Exercises Phase 3 synthetic HIR subscript constants (`ZERO`, negative, 19-digit) and `M12Call` subscript guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn phase3_synthetic_hir_subscript_constants_and_m12_guards() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let src_base = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P3SYN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-TBL.
   05 WS-CH PIC X OCCURS 8 TIMES.
PROCEDURE DIVISION.
    STOP RUN.
";
    let (sm, mut interner, mut hir) = compile_free_cobol_hir("p3syn.cob", src_base, &cfg)?;
    let syms = [
        interner.intern("-2")?,
        interner.intern("9999999999999999999")?,
        interner.intern("EXTUDF")?,
        interner.intern("P3FAST; ; 1")?,
    ];
    if let Some(p0) = hir.0.programs.first_mut() {
        let sp = p0.span;
        if let Some((ch_idx, ch_item)) = p0
            .data_items
            .iter()
            .enumerate()
            .find(|(_, it)| !it.dimensions.is_empty() && it.ty.static_byte_size() == 1)
        {
            let ch_id = DataItemId::new(u32::try_from(ch_idx).unwrap_or(0));
            let ch_ty = ch_item.ty.clone();
            let zero_c = HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::Zero),
                span: sp,
            };
            for sub_e in build_phase3_synthetic_subscript_exprs(syms, sp) {
                let pl = HirPlace {
                    item: ch_id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: vec![(sub_e, 1)],
                    refmod: None,
                    effective_ty: ch_ty.clone(),
                    check_mask: ExceptionCheckMask::default(),
                    span: sp,
                };
                p0.entry_statements.insert(
                    0,
                    HirStmt::Move {
                        src: zero_c.clone(),
                        dst: pl,
                        span: sp,
                    },
                );
            }
        }
    }
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    Ok(())
}

/// Exercises Phase 4 `FastNumericWidth`, `PackedSignRule`, and `ScaleAlignPlan::try_align` domain boundaries.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn phase4_fast_decimal_width_sign_and_scale_align_domain() -> Result<()> {
    assert_eq!(
        FastNumericWidth::from_max_digits(0),
        Some(FastNumericWidth::Bits64)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(18),
        Some(FastNumericWidth::Bits64)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(19),
        Some(FastNumericWidth::Bits128)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(37),
        Some(FastNumericWidth::Bits128)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(38),
        Some(FastNumericWidth::Bits256)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(75),
        Some(FastNumericWidth::Bits256)
    );
    assert_eq!(FastNumericWidth::from_max_digits(76), None);

    assert_eq!(FastNumericWidth::Bits64.bit_width(), 64);
    assert_eq!(FastNumericWidth::Bits128.bit_width(), 128);
    assert_eq!(FastNumericWidth::Bits256.bit_width(), 256);
    assert_eq!(FastNumericWidth::Bits64.max_safe_digits(), 18);
    assert_eq!(FastNumericWidth::Bits128.max_safe_digits(), 37);
    assert_eq!(FastNumericWidth::Bits256.max_safe_digits(), 75);

    assert!(PackedSignRule::SignedStandard.is_signed());
    assert!(!PackedSignRule::UnsignedStandardF.is_signed());
    assert!(!PackedSignRule::UnsignedComp6NoSignNibble.is_signed());

    assert!(ScaleAlignPlan::try_align((-200, 5), (100, 5), 0).is_none());
    assert!(ScaleAlignPlan::try_align((100, 5), (-200, 5), 0).is_none());
    assert!(ScaleAlignPlan::try_align((0, 40), (40, 40), 1).is_none());
    assert!(ScaleAlignPlan::try_align((0, 0), (75, 0), 0).is_none());
    assert!(ScaleAlignPlan::try_align((75, 0), (0, 0), 0).is_none());
    assert!(ScaleAlignPlan::try_align((2, 5), (4, 7), 1).is_some());
    core::hint::black_box(Ok(()))
}

/// Exercises Phase 4 `FastDecimalStoreKind::BinaryNative` signedness, stored width, and digit accessors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_binary_store_kind_accessors() -> Result<()> {
    let d3 = DigitCount::try_new(3)?;
    for (sk, exp_sign, exp_w, exp_max_d) in [
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 1,
                sign: Signedness::Signed,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            3_u8,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 2,
                sign: Signedness::Unsigned,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits64,
            5,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 4,
                sign: Signedness::Signed,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            10,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 8,
                sign: Signedness::Signed,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            19,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 8,
                sign: Signedness::Unsigned,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits128,
            20,
        ),
    ] {
        assert_eq!(sk.signedness(), exp_sign);
        assert_eq!(sk.stored_width(), exp_w);
        assert_eq!(sk.to_load_kind_and_digits().1, exp_max_d);
    }
    Ok(())
}

/// Exercises Phase 4 `PackedBcd` and `UnsignedAsciiZoned` store-kind accessors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_bcd_and_zoned_store_kind_accessors() -> Result<()> {
    use coblang_common::PackedByteLen;

    let narrow_len = PackedByteLen::try_new(2)?;
    let wide_len = PackedByteLen::try_new(12)?;
    let d3 = DigitCount::try_new(3)?;
    let d23 = DigitCount::try_new(23)?;
    for (sk, exp_sign, exp_w, exp_max_d) in [
        (
            FastDecimalStoreKind::PackedBcd {
                byte_len: narrow_len,
                digits: d3,
                sign_rule: PackedSignRule::SignedStandard,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            3_u8,
        ),
        (
            FastDecimalStoreKind::PackedBcd {
                byte_len: wide_len,
                digits: d23,
                sign_rule: PackedSignRule::UnsignedStandardF,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits128,
            23,
        ),
        (
            FastDecimalStoreKind::UnsignedAsciiZoned {
                byte_len: 3,
                digits: d3,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits64,
            3,
        ),
        (
            FastDecimalStoreKind::UnsignedAsciiZoned {
                byte_len: 23,
                digits: d23,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits128,
            23,
        ),
    ] {
        assert_eq!(sk.signedness(), exp_sign);
        assert_eq!(sk.stored_width(), exp_w);
        assert_eq!(sk.to_load_kind_and_digits().1, exp_max_d);
    }
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_load`/`store` place, `pic_l_depending`, and `USING` parameter guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_place_and_param_load_store_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);
    let mut rm_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let c3_ty = rm_pl.effective_ty.clone();
    rm_pl.refmod = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    for rej_pl in [
        rm_pl,
        mk_place(90, 0, c3_ty.clone(), sp),
        mk_place(91, 0, c3_ty, sp),
    ] {
        assert!(classify_fast_decimal_load(&rej_pl, &prog).is_none());
        assert!(classify_fast_decimal_store(&rej_pl, &prog).is_none());
    }
    let fixed_idx = mk_place(92, 0, HirType::Index, sp);
    assert!(classify_fast_decimal_load(&fixed_idx, &prog).is_some());
    assert!(classify_fast_decimal_store(&fixed_idx, &prog).is_none());
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_load`/`store` unsupported `HirType` and 38-digit store rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_type_load_store_rejections() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    for bad_ty in [
        HirType::BinaryInt {
            byte_width: 3,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::BigEndian,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirType::PackedDecimal {
            digits: DigitCount::try_new(38)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::BlankWhenZero,
        },
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(38)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirType::Pointer,
    ] {
        let pl = mk_place(1, 0, bad_ty, sp);
        assert!(classify_fast_decimal_load(&pl, &prog).is_none());
        assert!(classify_fast_decimal_store(&pl, &prog).is_none());
    }
    let bin_38_pl = mk_phase3_bin_place(
        8,
        38,
        0,
        Signedness::Signed,
        TruncationPolicy::TruncateToPic,
        sp,
    )?;
    assert!(classify_fast_decimal_load(&bin_38_pl, &prog).is_some());
    assert!(classify_fast_decimal_store(&bin_38_pl, &prog).is_none());
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_load` and `classify_fast_decimal_store` accepted storage types.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_load_and_store_acceptances() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    for bw in [1_u8, 2, 4, 8] {
        for sgn in [Signedness::Signed, Signedness::Unsigned] {
            let pl = mk_phase3_bin_place(bw, 4, 0, sgn, TruncationPolicy::FullBinaryRange, sp)?;
            assert!(classify_fast_decimal_load(&pl, &prog).is_some());
            assert!(classify_fast_decimal_store(&pl, &prog).is_some());
        }
    }

    let z0_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    for good_ty in [
        HirType::PackedDecimal {
            digits: DigitCount::try_new(7)?,
            scale: ScaleFactor::try_new(2)?,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::PackedDecimal {
            digits: DigitCount::try_new(6)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::PackedDecimal {
            digits: DigitCount::try_new(5)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::UnsignedComp6,
        },
        z0_ty.clone(),
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
    ] {
        let pl = mk_place(1, 0, good_ty, sp);
        assert!(classify_fast_decimal_load(&pl, &prog).is_some());
        assert!(classify_fast_decimal_store(&pl, &prog).is_some());
    }

    let mut ebcdic_prog = prog;
    ebcdic_prog.formatting.internal_charset = HirInternalCharset::Ebcdic;
    let z0_pl = mk_place(1, 0, z0_ty, sp);
    assert!(classify_fast_decimal_load(&z0_pl, &ebcdic_prog).is_some());
    assert!(classify_fast_decimal_store(&z0_pl, &ebcdic_prog).is_some());
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` on literals, places, `LengthOf`, and unary `Neg`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_leaf_and_unary_expr_classification() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_neg5 = interner.intern("-5")?;
    let sym_bad = interner.intern("not_num")?;
    let sym_huge = interner.intern("340282366920938463463374607431768211455")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let ptr_pl = mk_place(5, 0, HirType::Pointer, sp);
    let zero_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_uint_const(sym_12, sp);
    let neg5_txt_e = mk_uint_const(sym_neg5, sp);
    let neg12_sgn_e = mk_dec_const(sym_12, ScaleFactor::ZERO, HirDecimalSign::Negative, sp);
    let bad_dec_e = mk_uint_const(sym_bad, sp);
    let huge_dec_e = mk_uint_const(sym_huge, sp);

    for ok_e in [
        zero_e,
        dec12_e.clone(),
        neg5_txt_e,
        neg12_sgn_e,
        HirExpr::Neg(Box::new(dec12_e)),
    ] {
        assert!(classify_fast_decimal_expr(&ok_e, &prog, &interner).is_some());
    }
    for rej_e in [
        space_e.clone(),
        bad_dec_e,
        huge_dec_e,
        HirExpr::Place(ptr_pl),
        HirExpr::LengthOf(c3_pl),
        HirExpr::Neg(Box::new(space_e)),
    ] {
        assert!(classify_fast_decimal_expr(&rej_e, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` binary `Add`/`Sub`/`Mul`/`Div` rejection boundaries.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_binary_expr_classification() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_dec_const(
        sym_12,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mul_74d_sc0 = mk_bin_expr(HirBinOp::Mul, d37_sc38_e.clone(), d37_neg38_e.clone(), sp);

    for rej_bin in [
        mk_bin_expr(HirBinOp::Add, space_e.clone(), dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Sub, dec12_e.clone(), space_e.clone(), sp),
        mk_bin_expr(HirBinOp::Add, d37_sc38_e.clone(), d37_neg38_e.clone(), sp),
        mk_bin_expr(HirBinOp::Mul, space_e.clone(), dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Mul, dec12_e.clone(), space_e, sp),
        mk_bin_expr(HirBinOp::Mul, d37_sc38_e.clone(), d37_sc38_e, sp),
        mk_bin_expr(HirBinOp::Mul, d37_neg38_e.clone(), d37_neg38_e, sp),
        mk_bin_expr(HirBinOp::Mul, mul_74d_sc0, dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Div, dec12_e.clone(), dec12_e, sp),
    ] {
        assert!(classify_fast_decimal_expr(&rej_bin, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` `MOD`/`REM` acceptance and `refmod`/callee/arity rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_m12_mod_rem_accept_and_callee_guards() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_udf = interner.intern("UDF4")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let dec12_e = mk_uint_const(sym_12, sp);
    let mod_c = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let rem_c = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Rem.to_abi_code(),
    };
    let idx_ty = &HirType::Index;
    let two_12 = vec![
        HirM12Arg::Expr(dec12_e.clone()),
        HirM12Arg::Expr(dec12_e.clone()),
    ];
    for cal in [mod_c.clone(), rem_c] {
        let ok_call = mk_m12_expr(cal, two_12.clone(), None, idx_ty, psym, sp);
        assert!(classify_fast_decimal_expr(&ok_call, &prog, &interner).is_some());
    }

    let rm_zero = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    let one_12 = vec![HirM12Arg::Expr(dec12_e)];
    for (cal, args, rm) in [
        (mod_c.clone(), two_12, rm_zero),
        (
            HirM12Callee::UserDefined {
                external_name: sym_udf,
            },
            one_12.clone(),
            None,
        ),
        (
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::Abs.to_abi_code(),
            },
            one_12.clone(),
            None,
        ),
        (mod_c, one_12, None),
    ] {
        let bad_m12 = mk_m12_expr(cal, args, rm, idx_ty, psym, sp);
        assert!(classify_fast_decimal_expr(&bad_m12, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` `MOD` non-numeric, scaled, and 19-digit operand guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_m12_mod_rem_operand_guards() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_19d = interner.intern("1234567890123456789")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_dec_const(
        sym_12,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d19_e = mk_dec_const(
        sym_19d,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let c3_pl = mk_place(
        1,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(7)?,
            scale: ScaleFactor::try_new(2)?,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        sp,
    );
    let mod_c = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let idx_ty = &HirType::Index;

    for (lhs_e, rhs_e) in [
        (space_e.clone(), dec12_e.clone()),
        (dec12_e.clone(), space_e),
        (HirExpr::Place(c3_pl.clone()), dec12_e.clone()),
        (dec12_e.clone(), HirExpr::Place(c3_pl)),
        (d19_e.clone(), dec12_e.clone()),
        (dec12_e, d19_e),
    ] {
        let call = mk_m12_expr(
            mod_c.clone(),
            vec![HirM12Arg::Expr(lhs_e), HirM12Arg::Expr(rhs_e)],
            None,
            idx_ty,
            psym,
            sp,
        );
        assert!(classify_fast_decimal_expr(&call, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_arith` target store guards and non-numeric `Div` operands.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_arith_target_and_div_operand_guards() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let ptr_pl = mk_place(5, 0, HirType::Pointer, sp);
    let u8_bin_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let s8_bin_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_uint_const(sym_12, sp);

    assert!(
        try_classify_fast_decimal_arith(&ptr_pl, HirRounding::Truncate, &dec12_e, &prog, &interner)
            .is_none()
    );
    for ok_dst in [&u8_bin_pl, &s8_bin_pl] {
        assert!(
            try_classify_fast_decimal_arith(
                ok_dst,
                HirRounding::Truncate,
                &dec12_e,
                &prog,
                &interner
            )
            .is_some()
        );
    }
    for bad_rhs in [
        space_e.clone(),
        mk_bin_expr(HirBinOp::Div, space_e.clone(), dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Div, dec12_e, space_e, sp),
    ] {
        assert!(
            try_classify_fast_decimal_arith(
                &c3_pl,
                HirRounding::Truncate,
                &bad_rhs,
                &prog,
                &interner
            )
            .is_none()
        );
    }
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_arith` `TopDiv` shift and digit-width boundary checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_arith_top_div_scale_bounds() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let c6_pl = mk_place(
        2,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(5)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::UnsignedComp6,
        },
        sp,
    );
    let dec12_e = mk_uint_const(sym_12, sp);
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );

    for (dst, lhs_e, rhs_e, exp_some) in [
        (&c6_pl, d37_neg38_e.clone(), d37_sc38_e.clone(), false),
        (&c6_pl, d37_sc38_e, d37_neg38_e.clone(), false),
        (&c6_pl, HirExpr::Place(c3_pl.clone()), dec12_e.clone(), true),
        (&c3_pl, d37_neg38_e, dec12_e, false),
    ] {
        let div_e = mk_bin_expr(HirBinOp::Div, lhs_e, rhs_e, sp);
        assert_eq!(
            try_classify_fast_decimal_arith(dst, HirRounding::Truncate, &div_e, &prog, &interner)
                .is_some(),
            exp_some
        );
    }
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_arith` non-division scale-diff and `req_digits > 75` bounds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_arith_scaled_expr_bounds() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let c6_pl = mk_place(
        2,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(5)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::UnsignedComp6,
        },
        sp,
    );
    let dst_sc38_pl = mk_c3_place(8, 5, 38, Signedness::Signed, sp)?;
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mul_74d_sc0 = mk_bin_expr(HirBinOp::Mul, d37_sc38_e, d37_neg38_e.clone(), sp);

    assert!(
        try_classify_fast_decimal_arith(
            &dst_sc38_pl,
            HirRounding::Truncate,
            &d37_neg38_e,
            &prog,
            &interner
        )
        .is_none()
    );
    assert!(
        try_classify_fast_decimal_arith(
            &c3_pl,
            HirRounding::Truncate,
            &mul_74d_sc0,
            &prog,
            &interner
        )
        .is_none()
    );
    assert!(
        try_classify_fast_decimal_arith(
            &c6_pl,
            HirRounding::Truncate,
            &HirExpr::Place(c3_pl),
            &prog,
            &interner
        )
        .is_some()
    );
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_cmp` and `GnuCOBOL` raw-zoned `ZERO` compare guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_cmp_and_raw_zoned_zero_guard() -> Result<()> {
    use coblang_hir::HirDisplayStyle;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let z0_pl = mk_unsigned_zoned_place(3, 4, 0, sp)?;
    let z2_pl = mk_unsigned_zoned_place(4, 4, 2, sp)?;
    let zero_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_uint_const(sym_12, sp);
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );

    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z0_pl.clone()), &zero_e, &prog, &interner)
            .is_none()
    );
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z0_pl.clone()), &dec12_e, &prog, &interner)
            .is_some()
    );
    assert!(
        try_classify_fast_decimal_cmp(&zero_e, &HirExpr::Place(z0_pl.clone()), &prog, &interner)
            .is_none()
    );
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z2_pl), &zero_e, &prog, &interner).is_some()
    );
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(c3_pl), &zero_e, &prog, &interner).is_some()
    );
    let mut iso_prog = prog.clone();
    iso_prog.formatting.display_style = HirDisplayStyle::IsoPicWidth;
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z0_pl), &zero_e, &iso_prog, &interner)
            .is_some()
    );
    assert!(try_classify_fast_decimal_cmp(&space_e, &dec12_e, &prog, &interner).is_none());
    assert!(try_classify_fast_decimal_cmp(&dec12_e, &space_e, &prog, &interner).is_none());
    assert!(try_classify_fast_decimal_cmp(&d37_sc38_e, &d37_neg38_e, &prog, &interner).is_none());
    Ok(())
}

/// Exercises Phase 4 MLIR/LLVM lowering across all BCD/Zoned/Binary codecs, all 8 ISO roundings, `Bits64`/`Bits128`/`Bits256`, `SIZE ERROR`, and `bb_cache`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_mlir_lowering_all_codecs_roundings_and_caches() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    cfg.max_pic_digits = 38;
    for k in [
        coblang_diag::FeatureRuleKey::Comp6,
        coblang_diag::FeatureRuleKey::AllocateStatement,
    ] {
        cfg.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "p4mlir.cob",
        Path::new("."),
        PHASE4_FAST_DECIMAL_MLIR_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &cfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &cfg, &mut interner, &mut sink)?;
    if let Some(p0) = hir.0.programs.first_mut() {
        let sp = p0.span;
        let next_id = DataItemId::new(u32::try_from(p0.data_items.len()).unwrap_or(0));
        let mut syn_occ = mk_ws_item(next_id.as_u32(), None, 0, 8, HirType::Index, sp);
        syn_occ.dimensions = vec![HirOccursDim {
            min: 1,
            max: 2,
            element_byte_stride: 8,
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
        }];
        syn_occ.total_byte_size = 16;
        p0.data_items.push(syn_occ);
    }
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_ir = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    assert!(llvm_ir.to_mlir_text().contains("i256"));
    Ok(())
}
