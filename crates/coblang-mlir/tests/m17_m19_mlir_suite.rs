//! End-to-end HIR -> `cobol` MLIR -> verifier -> `llvm` MLIR lowering and unit coverage suite
//! for Milestone M17 (`NATIONAL` UTF-16, `UTF-8`, `-finternal-ebcdic`), Milestone M18
//! (`REPORT SECTION` Report Writer), and Milestone M19 (`SCREEN SECTION` TUI).

#![forbid(unsafe_code)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileId,
    OptimizationLevel, ReportId, Result, ScaleFactor, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, InternalCharsetMode, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{
    BlankZeroSpec, HirConstValue, HirDecimalSign, HirFigurative, HirGroupIndicateMode,
    HirInternalCharset, HirM18Stmt, HirM19Stmt, HirProgramFormatting, HirReportColAlign,
    HirReportColSpec, HirReportElemPlan, HirReportFormatterKind, HirReportGroupPlan,
    HirReportGroupRole, HirReportNodePlan, HirReportPresentKind, HirReportSourceKind,
    HirScreenDisplayItem, HirScreenOverrides, HirStmt, HirType, JustifiedSpec, NumericSignSpec,
    ResolvedHirModule,
};
use coblang_mlir::lower_m17::{
    char_width_for_hir_type, const_to_decimal_ascii_m17, const_to_display_bytes_m17,
    encode_default_m17_category_bytes, figurative_single_byte_m17, requires_formatted_display_push,
    single_byte_figuratives_for_fmt,
};
use coblang_mlir::ops::CharByteWidth;
use coblang_mlir::storage_init::make_runtime_field_spec;
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Parses and lowers `src` into `(ResolvedHirModule, SourceMap, SymbolInterner)` under `dcfg`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns `Err(SourceMap, SymbolInterner))` when validation, decoding, or execution fails.
fn compile_to_hir(
    src: &str,
    dcfg: &DialectConfig,
) -> Result<(ResolvedHirModule, SourceMap, SymbolInterner)> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let unit = preprocess_source_file(
        "m17_19_mlir.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, dcfg, &mut interner, &mut sink)?;
    Ok((hir, sm, interner))
}

/// Lowers `(hir, sm, interner)` through `cobol` MLIR -> Verifier -> `llvm` MLIR text.
///
/// # Arguments
///
/// * `hir` - Resolved HIR module.
/// * `sm` - Populated [`SourceMap`].
/// * `interner` - Populated [`SymbolInterner`].
///
/// # Errors
///
/// Returns `CoblangError` if `lower_hir_to_cobol_mlir`, `lower_cobol_to_llvm_mlir` or a downstream fallible operation fails.
fn lower_hir_all_the_way(
    hir: &ResolvedHirModule,
    sm: &SourceMap,
    interner: &SymbolInterner,
) -> Result<String> {
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, hir, sm, interner)?;
    let lowered = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    Ok(lowered.as_module().as_operation().to_string())
}

/// Builds an EBCDIC [`HirProgramFormatting`] descriptor for M17 helper tests.
fn ebcdic_fmt() -> HirProgramFormatting {
    HirProgramFormatting {
        internal_charset: HirInternalCharset::Ebcdic,
        ..HirProgramFormatting::default()
    }
}

