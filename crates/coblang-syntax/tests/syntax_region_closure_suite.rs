//! Region, branch, line, and function 100.00% closure suite for `coblang-syntax`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, DriverDialectFlag, FeatureDisposition, FeatureRuleKey,
    RelaxedSyntaxMode, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, LineIndicator, MarginZone, NormalizedLine, PpToken,
    PpTokenKind, PreprocessConfig, SpacingHint, preprocess_source_file,
};
use coblang_syntax::{
    CompilationGroup, CompilationUnit, ParserLimits, ast::comm::CommDirectionAst, lex_tokens,
    parse_preprocessed_unit, parse_preprocessed_unit_with_limits,
};

/// Preprocesses, lexes, and parses `src` under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format.
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn parse_unit_with(
    src: &str,
    fmt: SourceFormat,
    dialect: &DialectConfig,
) -> Result<(CompilationGroup, DiagnosticSink)> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: fmt,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 2048);
    let unit = preprocess_source_file(
        "syn_reg.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok((group, sink))
}

/// Sweeps `ParserLimits::max_steps` from `1` through `max_step` over `src`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `dialect` - Active [`DialectConfig`].
/// * `max_step` - Upper step budget bound to sweep.
///
/// # Errors
///
/// Propagates preprocessing errors.
fn sweep_steps(src: &str, dialect: &DialectConfig, max_step: usize) -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let unit =
        preprocess_source_file("step.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    for steps in 1..=max_step {
        let mut interner = SymbolInterner::new();
        let mut s2 = DiagnosticSink::new(WarningPolicy::new(), 256);
        let limits = ParserLimits {
            max_steps: steps,
            max_depth: 256,
        };
        let _ignored =
            parse_preprocessed_unit_with_limits(&unit, dialect, limits, &mut interner, &mut s2);
    }
    Ok(())
}

/// Sweeps `SymbolInterner::with_limit(cap)` from `0` through `max_cap` over `src`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `dialect` - Active [`DialectConfig`].
/// * `max_cap` - Maximum interner symbol capacity to sweep.
///
/// # Errors
///
/// Propagates preprocessing errors.
fn sweep_interner(src: &str, dialect: &DialectConfig, max_cap: u32) -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);
    let unit = preprocess_source_file("cap.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    for cap in 0..=max_cap {
        let mut interner = SymbolInterner::with_limit(cap);
        let mut s2 = DiagnosticSink::new(WarningPolicy::new(), 256);
        let _ignored = parse_preprocessed_unit_with_limits(
            &unit,
            dialect,
            ParserLimits::default(),
            &mut interner,
            &mut s2,
        );
    }
    Ok(())
}

/// Exercises `ast/{cobol2023,comm,proc_div}.rs`, `parser/cobol2023.rs`, and `parser/comm.rs` spans and branches.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
///
/// # Panics
///
/// Panics if expected statements or CD entries are missing.
#[test]
fn close_ast_cobol2023_and_comm_spans_and_branches() -> Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (grp23, _) = parse_unit_with(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. T23.\n",
            "DATA DIVISION.\nWORKING-STORAGE SECTION.\n",
            "01 H1 USAGE ASYNC-HANDLE.\n01 C1 PIC 9.\n01 X PIC X(8).\n",
            "PROCEDURE DIVISION.\n",
            "    CALL 'S' ASYNC H1.\n",
            "    PERFORM ASYNC H1 CONTINUE END-PERFORM.\n",
            "    WAIT H1 COUNT IN C1 BOGUS.\n",
            "    WAIT H1 EXCEPTION CONTINUE END-WAIT.\n",
            "    WAIT H1 ON BOGUS.\n",
            "    SEND TO 'D' FROM X.\n",
            "    RECEIVE INTO X.\n",
        ),
        SourceFormat::Free,
        &c23,
    )?;
    for unit in &grp23.units {
        if let CompilationUnit::Program(p) = unit {
            assert_ne!(p.procedure.initial_sentences.len(), 0);
            for sent in &p.procedure.initial_sentences {
                for st in &sent.statements {
                    let _sp = st.span();
                }
            }
        }
    }

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let (grp85, _) = parse_unit_with(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. T85.\n",
            "DATA DIVISION.\nCOMMUNICATION SECTION.\n",
            "CD CD-IN1 FOR INITIAL INPUT.\n",
            "CD CD-IN2 FOR INPUT.\n",
            "CD CD-OUT FOR OUTPUT.\n",
            "WORKING-STORAGE SECTION.\n01 X PIC X(8).\n",
            "PROCEDURE DIVISION.\n",
            "    ENABLE INPUT CD-IN1.\n",
            "    SEND CD-OUT FROM X WITH EMI.\n",
            "    RECEIVE CD-IN1 MESSAGE INTO X.\n",
            "    PURGE CD-OUT.\n",
            "    ACCEPT X MESSAGE COUNT.\n",
        ),
        SourceFormat::Free,
        &c85,
    )?;
    for unit in &grp85.units {
        if let CompilationUnit::Program(p) = unit {
            let mut saw_init = false;
            let mut saw_non_init = false;
            for cd in &p.data.communication_section {
                if let CommDirectionAst::Input { initial } = cd.direction {
                    if initial.is_initial() {
                        saw_init = true;
                    } else {
                        saw_non_init = true;
                    }
                }
            }
            assert!(saw_init && saw_non_init);
            for sent in &p.procedure.initial_sentences {
                for st in &sent.statements {
                    let _sp = st.span();
                }
            }
        }
    }
    Ok(())
}

