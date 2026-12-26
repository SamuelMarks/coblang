//! Split test slice `milestone_fast_decimal_codecs_and_caches` for `milestone_cov_suite`.

use super::*;

/// Exercises Phase 5 `EditI128Fast`, constant SBCS `RefMod` folding, and `try_lower_fast_alpha_cmp` across all widths and fallback guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_fast_edited_move_const_refmod_and_alpha_cmp_lowering() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    cfg.max_pic_digits = 38;
    let (sm, mut interner, mut hir) =
        compile_free_cobol_hir("p5mlir.cob", PHASE5_FAST_EDITED_AND_ALPHA_SRC, &cfg)?;

    let sym_zero = interner.intern("0")?;
    let sym_1 = interner.intern("1")?;
    let sym_15 = interner.intern("15")?;
    let sym_18 = interner.intern("18")?;
    let sym_99 = interner.intern("99")?;
    let ws_idx_u32 = hir
        .0
        .programs
        .first()
        .and_then(|p| {
            p.data_items
                .iter()
                .find(|it| {
                    it.section == HirStorageSection::WorkingStorage
                        && matches!(it.ty, HirType::BinaryInt { .. })
                })
                .map(|it| it.id.as_u32())
        })
        .unwrap_or(0);
    if let Some(p0) = hir.0.programs.first_mut() {
        let sp = p0.span;
        let exprs = [
            mk_uint_const(sym_zero, sp),
            mk_uint_const(sym_1, sp),
            mk_dec_const(
                sym_15,
                ScaleFactor::try_new(1)?,
                HirDecimalSign::UnsignedOrEmbedded,
                sp,
            ),
            mk_uint_const(sym_99, sp),
        ];
        inject_phase5_numeric_edited_edge_stmts(p0, ws_idx_u32, &exprs[0]);
        inject_phase5_picl_and_c20_refmod_stmts(p0, ws_idx_u32, &exprs[1], sym_18);
        inject_phase5_c8_refmod_edge_stmts(p0, ws_idx_u32, &exprs);
    }
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_ir = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;
    assert!(llvm_ir.to_mlir_text().contains("coblang_rt_edit_i128_fast"));
    assert!(llvm_ir.to_mlir_text().contains("llvm.intr.bswap"));

    let no_fast_sym = interner.intern("__COBLANG_NO_FAST_COMPARE")?;
    if let Some(p0) = hir.0.programs.first_mut() {
        inject_phase5_ebcdic_no_fast_cmp_variant(p0, ws_idx_u32, no_fast_sym)?;
    }
    let verified_eb = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified_eb,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    Ok(())
}

/// Covers Phase 6 inline `STRING ... DELIMITED BY SIZE`, inline single-byte `INSPECT`, and `coblang_rt_unstring_byte_fast` MLIR lowering + fallback guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase6_fast_string_inspect_and_unstring_mlir_lowering() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    cfg.max_pic_digits = 38;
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
        "p6mlir.cob",
        Path::new("."),
        PHASE6_FAST_STRING_INSPECT_UNSTRING_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &cfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &cfg, &mut interner, &mut sink)?;

    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_ir = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;
    let text = llvm_ir.to_mlir_text();
    assert!(text.contains("coblang_rt_unstring_byte_fast"));
    assert!(text.contains("llvm.intr.memcpy"));

    if let Some(p0) = hir.0.programs.first_mut() {
        p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
    }
    let verified_eb = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified_eb,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    let _ignored = compile_and_lower_llvm(
        "p6ec.cob",
        SourceFormat::Free,
        PHASE6_EC_ALL_FALLBACK_SRC,
        &cfg,
    )?;
    Ok(())
}