/// Exercises `lower_m17` pure helper functions across `Ascii` and `Ebcdic` modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_unit_helpers_and_figuratives() -> Result<()> {
    let nat_ty = HirType::National {
        char_len: 2,
        justified: JustifiedSpec::Left,
    };
    let ned_ty = HirType::NationalEdited {
        edit_ops: Vec::new(),
        char_len: 2,
    };
    let u8_ty = HirType::Utf8 { byte_len: 4 };
    let alp_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let z_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };

    assert_eq!(
        char_width_for_hir_type(std::hint::black_box(&nat_ty)),
        CharByteWidth::Utf16TwoByte
    );
    assert_eq!(
        char_width_for_hir_type(std::hint::black_box(&ned_ty)),
        CharByteWidth::Utf16TwoByte
    );
    assert_eq!(
        char_width_for_hir_type(std::hint::black_box(&u8_ty)),
        CharByteWidth::Utf8Variable
    );
    assert_eq!(
        char_width_for_hir_type(std::hint::black_box(&alp_ty)),
        CharByteWidth::SingleByte
    );

    let asc_fmt = HirProgramFormatting::default();
    let ebc_fmt = ebcdic_fmt();
    assert_eq!(single_byte_figuratives_for_fmt(asc_fmt), (b' ', b'0', b'"'));
    assert_eq!(single_byte_figuratives_for_fmt(ebc_fmt), (0x40, 0xF0, 0x7F));
    assert!(!requires_formatted_display_push(&alp_ty, asc_fmt));
    assert!(!requires_formatted_display_push(&u8_ty, asc_fmt));
    assert!(requires_formatted_display_push(&nat_ty, asc_fmt));
    assert!(requires_formatted_display_push(&z_ty, asc_fmt));
    assert!(requires_formatted_display_push(&alp_ty, ebc_fmt));

    let mut buf4 = [0_u8; 4];
    assert!(encode_default_m17_category_bytes(
        &mut buf4,
        &make_runtime_field_spec(nat_ty, asc_fmt).desc
    ));
    assert!(encode_default_m17_category_bytes(
        &mut buf4,
        &make_runtime_field_spec(ned_ty, asc_fmt).desc
    ));
    assert!(encode_default_m17_category_bytes(
        &mut buf4,
        &make_runtime_field_spec(u8_ty, asc_fmt).desc
    ));
    assert!(!encode_default_m17_category_bytes(
        &mut buf4,
        &make_runtime_field_spec(alp_ty, asc_fmt).desc
    ));

    for fmt in [asc_fmt, ebc_fmt] {
        for uni in [false, true] {
            for fig in [
                HirFigurative::Zero,
                HirFigurative::Space,
                HirFigurative::HighValue,
                HirFigurative::LowValue,
                HirFigurative::Null,
                HirFigurative::Quote,
                HirFigurative::All(vec![b'X']),
                HirFigurative::All(vec![b'X', b'Y']),
            ] {
                let _ignored = figurative_single_byte_m17(&fig, fmt, uni);
            }
        }
    }
    Ok(())
}

/// Exercises `const_to_display_bytes_m17` across all `HirConstValue` variants in `Ascii` and `Ebcdic`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_const_to_display_bytes_all_variants() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_num = interner.intern("42")?;
    let sym_flt = interner.intern("1.5E1")?;
    for fmt in [HirProgramFormatting::default(), ebcdic_fmt()] {
        for cv in [
            HirConstValue::Bytes(vec![0xF1, 0xF2]),
            HirConstValue::NationalBytes(vec![0, b'1', 0, b'2']),
            HirConstValue::Utf8Bytes(b"12".to_vec()),
            HirConstValue::Figurative(HirFigurative::Space),
            HirConstValue::Figurative(HirFigurative::Zero),
            HirConstValue::Figurative(HirFigurative::Quote),
            HirConstValue::Figurative(HirFigurative::HighValue),
            HirConstValue::Figurative(HirFigurative::LowValue),
            HirConstValue::Figurative(HirFigurative::Null),
            HirConstValue::Figurative(HirFigurative::All(vec![0xC1])),
            HirConstValue::Decimal {
                text: sym_num,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            HirConstValue::Float(sym_flt),
        ] {
            assert_ne!(const_to_display_bytes_m17(&cv, fmt, &interner), []);
        }
    }
    Ok(())
}

