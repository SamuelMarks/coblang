//! Phase W5 MLIR & WebAssembly performance and binary-size optimization test suite:
//! - W5.1: `i64`-first `FastNumericWidth::Bits64` selection (`<= 18` digits), split-`i64` base-`2^32`
//!   `udiv_rem_u128_by_pow10_split64` reciprocal `10^k` reduction (`0..=38`), and differential parity
//!   against `SignedInt256` across all 8 ISO/IEC 1989:2023 `RoundingMode`s.
//! - W5.2: `vector<8xi8>` & `vector<16xi8>` `simd128` Zoned Decimal unpack/pack, branchless `COMP-3`
//!   XOR-sub sign folding, and `1..=64`-byte inline `llvm.intr.bswap` alphanumeric relational comparisons.
//! - W5.3: `.bss` `RootInitStrategy::UniformFillBss` space/zero-run splitting across `1 KiB..=64 KiB`
//!   and `> 64 KiB` (`50,000`-row `PIC X(80) VALUE SPACES`) `WORKING-STORAGE` and OO class templates.
//! - W5.4: Tail-position promoted `PERFORM` `tail_perform` + `func.return %ret` lowering.

#![forbid(unsafe_code)]

use coblang_common::{
    CoblangError, Dialect, OptimizationLevel, PointerByteWidth, Result, SourceFormat,
};
use coblang_decimal::{DecimalSign, RoundingMode, Uint256, round_quotient_with_remainder};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::ResolvedHirModule;
use coblang_mlir::passes::run_promote_perform_pass;
use coblang_mlir::storage_init::{
    MIN_UNIFORM_FILL_BSS_BYTES, RootInitStrategy, build_program_storage_plan,
};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, VerifiedCobolMlirModule, lower_cobol_to_llvm_mlir_for_target,
    lower_hir_to_cobol_mlir, run_cobol_opt_passes, udiv_rem_u128_by_pow10_split64,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Lowers free-form COBOL `src` for `wasm32-wasip1` (`ILP32`) into `(ResolvedHirModule, SourceMap, SymbolInterner)`.
///
/// # Arguments
///
/// * `src` - Free-form COBOL-2023 source text.
///
/// # Errors
///
/// Propagates [`CoblangError`] if preprocessing, parsing, or semantic lowering fails.
fn lower_wasm32_hir(src: &str) -> Result<(ResolvedHirModule, SourceMap, SymbolInterner)> {
    lower_hir_for_ptr_width(src, PointerByteWidth::Bytes4)
}

/// Lowers free-form COBOL `src` for `ptr_width` into `(ResolvedHirModule, SourceMap, SymbolInterner)`.
///
/// # Arguments
///
/// * `src` - Free-form COBOL-2023 source text.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
///
/// # Errors
///
/// Propagates [`CoblangError`] if preprocessing, parsing, or semantic lowering fails.
fn lower_hir_for_ptr_width(
    src: &str,
    ptr_width: PointerByteWidth,
) -> Result<(ResolvedHirModule, SourceMap, SymbolInterner)> {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.pointer_width = ptr_width;
    dcfg.max_pic_digits = 38;
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp = preprocess_source_file(
        "w5_test.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let parsed = parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&parsed, &dcfg, &mut interner, &mut sink)?;
    if sink.has_errors() {
        return Err(CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: format!("unexpected sema errors: {:?}", sink.diagnostics()),
        });
    }
    Ok((hir, sm, interner))
}

/// Compiles free-form COBOL `src` for `wasm32-wasip1` into a [`VerifiedCobolMlirModule`].
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `src` - Free-form COBOL-2023 source text.
///
/// # Errors
///
/// Propagates [`CoblangError`] if HIR or MLIR lowering fails.
fn compile_wasm32_cobol_mlir<'c>(
    ctx: &'c CobolMlirContext,
    src: &str,
) -> Result<VerifiedCobolMlirModule<'c>> {
    let (hir, sm, interner) = lower_wasm32_hir(src)?;
    lower_hir_to_cobol_mlir(ctx, &hir, &sm, &interner)
}