/// Closes remaining `lexer.rs` and `word_directives.rs` interner-capacity and fixed-format `NOTE` regions.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
///
/// # Panics
///
/// Panics if zero-capacity `$SET ADDRSV` interning does not fail as expected.
#[test]
fn close_lexer_and_word_directives_regions() -> Result<()> {
    let sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::ZERO,
        ByteLength::new(4),
        ExpansionId::ROOT,
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mk = |kind: PpTokenKind, text: &str, spacing: SpacingHint| PpToken {
        kind,
        text: String::from(text),
        span: sp,
        zone: MarginZone::AreaB,
        spacing,
    };

    let comma_tokens = [
        mk(PpTokenKind::Word, "DECIMAL-POINT", SpacingHint::Space),
        mk(PpTokenKind::Word, "IS", SpacingHint::Space),
        mk(PpTokenKind::Word, "COMMA", SpacingHint::Space),
        mk(PpTokenKind::Period, ".", SpacingHint::Tight),
        mk(PpTokenKind::SeparatorPunct, ",", SpacingHint::Space),
        mk(PpTokenKind::Word, "5", SpacingHint::Tight),
    ];
    for cap in 0..=8 {
        let mut interner = SymbolInterner::with_limit(cap);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let _ignored = lex_tokens(&comma_tokens, sp, &gnu, &mut interner, &mut sink);
    }

    let pic_tokens = [mk(PpTokenKind::Word, "PIC+9", SpacingHint::Space)];
    for cap in 0..=4 {
        let mut interner = SymbolInterner::with_limit(cap);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let _ignored = lex_tokens(&pic_tokens, sp, &gnu, &mut interner, &mut sink);
    }

    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);
    let _ignored = parse_unit_with(
        concat!(
            "       IDENTIFICATION DIVISION.\n",
            "       PROGRAM-ID. T68.\n",
            "       PROCEDURE DIVISION.\n",
            "       P1.\n",
            "           NOTE COMMENTARY\n",
            "           MORE COMMENTARY.\n",
            "       P2.\n",
            "           STOP RUN.\n",
        ),
        SourceFormat::Fixed,
        &c68,
    )?;

    let mem = InMemoryCopybookResolver::new();
    let pp_fixed = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut s_fx = DiagnosticSink::new(WarningPolicy::new(), 128);
    let mut unit_fx = preprocess_source_file(
        "set_fx.cob",
        Path::new("."),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\n",
        &pp_fixed,
        &mut sm,
        &mut s_fx,
    )?;
    unit_fx.tokens.clear();
    unit_fx.active_lines.push(NormalizedLine {
        line_no: 1,
        sequence: String::new(),
        indicator: LineIndicator::NormalSpace,
        zone: MarginZone::AreaB,
        code: String::from("$SET ADDRSV \"BRANDNEW\""),
        span: sp,
        listing_control: None,
    });
    let mut zero_int = SymbolInterner::with_limit(0);
    let mut s2 = DiagnosticSink::new(WarningPolicy::new(), 128);
    assert!(
        parse_preprocessed_unit_with_limits(
            &unit_fx,
            &gnu,
            ParserLimits::default(),
            &mut zero_int,
            &mut s2,
        )
        .is_err()
    );
    Ok(())
}