/// Exercises `const_to_decimal_ascii_m17` across all valid and invalid `HirConstValue` arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_const_to_decimal_ascii_all_variants() -> Result<()> {
    let sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let sym_num = interner.intern("42")?;
    let sym_flt = interner.intern("1.5E1")?;
    let sym_bad_flt = interner.intern("NOT_A_FLOAT")?;
    let span = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let asc = HirProgramFormatting::default();
    let ebc = ebcdic_fmt();

    assert_eq!(
        const_to_decimal_ascii_m17(
            &HirConstValue::Figurative(HirFigurative::Zero),
            asc,
            span,
            &sm,
            &interner,
        )?,
        "0"
    );
    assert_eq!(
        const_to_decimal_ascii_m17(
            &HirConstValue::Decimal {
                text: sym_num,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            asc,
            span,
            &sm,
            &interner,
        )?,
        "42"
    );
    assert_ne!(
        const_to_decimal_ascii_m17(&HirConstValue::Float(sym_flt), asc, span, &sm, &interner)?,
        ""
    );
    assert!(
        const_to_decimal_ascii_m17(
            &HirConstValue::Float(sym_bad_flt),
            asc,
            span,
            &sm,
            &interner
        )
        .is_err()
    );
    for (cv, fmt, exp) in [
        (HirConstValue::Bytes(b"12".to_vec()), asc, "12"),
        (HirConstValue::Bytes(vec![0xF1, 0xF2]), ebc, "12"),
        (HirConstValue::NationalBytes(vec![0, b'7']), asc, "7"),
        (HirConstValue::Utf8Bytes(b"89".to_vec()), asc, "89"),
    ] {
        assert_eq!(
            const_to_decimal_ascii_m17(&cv, fmt, span, &sm, &interner)?,
            exp
        );
    }
    assert!(
        const_to_decimal_ascii_m17(
            &HirConstValue::Figurative(HirFigurative::Space),
            asc,
            span,
            &sm,
            &interner,
        )
        .is_err()
    );
    Ok(())
}

/// COBOL fixture exercising M17 `NATIONAL`, `UTF-8`, refmod (`1`-arg and `2`-arg), `DISPLAY`, and EBCDIC transcoding.
const M17_MLIR_SRC: &str = r#"
>>TURN EC-BOUND-REF-MOD CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. M17-MLIR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-NAT PIC N(4) VALUE N"ABCD".
01 WS-NAT-DEF PIC N(2).
01 WS-NED PIC N/N.
01 WS-U8 PIC U(4) VALUE U"WXYZ".
01 WS-U8-DEF PIC U(2).
01 WS-PLAIN PIC X(4) VALUE "EFGH".
01 WS-Z PIC 99 VALUE 12.
PROCEDURE DIVISION.
    MOVE N"AB" TO WS-NAT-DEF.
    MOVE U"CD" TO WS-U8-DEF.
    MOVE WS-NAT(2:) TO WS-NAT-DEF.
    MOVE WS-NAT(1:2) TO WS-NED.
    MOVE WS-NED(1:) TO WS-NAT-DEF.
    MOVE WS-U8(2:2) TO WS-U8-DEF.
    MOVE WS-PLAIN(2:) TO WS-PLAIN(1:2).
    INSPECT WS-NAT REPLACING ALL SPACE BY ZERO.
    DISPLAY "HI" WS-PLAIN WS-NAT WS-U8 WS-Z SPACE ZERO QUOTE.
    STOP RUN.
"#;

/// Compiles M17 `NATIONAL`, `UTF-8`, and `-finternal-ebcdic` programs all the way to LLVM-dialect IR.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m17_e2e_national_utf8_and_ebcdic_to_llvm() -> Result<()> {
    let asc = DialectConfig::for_dialect(Dialect::Gnu);
    let (hir_a, sm_a, int_a) = compile_to_hir(M17_MLIR_SRC, &asc)?;
    let ir_a = lower_hir_all_the_way(&hir_a, &sm_a, &int_a)?;
    assert!(ir_a.contains("llvm.func"));

    let mut ebc = DialectConfig::for_dialect(Dialect::Gnu);
    ebc.internal_charset = InternalCharsetMode::Ebcdic;
    let (hir_e, sm_e, int_e) = compile_to_hir(M17_MLIR_SRC, &ebc)?;
    let ir_e = lower_hir_all_the_way(&hir_e, &sm_e, &int_e)?;
    assert!(ir_e.contains("llvm.func"));
    Ok(())
}

/// Comprehensive Report Writer fixture covering all roles, `LINE`/`NEXT GROUP`/`COL`/`PRESENT`/`OCCURS`/`SUM`/`SOURCE` variants.
const M18_MLIR_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M18-MLIR.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO "r1.out".
    SELECT F2 ASSIGN TO DYNAMIC WS-PATH.