/// Covers `ZonedDisplay` domain accessors and `overpunch_dialect_for_formatting`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_signed_zoned_display_domain_accessors() -> Result<()> {
    use coblang_decimal::OverpunchDialect;
    use coblang_hir::HirSignConvention;
    use coblang_mlir::fast_decimal::{
        FastDecimalLoadKind, FastDecimalStoreKind, FastNumericWidth,
        overpunch_dialect_for_formatting,
    };

    let d3 = DigitCount::try_new(3)?;
    let d25 = DigitCount::try_new(25)?;
    for (sk, exp_sign, exp_w, exp_d) in [
        (
            FastDecimalStoreKind::ZonedDisplay {
                digits: d3,
                sign: NumericSignSpec::Unsigned,
                dialect: OverpunchDialect::EbcdicIbm,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits64,
            3_u8,
        ),
        (
            FastDecimalStoreKind::ZonedDisplay {
                digits: d3,
                sign: NumericSignSpec::EmbeddedTrailing,
                dialect: OverpunchDialect::AsciiGnu,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            3,
        ),
        (
            FastDecimalStoreKind::ZonedDisplay {
                digits: d25,
                sign: NumericSignSpec::SeparateTrailing,
                dialect: OverpunchDialect::Cobol85Standard,
            },
            Signedness::Signed,
            FastNumericWidth::Bits128,
            25,
        ),
    ] {
        assert_eq!(sk.signedness(), exp_sign);
        assert_eq!(sk.stored_width(), exp_w);
        let (lk, md) = sk.to_load_kind_and_digits();
        assert_eq!(md, exp_d);
        assert!(matches!(lk, FastDecimalLoadKind::ZonedDisplay { .. }));
    }

    for (conv, exp_dialect) in [
        (HirSignConvention::AsciiGnu, OverpunchDialect::AsciiGnu),
        (
            HirSignConvention::EbcdicOverpunch,
            OverpunchDialect::Cobol85Standard,
        ),
        (
            HirSignConvention::IbmMainframe,
            OverpunchDialect::Cobol85Standard,
        ),
        (HirSignConvention::MicroFocus, OverpunchDialect::MicroFocus),
        (HirSignConvention::EbcdicNative, OverpunchDialect::EbcdicIbm),
    ] {
        let fmt = HirProgramFormatting {
            sign_convention: conv,
            ..HirProgramFormatting::default()
        };
        assert_eq!(overpunch_dialect_for_formatting(fmt), exp_dialect);
    }
    Ok(())
}

/// Covers `ZonedZeroSignPolicy` builder and explicit `-0` literal rejection in `classify_fast_decimal_expr`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_signed_zoned_display_zero_sign_policies() -> Result<()> {
    use coblang_mlir::fast_decimal::{
        ZonedZeroSignPolicy, classify_fast_decimal_expr, try_classify_fast_decimal_arith,
    };

    let d3 = DigitCount::try_new(3)?;
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P5ZD")?;
    let neg_zero_sym = interner.intern("-0")?;
    let pos_one_sym = interner.intern("1")?;
    let sp = mk_span(FileId::new(0));
    let prog = empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        Vec::new(),
        sp,
    );
    let neg_zero_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: neg_zero_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Negative,
        },
        span: sp,
    };
    assert!(classify_fast_decimal_expr(&neg_zero_e, &prog, &interner).is_none());

    let pos_one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: pos_one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Positive,
        },
        span: sp,
    };
    let zd_pl = mk_place(
        0,
        0,
        HirType::ZonedDecimal {
            digits: d3,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    let plan = try_classify_fast_decimal_arith(
        &zd_pl,
        HirRounding::Truncate,
        &pos_one_e,
        &prog,
        &interner,
    )
    .ok_or_else(|| coblang_common::CoblangError::InvalidDomainValue {
        domain_type: "FastDecimalArithPlan",
        value: String::from("None"),
        reason: String::from("expected ZonedDisplay plan"),
    })?;
    assert_eq!(plan.zero_sign_policy, ZonedZeroSignPolicy::MovePositiveZero);
    assert_eq!(
        plan.with_zero_sign_policy(ZonedZeroSignPolicy::ArithPreserveExistingNegZero)
            .zero_sign_policy,
        ZonedZeroSignPolicy::ArithPreserveExistingNegZero
    );
    Ok(())
}

/// Covers inline MLIR lowering of signed and EBCDIC `ZonedDisplay` codecs across all sign conventions and hoisted loops.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_signed_zoned_display_mlir_lowering_dialects() -> Result<()> {
    use coblang_hir::HirSignConvention;

    for (sign_conv, ebcdic) in [
        (HirSignConvention::AsciiGnu, false),
        (HirSignConvention::IbmMainframe, false),
        (HirSignConvention::MicroFocus, false),
        (HirSignConvention::EbcdicNative, true),
    ] {
        let cfg = DialectConfig::for_dialect(Dialect::Gnu);
        let res_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &cfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &InMemoryCopybookResolver::default(),
        };
        let mut sm = SourceMap::new();
        let mut intr = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let unit = preprocess_source_file(
            "p5zd.cob",
            Path::new("."),
            PHASE5_ZONED_DISPLAY_DIALECTS_SRC,
            &res_cfg,
            &mut sm,
            &mut sink,
        )?;
        let grp = parse_preprocessed_unit(&unit, &cfg, &mut intr, &mut sink)?;
        let mut hir = lower_compilation_group(&grp, &cfg, &mut intr, &mut sink)?;
        if let Some(p0) = hir.0.programs.first_mut() {
            p0.formatting.sign_convention = sign_conv;
            if ebcdic {
                p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
            }
        }
        let ctx = CobolMlirContext::new();
        let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &intr)?;
        let llvm_ir = lower_cobol_to_llvm_mlir(
            &ctx,
            &verified,
            OptimizationLevel::O2,
            MainEntryMode::OmitMain,
        )?;
        assert!(
            !llvm_ir
                .to_mlir_text()
                .contains("llvm.call @coblang_rt_dec_begin")
        );
    }
    Ok(())
}