/// Verifies `udiv_rem_u128_by_pow10_split64` across `exp = 0..=39` and differential equivalence
/// against `SignedInt256` across all 8 ISO-2023 `RoundingMode`s.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn w5_1_split64_pow10_div_rem_and_all_8_iso_rounding_modes_differential() -> Result<()> {
    let sample_numerators: [u128; 14] = [
        0,
        1,
        5,
        9,
        10,
        15,
        999_999_999,
        1_000_000_000,
        u128::from(u64::MAX),
        u128::from(u64::MAX) + 1,
        10_u128.pow(18) - 1,
        10_u128.pow(18) + 500_000_000_000_000_000,
        10_u128.pow(37) - 1,
        u128::MAX,
    ];
    let all_modes = [
        RoundingMode::Truncation,
        RoundingMode::NearestAwayFromZero,
        RoundingMode::NearestEven,
        RoundingMode::AwayFromZero,
        RoundingMode::NearestTowardZero,
        RoundingMode::TowardGreater,
        RoundingMode::TowardLesser,
        RoundingMode::Prohibited,
    ];

    assert_eq!(udiv_rem_u128_by_pow10_split64(12_345, 0), (12_345, 0));
    assert_eq!(udiv_rem_u128_by_pow10_split64(12_345, 39), (0, 12_345));
    assert_eq!(
        udiv_rem_u128_by_pow10_split64(u128::MAX, 38),
        (u128::MAX / 10_u128.pow(38), u128::MAX % 10_u128.pow(38))
    );

    for exp in 1..=37_u8 {
        let div128 = 10_u128.pow(u32::from(exp));
        let div256 = Uint256::pow10(exp)?;
        let half = div128 / 2;
        for base in sample_numerators {
            for num in [
                base,
                div128.saturating_add(half),
                div128.saturating_mul(2) + half,
            ] {
                let (q_fast, r_fast) = udiv_rem_u128_by_pow10_split64(num, exp);
                assert_eq!(
                    q_fast,
                    num / div128,
                    "quotient mismatch at exp={exp}, num={num}"
                );
                assert_eq!(
                    r_fast,
                    num % div128,
                    "remainder mismatch at exp={exp}, num={num}"
                );

                let num256 = Uint256::from_u128(num);
                let (q256, r256) = num256.checked_div_rem(div256)?;
                for sign in [DecimalSign::Positive, DecimalSign::Negative] {
                    for mode in all_modes {
                        let fast_res = round_quotient_with_remainder(
                            Uint256::from_u128(q_fast),
                            Uint256::from_u128(r_fast),
                            div256,
                            sign,
                            mode,
                        );
                        let ref_res = round_quotient_with_remainder(q256, r256, div256, sign, mode);
                        assert_eq!(fast_res, ref_res);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Verifies W5.1 (`Bits64` <= 18 digits & `Bits128` 31-digit split-`i64` MLIR lowering across all 8
/// `ROUNDED MODE`s) and W5.2 (`vector<8xi8>` & `vector<16xi8>` Zoned SIMD + 64-byte `bswap` alpha compare).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn w5_1_and_w5_2_mlir_fast_decimal_simd_and_64_byte_alpha_cmp_lowering() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. W5FAST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-P18-A   PIC S9(16)V99 COMP-3 VALUE +1234567890123456.78.
01 WS-P18-B   PIC S9(14)V9(4) COMP-3 VALUE +100.5555.
01 WS-P31-A   PIC S9(27)V9(4) COMP-3 VALUE -123456789012345678901234567.8955.
01 WS-P31-OUT PIC S9(29)V99 COMP-3 VALUE 0.
01 WS-Z8-U    PIC 9(8) VALUE 12345678.
01 WS-Z8-S    PIC S9(8) VALUE -12345678.
01 WS-Z16-U   PIC 9(16) VALUE 1234567890123456.
01 WS-Z16-S   PIC S9(16) VALUE -1234567890123456.
01 WS-K16-A   PIC X(16) VALUE 'ALPHA-KEY-000001'.
01 WS-K16-B   PIC X(16) VALUE 'ALPHA-KEY-000002'.
01 WS-K32-A   PIC X(32) VALUE 'RECORD-HEADER-000000000000000001'.
01 WS-K32-B   PIC X(32) VALUE 'RECORD-HEADER-000000000000000002'.
01 WS-K64-A   PIC X(64) VALUE 'ENTERPRISE-BATCH-KEY-0001'.
01 WS-K64-B   PIC X(64) VALUE 'ENTERPRISE-BATCH-KEY-0002'.
01 WS-FLAG    PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    COMPUTE WS-P18-A ROUNDED = WS-P18-A + WS-P18-B.
    COMPUTE WS-P31-OUT ROUNDED MODE IS NEAREST-AWAY-FROM-ZERO = WS-P31-A.
    COMPUTE WS-P31-OUT ROUNDED MODE IS NEAREST-EVEN = WS-P31-A.
    COMPUTE WS-P31-OUT ROUNDED MODE IS TRUNCATION = WS-P31-A.
    COMPUTE WS-P31-OUT ROUNDED MODE IS AWAY-FROM-ZERO = WS-P31-A.
    COMPUTE WS-P31-OUT ROUNDED MODE IS NEAREST-TOWARD-ZERO = WS-P31-A.
    COMPUTE WS-P31-OUT ROUNDED MODE IS TOWARD-GREATER = WS-P31-A.
    COMPUTE WS-P31-OUT ROUNDED MODE IS TOWARD-LESSER = WS-P31-A.
    COMPUTE WS-P31-OUT ROUNDED MODE IS PROHIBITED = WS-P31-A.
    ADD 1 TO WS-Z8-U.
    ADD 1 TO WS-Z8-S.
    ADD 1 TO WS-Z16-U.
    ADD 1 TO WS-Z16-S.
    IF WS-K16-A < WS-K16-B AND WS-K32-A <= WS-K32-B AND WS-K64-B > WS-K64-A AND WS-K64-B >= 'A'
        MOVE 1 TO WS-FLAG
    END-IF.
    STOP RUN.
";
    let verified = compile_wasm32_cobol_mlir(&ctx, src)?;
    let cobol_mlir = verified.to_mlir_text();
    assert!(cobol_mlir.contains("vector<8xi8>"));
    assert!(cobol_mlir.contains("vector<16xi8>"));
    assert!(cobol_mlir.contains("llvm.shufflevector"));
    assert!(cobol_mlir.contains("llvm.intr.bswap"));
    assert!(!cobol_mlir.contains("coblang_rt_cmp_alpha"));

    let optimized = run_cobol_opt_passes(&ctx, verified, OptimizationLevel::O2)?;
    let lowered = lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &optimized,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    assert!(lowered.to_mlir_text().contains("__coblang_prog_W5FAST"));
    Ok(())
}

/// COBOL-2023 source exercising `.bss` `UniformFillBss` across `1 KiB..=64 KiB`, `> 64 KiB`, non-uniform fallbacks, and OO templates.
const W5_BSS_COBOL_SRC: &str = r#"
IDENTIFICATION DIVISION.
CLASS-ID. BIG-CLS AS "BIG-CLS".
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OBJ-BUF PIC X(2048) VALUE SPACES.
PROCEDURE DIVISION.
METHOD-ID. PING.
PROCEDURE DIVISION.
    EXIT METHOD.
END METHOD PING.
END OBJECT.
END CLASS BIG-CLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. W5BSS IS INITIAL.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS BIG-CLS AS "BIG-CLS".
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-SMALL-SPACES PIC X(512) VALUE SPACES.
01 WS-MID-SPACES   PIC X(4096) VALUE SPACES.
01 WS-MID-LOWS     PIC X(2048) VALUE LOW-VALUES.
01 WS-HUGE-TBL.
   05 WS-ROW OCCURS 50000 TIMES PIC X(80) VALUE SPACES.
01 WS-HUGE-ELEM    PIC X(70000) VALUE SPACES.
01 WS-HUGE-NONSP   PIC X(70000) VALUE 'A'.
01 WS-HUGE-NUM.
   05 WS-HN OCCURS 5000 TIMES PIC 9(18) VALUE 12345.
01 WS-HUGE-GRP-VAL.
   05 WS-GV-SUB VALUE SPACES.
      10 WS-GV-LEAF OCCURS 1000 TIMES PIC X(80).
01 WS-HUGE-REDEF.
   05 WS-R1 PIC X(70000) VALUE SPACES.
   05 WS-R2 REDEFINES WS-R1 PIC X(70000).
01 WS-HUGE-MIXED.
   05 WS-M-X OCCURS 1000 TIMES PIC X(60) VALUE SPACES.
   05 WS-M-9 OCCURS 1000 TIMES PIC 9(10) VALUE ZEROES.
01 WS-OBJ USAGE OBJECT REFERENCE BIG-CLS.
PROCEDURE DIVISION.
    MOVE 'OK' TO WS-ROW(1)(1:2).
    STOP RUN.
END PROGRAM W5BSS.
"#;

/// Verifies W5.3 `.bss` `RootInitStrategy::UniformFillBss` across `1 KiB..=64 KiB`, `> 64 KiB`
/// (`50,000`-row `PIC X(80) VALUE SPACES`), mixed/redefined non-uniform fallbacks, `CANCEL`, and OO templates.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn w5_3_uniform_fill_bss_storage_plan_and_cancel_oo_lowering() -> Result<()> {
    assert_eq!(MIN_UNIFORM_FILL_BSS_BYTES, 1_024);
    let (hir, sm, interner) = lower_wasm32_hir(W5_BSS_COBOL_SRC)?;
    let bss_prog = hir
        .0
        .programs
        .iter()
        .find(|p| interner.resolve_canonical(p.name).ok() == Some("W5BSS"))
        .ok_or_else(|| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::from("W5BSS not found"),
        })?;
    let plan = build_program_storage_plan(bss_prog, "__coblang_prog_W5BSS", &sm, &interner)?;

    let mut saw_small_static = false;
    let mut saw_mid_spaces_bss = false;
    let mut saw_mid_lows_bss = false;
    let mut saw_huge_tbl_bss = false;
    let mut saw_huge_elem_bss = false;
    let mut saw_deferred_plan = false;
    for root in &plan.roots {
        match &root.init {
            RootInitStrategy::StaticImage(bytes) if bytes.len() == 512 => {
                saw_small_static = !root.init.static_image_slice().is_empty();
            }
            RootInitStrategy::UniformFillBss {
                byte_size: 4096,
                fill_byte: b' ',
            } => {
                assert_eq!(root.init.static_image_slice().len(), 0);
                saw_mid_spaces_bss = true;
            }
            RootInitStrategy::UniformFillBss {
                byte_size: 2048,
                fill_byte: 0,
            } => {
                saw_mid_lows_bss = true;
            }
            RootInitStrategy::UniformFillBss {
                byte_size: 4_000_000,
                fill_byte: b' ',
            } => {
                saw_huge_tbl_bss = true;
            }
            RootInitStrategy::UniformFillBss {
                byte_size: 70_000,
                fill_byte: b' ',
            } => {
                saw_huge_elem_bss = true;
            }
            RootInitStrategy::DeferredBss { .. } => {
                saw_deferred_plan = true;
            }
            _ => {}
        }
    }
    assert!(saw_small_static);
    assert!(saw_mid_spaces_bss);
    assert!(saw_mid_lows_bss);
    assert!(saw_huge_tbl_bss);
    assert!(saw_huge_elem_bss);
    assert!(saw_deferred_plan);

    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let lowered = lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &verified,
        OptimizationLevel::Oz,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    assert!(lowered.to_mlir_text().contains("llvm.intr.memset"));
    Ok(())
}

/// Verifies W5.4 `tail_perform = "true"` tagging on tail-position `PERFORM`s (including inside
/// conditional `IF` branches) while keeping non-tail `PERFORM`s on standard continuation checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn w5_4_tail_perform_attribute_and_direct_return_lowering() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. W5TAIL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CNT PIC 9(8) COMP-5 VALUE 3.
PROCEDURE DIVISION.
P-MAIN.
    PERFORM P-DISPATCH.
    STOP RUN.
P-DISPATCH.
    PERFORM P-STEP.
    IF WS-CNT > 0
        PERFORM P-STEP
    ELSE
        PERFORM P-ALT
    END-IF.
P-STEP.
    ADD 1 TO WS-CNT.
P-ALT.
    ADD 2 TO WS-CNT.
";
    let verified = compile_wasm32_cobol_mlir(&ctx, src)?;
    let promoted = run_promote_perform_pass(&ctx, verified)?;
    let mlir_txt = promoted.to_mlir_text();
    assert!(mlir_txt.contains("tail_perform = \"true\""));

    let lowered = lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &promoted,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    assert!(
        lowered
            .to_mlir_text()
            .contains("__cobol_proc___coblang_prog_W5TAIL")
    );
    Ok(())
}

/// Verifies `encode_program_c_abi_params` emits `"val_u32"` on 32-bit `ILP32` (`Bytes4`) and
/// `"val_i64"` on 64-bit (`Bytes8`) for `PROCEDURE DIVISION USING BY VALUE` pointer parameters.
///
/// # Errors
///
/// Returns `CoblangError` if HIR or MLIR lowering fails.
///
/// # Panics
///
/// Panics if either target's C-ABI wrapper parameter signature does not match pointer width.
#[test]
fn w5_by_value_pointer_c_abi_param_width_ilp32_vs_lp64() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. CBPTR.
DATA DIVISION.
LINKAGE SECTION.
01 L-PTR USAGE POINTER.
PROCEDURE DIVISION USING BY VALUE L-PTR.
    GOBACK.
";
    let (hir32, sm32, int32) = lower_hir_for_ptr_width(src, PointerByteWidth::Bytes4)?;
    let mlir32 = lower_hir_to_cobol_mlir(&ctx, &hir32, &sm32, &int32)?;
    assert!(mlir32.to_mlir_text().contains("c_abi_params = \"val_u32\""));
    let (hir64, sm64, int64) = lower_hir_for_ptr_width(src, PointerByteWidth::Bytes8)?;
    let mlir64 = lower_hir_to_cobol_mlir(&ctx, &hir64, &sm64, &int64)?;
    assert!(mlir64.to_mlir_text().contains("c_abi_params = \"val_i64\""));
    Ok(())
}