DATA DIVISION.
FILE SECTION.
FD F1 REPORT IS R1.
FD F2 REPORT IS R2.
WORKING-STORAGE SECTION.
01 WS-PATH PIC X(10) VALUE "r2.out".
01 WS-CODE PIC XX VALUE "C2".
01 WS-COLS PIC 999 VALUE 80.
01 WS-CNT PIC 9 VALUE 2.
01 WS-C1 PIC XX VALUE "AA".
01 WS-C2 PIC XX VALUE "BB".
01 WS-N PIC 99 VALUE 7.
01 WS-X PIC X(4) VALUE "TEXT".
REPORT SECTION.
RD R1
    CODE IS "C1"
    CONTROLS ARE FINAL, WS-C1, WS-C2
    PAGE LIMIT IS 40 LINES, WS-COLS COLUMNS
    HEADING 1 FIRST DETAIL 3 LAST DETAIL 30 FOOTING 35.
01 G-RH TYPE IS RH LINE 1 NEXT GROUP NEXT PAGE.
   02 COL CENTER 20 VALUE "REPORT HDR".
01 G-PH TYPE IS PH LINE 2.
   02 COL LEFT 1 PIC Z9 SOURCE PAGE-COUNTER.
   02 COL RIGHT 40 PIC Z9 SOURCE LINE-COUNTER.
01 G-CHF TYPE IS CH FINAL LINE PLUS 1 NEXT GROUP IS 5.
   02 COL 1 VALUE "CHF".
01 G-CH1 TYPE IS CH WS-C1 LINE PLUS 1 NEXT GROUP IS PLUS 1.
   02 COL 1 PIC XX SOURCE WS-C1.
01 G-DE TYPE IS DETAIL LINE PLUS 1 PRESENT WHEN WS-N > 0.
   02 COL 1 PIC XX SOURCE WS-C1 GROUP INDICATE.
   02 COL + 2 PIC 99 SOURCE WS-N + 1.
   02 COL + 2 PIC X(4) SOURCE FUNCTION UPPER-CASE(WS-X).
   02 COL + 2 VALUE "RAW".
   02 R-WRIT-PIC COL 30, 36 PIC 99.
   02 R-WRIT-ALP COL 45, 50 PIC X(3).
   02 SUB-OCC OCCURS 1 TO 2 TIMES DEPENDING ON WS-CNT STEP 4 VARYING V-IX FROM 1 BY 1.
      03 COL + 1 PIC 99 SOURCE V-IX.
   02 SUB-FIXED OCCURS 2 TIMES.
      03 LINE PLUS 1 COL 1 VALUE "FX".
   02 SUB-WLINE LINE PLUS 1.
      03 COL 1, 10 VALUE "A", "B".
      03 COL 20, 30 PIC XX SOURCE WS-C1.
      03 COL 40 PIC 99 SOURCE WS-N OCCURS 2 TIMES STEP 3.
   02 SUB-GATE ABSENT WHEN WS-N = 99.
      03 COL + 1 VALUE "G1" PRESENT AFTER NEW WS-C1.
      03 COL + 1 VALUE "G2" PRESENT AFTER NEW WS-C1, WS-C2.
01 G-DE-NP TYPE IS DETAIL.
   02 LINE 10 ON NEXT PAGE COL 1 VALUE "NP".
01 G-CF2 TYPE IS CF WS-C2 LINE PLUS 1.
   02 S-SUB PIC 999 SUM WS-N UPON G-DE.
01 G-CF1 TYPE IS CF WS-C1 LINE PLUS 1.
   02 COL 1 PIC 999 SUM S-SUB, WS-N RESET ON FINAL.
01 G-PF TYPE IS PF LINE 36.
   02 COL 1 VALUE "PF".
01 G-RF TYPE IS RF LINE PLUS 1.
   02 COL 1 VALUE "RF".

RD R2 CODE IS WS-CODE.
01 FILLER TYPE IS DETAIL LINE PLUS 1.
   02 COL 1 PIC X(4) SOURCE WS-X.

PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE BEFORE REPORTING G-DE.
P-D.
    IF WS-N = 0
        SUPPRESS PRINTING
    END-IF.