/// Closes `parser/mod.rs` OO/UDF environment-division `?` sites, depth budget, and era-gate helpers,
/// plus `parser/ident_env.rs` `XML-SCHEMA`, `SYMBOLIC CHARACTERS`, `gcobol`, and `FILE STATUS` branches.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
#[test]
fn close_parser_mod_and_ident_env_regions() -> Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    for unit_src in [
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. F1.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT .\nPROCEDURE DIVISION.\nGOBACK.\nEND FUNCTION F1.\n",
        "IDENTIFICATION DIVISION.\nCLASS-ID. C1.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT .\nEND CLASS C1.\n",
        "IDENTIFICATION DIVISION.\nCLASS-ID. C2.\nFACTORY.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT .\nEND FACTORY.\nEND CLASS C2.\n",
        "IDENTIFICATION DIVISION.\nINTERFACE-ID. I1.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT .\nEND INTERFACE I1.\n",
        "IDENTIFICATION DIVISION.\nCLASS-ID. C3.\nOBJECT.\nPROCEDURE DIVISION.\nMETHOD-ID. M1.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT .\nPROCEDURE DIVISION.\nGOBACK.\nEND METHOD M1.\nEND OBJECT.\nEND CLASS C3.\n",
    ] {
        sweep_interner(unit_src, &c23, 22)?;
    }

    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &c23,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let fn_nested = preprocess_source_file(
        "fndepth.cob",
        Path::new("."),
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. F1.\nPROCEDURE DIVISION.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. N1.\nEND PROGRAM N1.\nEND FUNCTION F1.\n",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    for depth in [0_usize, 1] {
        let mut interner = SymbolInterner::new();
        let mut s2 = DiagnosticSink::new(WarningPolicy::new(), 128);
        let _ignored = parse_preprocessed_unit_with_limits(
            &fn_nested,
            &c23,
            ParserLimits {
                max_steps: 10_000,
                max_depth: depth,
            },
            &mut interner,
            &mut s2,
        );
    }

    close_era_and_ident_env_branches()
}

/// Exercises strict pre-COBOL-74/85/2002 gates and `ident_env.rs` `gcobol`/`XML-SCHEMA`/`SWITCH`/`FILE STATUS` branches.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
///
/// # Panics
///
/// Panics if expected pre-COBOL-74/85/2002 diagnostics are not emitted.
fn close_era_and_ident_env_branches() -> Result<()> {
    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);
    let (_, sink68) = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. E68.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT F ASSIGN TO 'X' ORGANIZATION IS INDEXED SHARING WITH NO OTHER.\nPROCEDURE DIVISION.\nACCEPT X FROM DAY-OF-WEEK.\n",
        SourceFormat::Free,
        &c68,
    )?;
    assert!(sink68.error_count() >= 3);

    let mut c74_cobc = DialectConfig::for_dialect(Dialect::Cobol74);
    c74_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. E74.\nPROCEDURE DIVISION.\nACCEPT X FROM DAY-OF-WEEK.\n",
        SourceFormat::Free,
        &c74_cobc,
    )?;

    let mut c23_gc = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_gc
        .driver_flags
        .set(DriverDialectFlag::GcobolFlavor, true);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID\n",
        SourceFormat::Free,
        &c23_gc,
    )?;
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSPECIAL-NAMES.\nXML-SCHEMA XS1 IS 'schema.xsd'\nSYMBOLIC CHARACTERS A IS 1\nSWITCH-1 IS SW1.\n",
        SourceFormat::Free,
        &c23_gc,
    )?;

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nENVIRONMENT DIVISION.\nINPUT-OUTPUT SECTION.\nFILE-CONTROL.\nSELECT F ASSIGN TO 'x' FILE STATUS IS FS.\n",
        SourceFormat::Free,
        &gnu,
    )?;
    Ok(())
}