/// Covers `map_hir_rounding` ISO 2023 rounding modes when `AssignArith` lowers via `DecimalEvalStack` (`BLANK WHEN ZERO`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn phase5_iso2023_runtime_rounding_modes_on_blank_when_zero() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let rnd_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P5RND.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-BWZ      PIC 9(4)V99 BLANK WHEN ZERO.
01 WS-SRC      PIC 9(4)V999 VALUE 12.345.
01 WS-EVEN-P   PIC S9(4) COMP-3 VALUE 10.
01 WS-SUB      PIC 9(4) COMP-5 VALUE 1.
LINKAGE SECTION.
01 LK-ANY      PIC X ANY LENGTH.
PROCEDURE DIVISION USING LK-ANY.
    MOVE LENGTH OF LK-ANY TO WS-BWZ.
    PERFORM VARYING WS-SUB FROM 1 BY 1 UNTIL WS-SUB > 2
        ADD 1 TO WS-EVEN-P
    END-PERFORM.
    COMPUTE WS-BWZ ROUNDED MODE IS NEAREST-EVEN = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS NEAREST-TOWARD-ZERO = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS PROHIBITED = WS-SRC + 0.005.
    COMPUTE WS-BWZ ROUNDED MODE IS TOWARD-GREATER = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS TOWARD-LESSER = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS AWAY-FROM-ZERO = WS-SRC + 0.001.
    STOP RUN.
";
    let _ignored = compile_and_lower_llvm("p5rnd.cob", SourceFormat::Free, rnd_src, &cfg)?;
    Ok(())
}

/// Covers 32-bit ILP32 `USAGE INDEX`, 38-digit zoned SIMD/`i256` paths, `AS` program aliases, tail `scf.if` promotion, and `> 64 KiB` `.bss` guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_ilp32_index_zoned38_tail_if_and_bss_guards_coverage() -> Result<()> {
    assert_eq!(
        coblang_mlir::storage_init::required_type_alignment(&HirType::Pointer),
        8
    );
    assert!(coblang_mlir::lower_to_llvm::decode_mangled_cobol_prog_suffix("BAD$CHAR").is_none());

    let mut wasm_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    wasm_cfg.apply_target_triple("wasm32-wasip1");
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &wasm_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut intr = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let unit = preprocess_source_file(
        "w32test.cob",
        Path::new("."),
        WASM32_ILP32_COVERAGE_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &wasm_cfg, &mut intr, &mut sink)?;
    let hir = lower_compilation_group(&grp, &wasm_cfg, &mut intr, &mut sink)?;
    assert_eq!(
        sink.error_count(),
        0,
        "unexpected errors: {:?}",
        sink.diagnostics()
    );
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &intr)?;
    let llvm_ir = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &verified,
        OptimizationLevel::O3,
        MainEntryMode::OmitMain,
        Some("wasm32-wasip1"),
    )?;
    assert!(llvm_ir.to_mlir_text().contains("__coblang_prog_W32_2D_ALT"));
    Ok(())
}