END DECLARATIVES.
P-MAIN.
    INITIATE R1 R2.
    MOVE 12 TO R-WRIT-PIC(1).
    MOVE "ABC" TO R-WRIT-ALP(1).
    GENERATE G-DE.
    GENERATE G-DE-NP.
    GENERATE R1.
    GENERATE R2.
    TERMINATE R1 R2.
    STOP RUN.
"#;

/// Compiles comprehensive M18 Report Writer programs (ASCII & EBCDIC) all the way to LLVM-dialect IR.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m18_e2e_report_writer_all_roles_and_clauses_to_llvm() -> Result<()> {
    let asc = DialectConfig::for_dialect(Dialect::Gnu);
    let (hir_a, sm_a, int_a) = compile_to_hir(M18_MLIR_SRC, &asc)?;
    let ir_a = lower_hir_all_the_way(&hir_a, &sm_a, &int_a)?;
    assert!(ir_a.contains("coblang_rt_report_init_schema"));

    let mut ebc = DialectConfig::for_dialect(Dialect::Gnu);
    ebc.internal_charset = InternalCharsetMode::Ebcdic;
    let (hir_e, sm_e, int_e) = compile_to_hir(M18_MLIR_SRC, &ebc)?;
    let ir_e = lower_hir_all_the_way(&hir_e, &sm_e, &int_e)?;
    assert!(ir_e.contains("coblang_rt_report_init_schema"));
    Ok(())
}

/// Comprehensive `SCREEN SECTION` + extended `DISPLAY`/`ACCEPT`/`SET ATTRIBUTE` fixture for `lower_m19`.
const M19_MLIR_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M19-MLIR.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CURSOR IS WS-CUR
    CRT STATUS IS WS-CRT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CUR PIC 9(4) VALUE 0101.
01 WS-CRT PIC 9(4).
01 WS-ROW PIC 99 VALUE 3.
01 WS-COL PIC 99 VALUE 5.
01 WS-CLR PIC 99 VALUE 2.
01 WS-SZ  PIC 99 VALUE 4.
01 WS-SC  PIC 9  VALUE 1.
01 WS-TM  PIC 99 VALUE 5.
01 WS-COFF PIC 99 VALUE 1.
01 WS-PR  PIC X  VALUE ".".
01 WS-ALP PIC X(4) VALUE "ABCD".
01 WS-N   PIC 99 VALUE 12.
01 WS-UCOMP PIC 9(4) USAGE COMP VALUE 7.
01 WS-SCOMP PIC S9(4) USAGE COMP VALUE -7.
01 WS-PACK PIC S9(3) USAGE COMP-3 VALUE -5.
SCREEN SECTION.
01 S-FORM FOREGROUND-COLOR 7 BACKGROUND-COLOR WS-CLR.
   05 S-BARE-GRP.
      10 S-NONE BLANK LINE.
      10 S-LIT LINE 1 COL 1 VALUE "LBL".
      10 S-ALL LINE PLUS 1 COL PLUS 2 PIC X(4) VALUE ALL "*".
      10 S-FR1 LINE MINUS 1 COL MINUS 1 PIC 99 FROM (WS-N + 1).
      10 S-FR2 LINE WS-ROW COL WS-COL PIC X(4) FROM WS-ALP.
      10 S-TO  LINE PLUS WS-ROW COL MINUS WS-COL PIC X(4) TO WS-ALP PROMPT CHARACTER IS "*".
      10 S-US  LINE 4 COL 1 PIC X(4) USING WS-ALP PROMPT CHARACTER IS WS-PR FOREGROUND-COLOR WS-CLR BACKGROUND-COLOR 1.
      10 S-FT1 LINE 5 COL 1 PIC X(4) FROM WS-ALP TO WS-ALP.
      10 S-FT2 LINE 6 COL 1 PIC X(4) FROM WS-ALP TO WS-ALP.
   05 S-COL-GRP COL 2.
      10 S-CG-F VALUE "C".
   05 S-DIR-GRP BLANK SCREEN.
      10 S-DG-F VALUE "D".