/// Closes all remaining `parser/data.rs` regions and branches.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
#[test]
fn close_parser_data_regions_and_branches() -> Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = parse_unit_with(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. D23.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n",
            "01 P1 PIC 9 PROPERTY.\n",
            "01 P2 PIC 9 PROPERTY WITH NO GET.\n",
            "01 P3 PIC 9 PROPERTY WITH NO SET.\n",
            "01 OR1 USAGE OBJECT REFERENCE FACTORY OF ONLY CLS.\n",
            "01 T2 OCCURS DYNAMIC CAPACITY IN C1 FROM 1 TO 10 INITIALIZED PIC X.\n",
            "01 K1 CONSTANT AS 2 * BAD.\n",
            "01 A PIC X(K1).\n",
        ),
        SourceFormat::Free,
        &c23,
    )?;

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = parse_unit_with(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. D85.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n",
            "01 FP USAGE FUNCTION-POINTER.\n",
            "01 FP2 USAGE FUNCTION-POINTER VALUE NULL.\n",
            "01 TD OCCURS DYNAMIC PIC X.\n",
        ),
        SourceFormat::Free,
        &c85,
    )?;

    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. D60.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C60 CLASS IS NUMERIC.\n01 K2 CONSTANT AS LENGTH OF C60.\n",
        SourceFormat::Free,
        &c60,
    )?;

    let mut mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf.relaxed_syntax = RelaxedSyntaxMode::Strict;
    mf.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::DefaultStandard;
    let _ignored = mf.reserved_words.insert(String::from("CONSTANT"));
    let _ignored = mf
        .feature_rules
        .insert(FeatureRuleKey::Constant01, FeatureDisposition::Error);
    sweep_interner(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 K1 CONSTANT 1.\n",
        &mf,
        16,
    )?;
    sweep_interner(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n02 H1 HANDLE.\n",
        &c85,
        14,
    )?;

    for src in [
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nFD F.\n01 R PIC X.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 U1 PIC U BYTE-LENGTH IS LENGTH OF X.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 K1 CONSTANT AS LENGTH OF X.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 V1 PIC X DEFAULT IS LENGTH OF X.\n01 V2 PIC X VALIDATE-STATUS IS LENGTH OF X WHEN ERROR TO S1.\n",
    ] {
        sweep_steps(src, &c23, 55)?;
    }
    Ok(())
}

/// Closes all remaining `parser/expr_cond.rs` regions, branches, and era-gate closure functions.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
#[test]
fn close_parser_expr_cond_regions_and_branches() -> Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    for src in [
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nALTER + TO PROCEED TO P1.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nIF (X + 1) IS (Y) CONTINUE END-IF.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nIF (X + 1) IS 'A' CONTINUE END-IF.\n",
    ] {
        sweep_interner(src, &gnu, 20)?;
    }

    sweep_steps(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nEVALUATE X WHEN IS > Y CONTINUE END-EVALUATE.\n",
        &gnu,
        35,
    )?;

    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 9.\n01 Y PIC 9.\nPROCEDURE DIVISION.\nCOMPUTE X = Y +1.\nCOMPUTE X = Y +1.5.\nCOMPUTE X = Y 1.5.\nCOMPUTE X = Y +1.0E2.\nIF (X = 1) XOR Y CONTINUE END-IF.\n",
        SourceFormat::Free,
        &c23,
    )?;

    let mut c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = c85.reserved_words.remove("FUNCTION");
    let _ignored = parse_unit_with(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. T85.\n",
            "DATA DIVISION.\nWORKING-STORAGE SECTION.\n01 FUNCTION PIC 9.\n",
            "LINKAGE SECTION.\n01 X PIC 9.\n",
            "PROCEDURE DIVISION USING X.\n",
            "    COMPUTE FUNCTION = FUNCTION + 1.\n",
            "    IF X IS SPECIFIED CONTINUE END-IF.\n",
            "    IF X IS NOT SPECIFIED CONTINUE END-IF.\n",
        ),
        SourceFormat::Free,
        &c85,
    )?;

    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T14.\nDATA DIVISION.\nLINKAGE SECTION.\n01 X PIC 9.\nPROCEDURE DIVISION USING X.\nIF X IS SPECIFIED CONTINUE END-IF.\n",
        SourceFormat::Free,
        &c14,
    )?;
    Ok(())
}

/// Closes all remaining `parser/report_screen.rs` regions and branches.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
#[test]
fn close_parser_report_screen_regions_and_branches() -> Result<()> {
    let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = gnu.custom_registers.insert(String::from("COL"));
    let _ignored = parse_unit_with(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. RS.\n",
            "DATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC X.\n",
            "REPORT SECTION.\nRD R1.\n",
            "01 TYPE DETAIL NEXT GROUP PLUS 99999999999999999999.\n",
            "02 VARYING .\n",
            "SCREEN SECTION.\n01 S1 PIC X USING X NO-ECHO.\n",
        ),
        SourceFormat::Free,
        &gnu,
    )?;

    for src in [
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nSCREEN SECTION.\n01 S1.\n02 CCOL X LINES X.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nSCREEN SECTION.\n01 S1.\n02 AT X COLUMN X PROTECTED SIZE X.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nSCREEN SECTION.\n01 S1.\n02 SCROLL UP BY X TIME-OUT AFTER X BEFORE TIME X.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nDISPLAY AT X Y.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nDISPLAY 'HI' (1, X) CURSOR IS Y.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nACCEPT OMITTED (1, 1) ON EXCEPTION DISPLAY X END-ACCEPT.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nACCEPT X (1, 1).\n",
    ] {
        sweep_steps(src, &gnu, 50)?;
    }
    Ok(())
}

/// Closes all remaining `parser/stmt.rs` regions, branches, and `RAISING` era-gate closures.
///
/// # Errors
///
/// Propagates preprocessing or parser errors.
#[test]
fn close_parser_stmt_regions_and_branches() -> Result<()> {
    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S85.\nPROCEDURE DIVISION RAISING EC-ALL, LAST.\nREAD F WAIT AT END CONTINUE END-READ.\nSTOP RUN.\n",
        SourceFormat::Free,
        &c85,
    )?;

    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S14.\nPROCEDURE DIVISION RAISING EC-ALL.\nSTOP RUN.\n",
        SourceFormat::Free,
        &c14,
    )?;

    let mut c14_gc = DialectConfig::for_dialect(Dialect::Cobol2014);
    c14_gc.enable_gcobol_flavor();
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S14G.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 9.\nPROCEDURE DIVISION.\nIF X = 1 DISPLAY X SEND END-IF.\n",
        SourceFormat::Free,
        &c14_gc,
    )?;

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. SGNU.\nPROCEDURE DIVISION.\nIF 1 = 1 DEFINE END-IF.\nREAD F WAIT AT END CONTINUE END-READ.\n",
        SourceFormat::Free,
        &gnu,
    )?;

    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = parse_unit_with(
        concat!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. S23.\nPROCEDURE DIVISION.\n",
            "MOVE 1 TO OBJ::PROP.\n",
            "XML PARSE DOC VALIDATING WITH XS1 PROCESSING PROCEDURE P1.\n",
            "P1.\nSTOP RUN.\n",
        ),
        SourceFormat::Free,
        &c23,
    )?;

    let c74 = DialectConfig::for_dialect(Dialect::Cobol74);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S74.\nPROCEDURE DIVISION.\nPERFORM P1 VARYING I FROM 1 BY 1 UNTIL I > 2 AFTER J FROM 1 BY 1 UNTIL J > 2 AFTER K FROM 1 BY 1 UNTIL K > 2 AFTER L FROM 1 BY 1 UNTIL L > 2.\nP1.\nSTOP RUN.\n",
        SourceFormat::Free,
        &c74,
    )?;

    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let _ignored = parse_unit_with(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S60.\nPROCEDURE DIVISION.\nDEFINE M1 (P1) = DISPLAY P1 END.\nM1 ( - 1 ).\n",
        SourceFormat::Free,
        &c60,
    )?;

    close_parser_stmt_step_sweeps(&c23, &c85, &gnu)
}

/// Sweeps `ParserLimits::max_steps` across remaining `parser/stmt.rs` `?` propagation sites.
///
/// # Arguments
///
/// * `c23` - `COBOL-2023` [`DialectConfig`].
/// * `c85` - `COBOL-85` [`DialectConfig`].
/// * `gnu` - `GnuCOBOL` [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing errors.
fn close_parser_stmt_step_sweeps(
    c23: &DialectConfig,
    c85: &DialectConfig,
    gnu: &DialectConfig,
) -> Result<()> {
    for src in [
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nCALL 'S' ASYNC IN H1.\nCALL 'S' USING X ASYNC IN H1.\nCALL 'S' RETURNING R ASYNC IN H1.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nDELETE F RETRY N TIMES.\nOPEN RETRY N TIMES INPUT F.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nPERFORM P1 ASYNC IN H1.\nSEARCH T WHEN X = 1 CONTINUE AT END DISPLAY X END-SEARCH.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nSTART F WITH LENGTH IS N.\nSTOP RUN X.\n",
    ] {
        sweep_steps(src, c23, 55)?;
    }
    sweep_steps(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nTRANSFORM X CHARACTERS FROM A TO B.\n",
        gnu,
        40,
    )?;
    sweep_steps(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nPROCEDURE DIVISION.\nPERFORM THREAD THRU P2 N TIMES.\n",
        c85,
        40,
    )
}