01 S-SINGLE LINE 8 COL 1 PIC X(4) USING WS-ALP.
PROCEDURE DIVISION.
    SET S-FORM ATTRIBUTE BLINK ON BELL OFF.
    DISPLAY S-FORM.
    DISPLAY S-FORM AT 0101.
    DISPLAY S-FORM LINE 2 COL 3.
    DISPLAY S-SINGLE AT 0202.
    DISPLAY S-SINGLE LINE 3 COL 4.
    DISPLAY AT 0101 WITH BLANK SCREEN.
    DISPLAY LOW-VALUE AT 0101.
    DISPLAY SPACE AT 0101.
    DISPLAY ALL "=" AT 0101.
    DISPLAY "HELLO" AT 0101 SIZE WS-SZ SCROLL UP WS-SC.
    DISPLAY 42 AT 0101.
    DISPLAY WS-ALP AT 0101.
    DISPLAY WS-ALP AT 0101
        NOT ON EXCEPTION DISPLAY "NOEX"
    END-DISPLAY.
    DISPLAY WS-N AT 0101.
    DISPLAY WS-UCOMP AT 0101.
    DISPLAY WS-SCOMP AT 0101.
    DISPLAY WS-PACK AT 0101.
    DISPLAY FUNCTION UPPER-CASE(WS-ALP) AT 0101.
    DISPLAY (WS-N + 1) AT 0101
        ON EXCEPTION DISPLAY "EX"
        NOT ON EXCEPTION DISPLAY "OK"
    END-DISPLAY.
    ACCEPT S-FORM WITH NO UPDATE TIMEOUT WS-TM CURSOR WS-COFF
        ON EXCEPTION CONTINUE
        NOT ON EXCEPTION CONTINUE
    END-ACCEPT.
    ACCEPT WS-ALP LINE 2 COL 4 WITH UPDATE CURSOR 2.
    ACCEPT OMITTED WITH BELL.
    STOP RUN.
"#;

/// Compiles comprehensive M19 `SCREEN SECTION` & ad-hoc TUI programs all the way to LLVM-dialect IR.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m19_e2e_screen_section_accept_display_and_set_attr_to_llvm() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (mut hir, sm, interner) = compile_to_hir(M19_MLIR_SRC, &gnu)?;
    for p in &mut hir.0.programs {
        for sp in &mut p.screen_plans {
            if let coblang_hir::HirScreenNodePlan::Group(g) = &mut sp.root
                && let Some(coblang_hir::HirScreenNodePlan::Group(sub)) = g.children.first_mut()
                && let Some(coblang_hir::HirScreenNodePlan::Field(f)) = sub.children.get_mut(7)
            {
                f.attr_bits |= 1 << 20;
            }
        }
    }
    let ir = lower_hir_all_the_way(&hir, &sm, &interner)?;
    assert!(ir.contains("coblang_rt_screen_execute_accept"));

    let no_reg_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M19-NOREG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC X(2) VALUE "HI".
PROCEDURE DIVISION.
    DISPLAY WS-A AT 0101.
    ACCEPT WS-A AT 0101.
    STOP RUN.
"#;
    let (mut hir2, sm2, int2) = compile_to_hir(no_reg_src, &gnu)?;
    for p in &mut hir2.0.programs {
        p.screen_special_regs.cob_crt_status_place = None;
    }
    let ir2 = lower_hir_all_the_way(&hir2, &sm2, &int2)?;
    assert!(ir2.contains("coblang_rt_screen_execute_display"));
    Ok(())
}

/// Builds synthetic [`HirReportNodePlan`] nodes exercising `RawBytes`, short `FixedAlpha`, and empty column/source guards.
///
/// # Arguments
///
/// * `sample_place` - Existing [`coblang_hir::HirPlace`] used for `RawBytes` `Place` rendering.
fn make_synthetic_elem_nodes(sample_place: coblang_hir::HirPlace) -> Vec<HirReportNodePlan> {
    let col1 = vec![HirReportColSpec::Relative {
        offset: 1,
        align: HirReportColAlign::Left,
    }];
    let col2 = vec![
        HirReportColSpec::Relative {
            offset: 1,
            align: HirReportColAlign::Left,
        },
        HirReportColSpec::Relative {
            offset: 2,
            align: HirReportColAlign::Left,
        },
    ];
    let mk = |cols, srcs, fmt| {
        HirReportNodePlan::Elementary(HirReportElemPlan {
            name: None,
            line: None,
            columns: cols,
            group_indicate: HirGroupIndicateMode::AlwaysDisplay,
            present_when: HirReportPresentKind::Always,
            occurs: None,
            sources: srcs,
            formatter: fmt,
            clear_place_after_present: None,
        })
    };
    vec![
        mk(
            col1.clone(),
            vec![HirReportSourceKind::SumCounter(0)],
            HirReportFormatterKind::RawBytes,
        ),
        mk(
            col1.clone(),
            vec![HirReportSourceKind::LiteralBytes(b"R".to_vec())],
            HirReportFormatterKind::RawBytes,
        ),
        mk(
            col2.clone(),
            vec![HirReportSourceKind::Place(sample_place.clone())],
            HirReportFormatterKind::RawBytes,
        ),
        mk(
            col2.clone(),
            vec![HirReportSourceKind::Place(sample_place.clone())],
            HirReportFormatterKind::Picture {
                byte_len: 2,
                ty: sample_place.effective_ty.clone(),
            },
        ),
        mk(
            col2,
            vec![HirReportSourceKind::Place(sample_place)],
            HirReportFormatterKind::FixedAlpha {
                width: 2,
                justified: JustifiedSpec::Left,
                space_byte: b' ',
            },
        ),
        mk(
            col1.clone(),
            vec![HirReportSourceKind::LiteralBytes(b"HI".to_vec())],
            HirReportFormatterKind::FixedAlpha {
                width: 6,
                justified: JustifiedSpec::Left,
                space_byte: b' ',
            },
        ),
        mk(
            Vec::new(),
            vec![HirReportSourceKind::LiteralBytes(b"NC".to_vec())],
            HirReportFormatterKind::RawBytes,
        ),
        mk(Vec::new(), Vec::new(), HirReportFormatterKind::RawBytes),
        mk(col1.clone(), Vec::new(), HirReportFormatterKind::RawBytes),
        HirReportNodePlan::Elementary(HirReportElemPlan {
            name: None,
            line: None,
            columns: col1,
            group_indicate: HirGroupIndicateMode::AlwaysDisplay,
            present_when: HirReportPresentKind::AnyAfterNew(vec![0, 1]),
            occurs: Some(coblang_hir::HirReportOccursSpec {
                max_count: 2,
                depending_on: None,
                step_cols: Some(2),
                varying_place: None,
                occurs_byte_stride: 2,
            }),
            sources: vec![HirReportSourceKind::LiteralBytes(b"O".to_vec())],
            formatter: HirReportFormatterKind::RawBytes,
            clear_place_after_present: None,
        }),
    ]
}

/// Mutates a base `ResolvedHirModule` to inject synthetic M18 defensive fallback states.
///
/// # Arguments
///
/// * `hir` - Mutable [`ResolvedHirModule`] to augment.
/// * `ok_span` - Valid [`SourceSpan`] (`FileId(0)`).
fn inject_m18_synthetic_fallbacks(hir: &mut ResolvedHirModule, ok_span: SourceSpan) {
    for prog in &mut hir.0.programs {
        let sample_place = prog
            .screen_special_regs
            .cob_crt_status_place
            .clone()
            .unwrap_or(coblang_hir::HirPlace {
                item: DataItemId::new(0),
                static_offset: ByteOffset::ZERO,
                effective_ty: HirType::Alphanumeric {
                    byte_len: 2,
                    justified: JustifiedSpec::Left,
                },
                subscripts: Vec::new(),
                refmod: None,
                check_mask: coblang_hir::ExceptionCheckMask::NONE,
                span: ok_span,
            });
        for rplan in &mut prog.report_plans {
            rplan.file_name = String::new();
            rplan.page_counter_item = DataItemId::new(99_999);
            if let Some(s0) = rplan.sum_counters.first_mut() {
                s0.backing_item = None;
            }
            if let Some(s1) = rplan.sum_counters.get_mut(1) {
                s1.backing_item = Some(DataItemId::new(99_999));
            }
            rplan.groups.push(HirReportGroupPlan {
                name: None,
                role: HirReportGroupRole::Detail,
                line: None,
                next_group: None,
                present_when: HirReportPresentKind::Not(Box::new(HirReportPresentKind::Always)),
                backing_root_item: Some((sample_place.item, 4)),
                children: make_synthetic_elem_nodes(sample_place.clone()),
            });
            rplan.groups.push(HirReportGroupPlan {
                name: None,
                role: HirReportGroupRole::Detail,
                line: None,
                next_group: None,
                present_when: HirReportPresentKind::Always,
                backing_root_item: Some((DataItemId::new(99_999), 4)),
                children: Vec::new(),
            });
        }
        for st in [
            HirM18Stmt::Initiate {
                reports: vec![(ReportId::new(999), String::from("R999"))],
                site_label: String::from("s:1"),
                span: ok_span,
            },
            HirM18Stmt::GenerateSummary {
                report_id: ReportId::new(999),
                report_name: String::from("R999"),
                site_label: String::from("s:2"),
                span: ok_span,
            },
            HirM18Stmt::GenerateDetail {
                report_id: ReportId::new(999),
                report_name: String::from("R999"),
                group_name: String::from("NO_SUCH"),
                site_label: String::from("s:3"),
                span: ok_span,
            },
            HirM18Stmt::Terminate {
                reports: vec![(ReportId::new(999), String::from("R999"))],
                site_label: String::from("s:4"),
                span: ok_span,
            },
        ] {
            prog.entry_statements.insert(0, HirStmt::M18(Box::new(st)));
        }
    }
}

/// Exercises synthetic HIR defensive fallbacks in `lower_m18` and `lower_m19`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m18_m19_synthetic_hir_defensive_fallbacks() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let base_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M18-M19-SYNTH.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO "s.out".
DATA DIVISION.
FILE SECTION.
FD F1 REPORT IS R1.
WORKING-STORAGE SECTION.
01 WS-N PIC 99 VALUE 1.
REPORT SECTION.
RD R1.
01 D1 TYPE DETAIL LINE 1.
   02 COL 1 PIC 99 SUM WS-N.
   02 COL 5 PIC 99 SUM WS-N.
   02 COL 9 PIC 99 SOURCE PAGE-COUNTER.
SCREEN SECTION.
01 S1 LINE 1 COL 1 VALUE "S".
PROCEDURE DIVISION.
    INITIATE R1.
    GENERATE D1.
    TERMINATE R1.
    DISPLAY S1.
    STOP RUN.
"#;
    let (mut hir, sm, interner) = compile_to_hir(base_src, &gnu)?;
    let ok_span = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    inject_m18_synthetic_fallbacks(&mut hir, ok_span);
    for prog in &mut hir.0.programs {
        prog.entry_statements.insert(
            0,
            HirStmt::M19(Box::new(HirM19Stmt::DisplayScreen {
                items: vec![
                    HirScreenDisplayItem::NamedScreen {
                        screen_id: 999,
                        overrides: HirScreenOverrides::default(),
                    },
                    HirScreenDisplayItem::ExtendedField {
                        expr: Some(coblang_hir::HirExpr::Const {
                            value: HirConstValue::Figurative(HirFigurative::All(Vec::new())),
                            span: ok_span,
                        }),
                        overrides: HirScreenOverrides {
                            fg_color: coblang_hir::HirScreenColorSpec::CombinedBitmask(
                                coblang_hir::HirExpr::Const {
                                    value: HirConstValue::Figurative(HirFigurative::Zero),
                                    span: ok_span,
                                },
                            ),
                            ..HirScreenOverrides::default()
                        },
                    },
                ],
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: ok_span,
            })),
        );
        for sid in [Some(999), None] {
            prog.entry_statements.insert(
                0,
                HirStmt::M19(Box::new(HirM19Stmt::AcceptScreen {
                    screen_id: sid,
                    adhoc_place: None,
                    overrides: Box::new(HirScreenOverrides::default()),
                    on_exception: Vec::new(),
                    not_on_exception: Vec::new(),
                    span: ok_span,
                })),
            );
        }
    }
    let ir = lower_hir_all_the_way(&hir, &sm, &interner)?;
    assert!(ir.contains("llvm.func"));
    Ok(())
}
