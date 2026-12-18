//! Hermetic unit and integration coverage suite for Milestone `10A` (`coblang-pp`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Dialect, ExpansionId, FileId, Result, SourceFormat};
use coblang_diag::dialect_conf::{CopyFoldMode, PartialReplaceLiteralMode, SourceFormatVariant};
use coblang_diag::{
    DiagnosticSink, DialectConfig, FeatureDisposition, SourceMap, WarningGroup, WarningPolicy,
};
use coblang_pp::cdf::{CdfEnv, CdfValue, TurnCheckingState, process_cdf_lines};
use coblang_pp::format::{DebugLinePolicy, LineIndicator, normalize_text};
use coblang_pp::listing::{
    HeaderVisibility, ListingOptions, ListingSymbols, ListingWidth, MIN_LISTING_LINES_PER_PAGE,
    MessageVisibility, emit_preprocessed_source, render_compiler_listing, validate_listing_options,
};
use coblang_pp::pseudo_text::{
    ReplacementPatternKind, ReplacementRule, apply_replacement_rules, parse_replacing_clauses,
    tokenize_normalized_lines,
};
use coblang_pp::replace::apply_replace_statements_with_mode;
use coblang_pp::{
    CopybookResolver, FilesystemCopybookResolver, InMemoryCopybookResolver, PreprocessConfig,
    PreprocessLimits, preprocess_source_file, preprocess_source_file_with_limits,
};

/// Exercises `lib.rs` (`pre_copybooks`, empty/absolute/nested `path`) and `replace.rs` edge cases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn lib_pre_copybooks_and_replace_edge_cases() -> Result<()> {
    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "pre_ok.cpy",
        "pre_ok.cpy",
        "       01 PRE-VAR PIC X.\u{000a}",
    );
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.pre_copybooks = vec![String::from("pre_ok.cpy"), String::from("pre_missing.cpy")];

    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let src = concat!(
        "       IDENTIFICATION DIVISION.\u{000a}",
        "       PROGRAM-ID. P.\u{000a}",
        "       REPLACE == . == BY == . == .\u{000a}",
        "       REPLACE .\u{000a}",
        "       PROCEDURE DIVISION.\u{000a}",
        "           STOP RUN.\u{000a}",
    );

    let host_abs_prog = std::env::temp_dir()
        .join("abs")
        .join("prog.cob")
        .to_string_lossy()
        .into_owned();
    for p in [
        "",
        "/abs/prog.cob",
        host_abs_prog.as_str(),
        "SUB/NEST/prog.cob",
    ] {
        let mut sm = SourceMap::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let unit = preprocess_source_file(
            p,
            Path::new("/tmp/SUB/NEST"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )?;
        assert!(!sink.has_errors());
        assert!(unit.tokens.iter().any(|t| t.text == "PRE-VAR"));
    }

    let mut bad_sm = SourceMap::new();
    let mut bad_sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let bad_src = "       REPLACE TWO WORDS.\u{000a}       REPLACE LAST WORD.\u{000a}";
    let _ignored = preprocess_source_file(
        "b.cob",
        Path::new("."),
        bad_src,
        &pp_cfg,
        &mut bad_sm,
        &mut bad_sink,
    )?;
    assert!(bad_sink.has_errors());

    let fid = bad_sm.add_file(
        String::from("lim.cob"),
        String::from("REPLACE ==A== BY ==B==."),
    )?;
    let lines = normalize_text(
        fid,
        "REPLACE ==A== BY ==B==.\u{000a}",
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut bad_sink,
    );
    let mut zero_exp_sm = SourceMap::with_limits(8, 4096, 0);
    let mut lim_sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let toks = tokenize_normalized_lines(&lines, &mut lim_sink);
    let res = apply_replace_statements_with_mode(
        &toks,
        100,
        PartialReplaceLiteralMode::DefaultOk,
        &mut zero_exp_sm,
        &mut lim_sink,
    );
    assert!(res.is_err());
    Ok(())
}

/// Exercises `FilesystemCopybookResolver`, library fallback warning, fold modes, and nested `COPY`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn copy_filesystem_library_fallback_and_nested_replacing() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("coblang_10a_cpy_{}", std::process::id()));
    let sub_dir = dir.join("SUB");
    let lib_dir = dir.join("MYLIB");
    std::fs::create_dir_all(&sub_dir)?;
    std::fs::create_dir_all(&lib_dir)?;

    std::fs::write(
        dir.join("MixedCase.cpy"),
        "       >>DEFINE FROM_CPY AS 'OK' OVERRIDE\u{000a}       01 :TAG:-ITEM PIC X VALUE FROM_CPY.\u{000a}",
    )?;
    std::fs::write(
        dir.join("outer.cpy"),
        "       COPY 'MixedCase.cpy' REPLACING ==:TAG:== BY ==INNER==.\u{000a}",
    )?;
    std::fs::write(
        dir.join("unterm_inner.cpy"),
        "       COPY 'MixedCase.cpy' REPLACING ==:TAG:== BY ==X==\u{000a}",
    )?;
    std::fs::write(lib_dir.join("inlib.cpy"), "       01 LIB-OK PIC X.\u{000a}")?;

    let mut lib_map = BTreeMap::new();
    lib_map.insert(String::from("MAPPEDLIB"), lib_dir);
    let fs_empty_env = FilesystemCopybookResolver {
        include_dirs: vec![],
        library_dirs: lib_map,
        cob_copy_dir: Some(String::new()),
        extra_extensions: vec![String::from(".inc")],
    };
    let (_, lib_txt) = fs_empty_env.resolve_copybook("inlib.cpy", Some("mappedlib"), &dir)?;
    assert!(lib_txt.contains("LIB-OK"));
    assert!(fs_empty_env.resolve_copybook("..", None, &dir).is_err());
    assert!(
        fs_empty_env
            .resolve_copybook("../..", None, Path::new("rel"))
            .is_err()
    );

    let fs_colon_env = FilesystemCopybookResolver {
        include_dirs: vec![],
        library_dirs: BTreeMap::new(),
        cob_copy_dir: Some(format!(":SUB:{}", dir.display())),
        extra_extensions: vec![],
    };

    for fold in [CopyFoldMode::Lower, CopyFoldMode::Upper] {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        dcfg.fold_copy = fold;
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Fixed,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &fs_colon_env,
        };
        let src = concat!(
            "       COPY 'outer.cpy' IN 'MISSINGLIB'\u{000a}",
            "           REPLACING ==:TAG:== BY ==OUTER==.\u{000a}",
            "       COPY 'SUB/OSUB/../../MixedCase.cpy'\u{000a}",
            "           REPLACING ==:TAG:== BY ==DOT==.\u{000a}",
            "       01 AFTER-CPY PIC X(2) VALUE FROM_CPY.\u{000a}",
        );
        let mut sm = SourceMap::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let unit =
            preprocess_source_file("SUB/main.cob", &sub_dir, src, &pp_cfg, &mut sm, &mut sink)?;
        assert!(!sink.has_errors());
        assert!(sink.warning_count() >= 1);
        assert!(unit.tokens.iter().any(|t| t.text == "INNER-ITEM"));
        assert!(
            unit.tokens
                .iter()
                .any(|t| t.text == "\u{0022}OK\u{0022}" || t.text == "'OK'")
        );
    }

    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_colon_env,
    };
    let err_src = concat!(
        "       COPY 'unterm_inner.cpy' REPLACING ==A== BY ==B==.\u{000a}",
        "       COPY 'MixedCase.cpy' REPLACING LEADING X BY Y.\u{000a}",
    );
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file_with_limits(
        "e.cob",
        &dir,
        err_src,
        &pp_cfg,
        PreprocessLimits::default(),
        &mut sm,
        &mut sink,
    )?;
    assert!(sink.has_errors());

    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `pseudo_text.rs` partial literal modes, separators, qualified operands, and tight coalescing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pseudo_text_partial_replacing_and_operands_coverage() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("pt.cob"), String::new())?;

    for mode in [
        PartialReplaceLiteralMode::SkipSameLength,
        PartialReplaceLiteralMode::DefaultOk,
        PartialReplaceLiteralMode::Warning,
        PartialReplaceLiteralMode::Error,
        PartialReplaceLiteralMode::Unconformable,
    ] {
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let full_src = concat!(
            "REPLACE LEADING 'PFX-' BY 'NEW-', ; ",
            "TRAILING 'SFX' BY SPACES , ",
            "LEADING 'SAME' BY '   ', ",
            "TRAILING 'END' BY '', ",
            "A IN B (1 + (2)) BY C, ",
            "=='tag-'== BY ==ok-==.\u{000a}",
            "PFX-ONE PFX- SAME BASESFX END 'TAG-'ITEM stem'TAG-' A IN B (1 + (2))\u{000a}"
        );
        let lines = normalize_text(
            fid,
            full_src,
            SourceFormat::Free,
            &dcfg,
            DebugLinePolicy::StripDebugLines,
            ExpansionId::ROOT,
            &mut sink,
        );
        let toks = tokenize_normalized_lines(&lines, &mut sink);
        let out = apply_replace_statements_with_mode(&toks, 1000, mode, &mut sm, &mut sink)?;
        if !matches!(
            mode,
            PartialReplaceLiteralMode::Error | PartialReplaceLiteralMode::Unconformable
        ) {
            assert!(out.iter().any(|t| t.text == "NEW-ONE"));
            assert!(out.iter().any(|t| t.text == "BASE"));
        }
    }

    for bad_clause in [
        ", ;",
        "==== BY ==X==",
        "LEADING WORD BY 'X'",
        "LEADING '' BY 'X'",
        "LEADING ' A ' BY 'X'",
        "LEADING 'A' BY ' B '",
        "LEADING 'A' BY WORD",
        "BY ==X==",
        "A IN BY ==X==",
        "A IN 123 BY ==X==",
        "A (1 BY ==X==",
    ] {
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let lines = normalize_text(
            fid,
            bad_clause,
            SourceFormat::Free,
            &dcfg,
            DebugLinePolicy::StripDebugLines,
            ExpansionId::ROOT,
            &mut sink,
        );
        let toks = tokenize_normalized_lines(&lines, &mut sink);
        let span = lines.first().map_or_else(
            || {
                coblang_common::SourceSpan::new(
                    fid,
                    coblang_common::ByteOffset::new(0),
                    coblang_common::ByteLength::new(0),
                    ExpansionId::ROOT,
                )
            },
            |l| l.span,
        );
        let _ignored = parse_replacing_clauses(&toks, span, &mut sink);
        assert!(sink.has_errors());
    }
    Ok(())
}

/// Exercises all `SourceFormatVariant`s (`CobolX`, `Terminal`, `Fixed`, `Cobol85`, `XCard`, `Crt`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn format_variants_cobolx_and_terminal() -> Result<()> {
    let fid = FileId::new(0);
    let mut wp = WarningPolicy::new();
    let _ignored = wp.apply_cli_flag("-Wextra");

    for variant in [
        SourceFormatVariant::Fixed,
        SourceFormatVariant::Cobol85,
        SourceFormatVariant::Crt,
        SourceFormatVariant::XCard,
        SourceFormatVariant::Variable,
        SourceFormatVariant::IsoFree,
        SourceFormatVariant::XOpen,
        SourceFormatVariant::CobolX,
        SourceFormatVariant::Terminal,
        SourceFormatVariant::Auto,
    ] {
        let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
        cfg.format_variant = variant;
        let mut sink = DiagnosticSink::new(wp.clone(), 50);
        let _ignored = normalize_text(
            fid,
            "       IDENTIFICATION DIVISION.\u{000a}",
            SourceFormat::Fixed,
            &cfg,
            DebugLinePolicy::CompileDebugLines,
            ExpansionId::ROOT,
            &mut sink,
        );
    }

    let mut cobolx_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cobolx_cfg.format_variant = SourceFormatVariant::CobolX;
    let cobolx_src = concat!(
        "\u{000a}",
        "*> floating\u{000a}",
        ">>SOURCE FORMAT COBOLX\u{000a}",
        "* comment\u{000a}",
        "/ page\u{000a}",
        "$SET CONSTANT K 1\u{000a}",
        "DDISPLAY 'DBG'\u{000a}",
        "dDISPLAY 'DBG2'\u{000a}",
        " IDENTIFICATION DIVISION.\u{000a}",
        "     DISPLAY 'HEL\u{000a}",
        "-    'LO'\u{000a}",
        "     GO\u{000a}",
        "-    BACK.\u{000a}",
        "! bad indicator\u{000a}",
    );
    for dbg in [
        DebugLinePolicy::StripDebugLines,
        DebugLinePolicy::CompileDebugLines,
    ] {
        let mut sink = DiagnosticSink::new(wp.clone(), 50);
        let lines = normalize_text(
            fid,
            cobolx_src,
            SourceFormat::Fixed,
            &cobolx_cfg,
            dbg,
            ExpansionId::ROOT,
            &mut sink,
        );
        assert!(lines.iter().any(|l| l.code.contains("'HELLO'")));
        assert!(sink.has_errors());
    }

    let mut term_cfg = DialectConfig::for_dialect(Dialect::Acu);
    term_cfg.format_variant = SourceFormatVariant::Terminal;
    term_cfg.apply_conf_key_value("acucomment", "yes", "<test>", 1)?;
    let term_src = concat!(
        "* star\u{000a}",
        "/ slash\u{000a}",
        "$ acu dollar comment\u{000a}",
        "| acu pipe comment\u{000a}",
        "\u{005c}D    DISPLAY 'B' | inline pipe\u{000a}",
        "\u{005c}d  PARA-A.\u{000a}",
        "IDENTIFICATION DIVISION.\u{000a}",
        "    DISPLAY 'AB\u{000a}",
        "-    'CD'\u{000a}",
        "    GO\u{000a}",
        "-    BACK.\u{000a}",
    );
    for dbg in [
        DebugLinePolicy::StripDebugLines,
        DebugLinePolicy::CompileDebugLines,
    ] {
        let mut sink = DiagnosticSink::new(wp.clone(), 50);
        let lines = normalize_text(
            fid,
            term_src,
            SourceFormat::Fixed,
            &term_cfg,
            dbg,
            ExpansionId::ROOT,
            &mut sink,
        );
        assert!(lines.iter().any(|l| l.code.contains("'ABCD'")));
    }
    Ok(())
}

/// Exercises `Terminal` error paths, `XOpen` free-format indicators, and `gcobol` `Auto` heuristics.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn format_variants_xopen_and_auto_heuristics() {
    let fid = FileId::new(0);
    let mut wp = WarningPolicy::new();
    let _ignored = wp.apply_cli_flag("-Wextra");

    let mut term_no_acu = DialectConfig::for_dialect(Dialect::Gnu);
    term_no_acu.format_variant = SourceFormatVariant::Terminal;
    let mut sink = DiagnosticSink::new(wp.clone(), 50);
    let _ignored = normalize_text(
        fid,
        "-orphan\u{000a}$SET CONSTANT A 1\u{000a}*> float\u{000a}    MOVE 'X\u{000a}-bad\u{000a}",
        SourceFormat::Fixed,
        &term_no_acu,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    assert!(sink.has_errors());

    let mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let xopen_src =
        "* col1\u{000a}/ eject\u{000a}D DISPLAY 'DBG'\u{000a}d\u{000a}DISPLAY 'OK'\u{000a}";
    for dbg in [
        DebugLinePolicy::StripDebugLines,
        DebugLinePolicy::CompileDebugLines,
    ] {
        let mut s = DiagnosticSink::new(wp.clone(), 50);
        let _ignored = normalize_text(
            fid,
            xopen_src,
            SourceFormat::Free,
            &mf_cfg,
            dbg,
            ExpansionId::ROOT,
            &mut s,
        );
    }

    let auto_ext_src = concat!(
        "      *> gcobol header\u{000a}",
        "       IDENTIFICATION DIVISION.\u{000a}",
        "[\u{000a}",
        "      * comment\u{000a}",
        "      / slash\u{000a}",
        "      D DISPLAY 'DBG'\u{000a}",
        "           DISPLAY \u{0022}A\u{000a}",
        "      -\u{0022}B\u{0022}\u{000a}",
    );
    for dbg in [
        DebugLinePolicy::StripDebugLines,
        DebugLinePolicy::CompileDebugLines,
    ] {
        let mut s = DiagnosticSink::new(wp.clone(), 50);
        let _ignored = normalize_text(
            fid,
            auto_ext_src,
            SourceFormat::Auto,
            &DialectConfig::for_dialect(Dialect::Cobol2023),
            dbg,
            ExpansionId::ROOT,
            &mut s,
        );
    }
}

/// Exercises fixed-format `>512`, `>72`, missing newline, col-72 split quotes, and `word-continuation`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn format_fixed_limits_and_continuations_coverage() -> Result<()> {
    let fid = FileId::new(0);
    let mut wp = WarningPolicy::new();
    let _ignored = wp.apply_cli_flag("-Wextra");

    let mut mf_acu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    mf_acu_cfg.tab_stops = vec![6, 1, 4];
    mf_acu_cfg.apply_conf_key_value("mfcomment", "yes", "<test>", 1)?;
    mf_acu_cfg.apply_conf_key_value("acucomment", "yes", "<test>", 1)?;
    let over_512 = format!("       DISPLAY 'X'.{:600}\u{000a}", "EXTRA");
    let fixed_mix = format!(
        concat!(
            "* mf star\u{000a}",
            "/ mf slash\u{000a}",
            "      $ acu col7 comment\u{000a}",
            "\u{0009} \u{0009}DISPLAY 'TAB'.\u{000a}",
            "{}",
            "       CONTINUE.                                                        DANGLING\u{000a}",
            "       CONTINUE.                                                        *> ok\u{000a}",
            "       CONTINUE.                                                        | ok\u{000a}",
            "       CONTINUE. *> inline before 72                                    ignored\u{000a}",
            "      1bad\u{000a}      2bad\u{000a}      3bad\u{000a}      4bad\u{000a}      5bad\u{000a}      6bad"
        ),
        over_512
    );
    let mut sink = DiagnosticSink::new(wp, 50);
    let _ignored = normalize_text(
        fid,
        &fixed_mix,
        SourceFormat::Fixed,
        &mf_acu_cfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    assert!(sink.has_errors());
    assert!(sink.warning_count() >= 2);

    let dq_72 = concat!(
        "004900     THE-BIG-OL-LITERAL-ALPHABET IS \u{0022}A+0B-1C*2D/3E=4Fl5G,6H;7I.8J\u{0022}NC2154.2\u{000a}",
        "005000-    \u{0022}\u{0022}9K(L)M>N<O PQRSTUVWXYZ\u{0022}.\u{000a}",
    );
    let sq_72 = concat!(
        "004900     THE-BIG-OL-LITERAL-ALPHABET IS 'A+0B-1C*2D/3E=4Fl5G,6H;7I.8J'NC2154.2\u{000a}",
        "005000-    ''9K(L)M>N<O PQRSTUVWXYZ'.\u{000a}",
    );
    for d in [
        Dialect::Cobol85,
        Dialect::Cobol2014,
        Dialect::Cobol2023,
        Dialect::Gnu,
        Dialect::Ibm,
    ] {
        let mut cfg = DialectConfig::for_dialect(d);
        if d == Dialect::Ibm {
            cfg.feature_rules.insert(
                coblang_diag::FeatureRuleKey::WordContinuation,
                FeatureDisposition::Archaic,
            );
        }
        let mut s = DiagnosticSink::new(WarningPolicy::new(), 50);
        let src = format!(
            "{dq_72}{sq_72}       PROCEDURE DIVISION.\u{000a}           GO\u{000a}      -    BACK.\u{000a}           MOVE \u{0022}UNCLOSED\u{000a}           STOP RUN.\u{000a}"
        );
        let _ignored = normalize_text(
            fid,
            &src,
            SourceFormat::Fixed,
            &cfg,
            DebugLinePolicy::StripDebugLines,
            ExpansionId::ROOT,
            &mut s,
        );
        assert!(s.has_errors());
    }
    Ok(())
}

/// Exercises `$SET AREACHECK` / `NOAREACHECK`, inline `>>SOURCE FORMAT`, and `Auto` edge cases.
#[test]
fn format_areacheck_and_inline_switches_coverage() {
    let fid = FileId::new(0);
    let mut wp = WarningPolicy::new();
    let _ignored = wp.apply_cli_flag("-Wextra");

    let area_src = concat!(
        "       $SET AREACHECK\u{000a}",
        "           CONTROL DIVISION.\u{000a}",
        "       ACCEPT X\u{000a}",
        "       DISPLAY Y\u{000a}",
        "       IDENTIFICATION DIVISION.\u{000a}",
        "       PROGRAM-ID. A.\u{000a}",
        "       ENVIRONMENT DIVISION.\u{000a}",
        "       SELECT F ASSIGN 'f'.\u{000a}",
        "       DATA DIVISION.\u{000a}",
        "       WORKING-STORAGE SECTION.\u{000a}",
        "           01 BAD-LVL PIC X.\u{000a}",
        "       $SET NOAREACHECK\u{000a}",
        "           77 IGNORED-LVL PIC X.\u{000a}",
        "       $SET AREA-CHECK\u{000a}",
        "       PROCEDURE DIVISION.\u{000a}",
        "       MAIN-SEC SECTION.\u{000a}",
        "       PARA-1.\u{000a}",
        "       CONTINUE.\u{000a}",
        "       >>SOURCE FORMAT XCARD\u{000a}",
        "       >>SOURCE FORMAT VARIABLE\u{000a}",
        "           GO\u{000a}",
        "      -    BACK.\u{000a}",
        "       >>SOURCE FORMAT COBOL85\u{000a}",
        "       >>SOURCE FORMAT XOPEN\u{000a}",
        "       >>SOURCE FORMAT TERMINAL\u{000a}",
        "       $SET SOURCEFORMAT\u{0022}FREE\u{0022}\u{000a}",
        "$   INVALID\u{000a}",
        "$\u{000a}",
        "$BAD\u{000a}",
    );
    for d in [Dialect::Cobol85, Dialect::Ibm] {
        let cfg = DialectConfig::for_dialect(d);
        let mut s = DiagnosticSink::new(wp.clone(), 50);
        let _ignored = normalize_text(
            fid,
            area_src,
            SourceFormat::Fixed,
            &cfg,
            DebugLinePolicy::StripDebugLines,
            ExpansionId::ROOT,
            &mut s,
        );
    }

    let mut auto_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    auto_cfg.format_variant = SourceFormatVariant::Auto;
    let mut s = DiagnosticSink::new(wp, 50);
    let _ignored = normalize_text(
        fid,
        "\u{000a}",
        SourceFormat::Auto,
        &auto_cfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut s,
    );
    let _ignored = normalize_text(
        fid,
        "  FREE-START.\u{000a}\u{0022}abc\u{0022}-\u{000a}'def'\u{000a}",
        SourceFormat::Auto,
        &auto_cfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut s,
    );
    let _ignored = normalize_text(
        fid,
        "      *> hdr\u{000a}000100 IDENTIFICATION DIVISION.\u{000a}",
        SourceFormat::Auto,
        &DialectConfig::for_dialect(Dialect::Cobol2023),
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut s,
    );
}

/// Exercises `CONTROL DIVISION` dispositions and dialect-level `CdfEnv::configure_dialect`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cdf_control_division_and_dialect_dispositions_coverage() {
    let fid = FileId::new(0);
    let env_pairs = vec![
        (String::new(), String::from("ignored")),
        (String::from("EXT_INT"), String::from("123")),
        (
            String::from("EXT_TXT"),
            String::from("hello \u{0022}world\u{0022}"),
        ),
    ];
    let init_defs = vec![
        (String::new(), CdfValue::DefinedUnit),
        (String::from("CLI_TXT"), CdfValue::Text(String::from("cli"))),
        (String::from("CLI_UNIT"), CdfValue::DefinedUnit),
    ];
    let mut env = CdfEnv::with_defines_and_env(&init_defs, &env_pairs);

    for d in [
        Dialect::Cobol85,
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Cobol2023,
        Dialect::Gnu,
        Dialect::Default,
        Dialect::Ibm,
        Dialect::MicroFocus,
        Dialect::Bs2000,
        Dialect::Acu,
        Dialect::XOpen,
    ] {
        env.configure_dialect(&DialectConfig::for_dialect(d));
    }

    for disp in [
        FeatureDisposition::Ok,
        FeatureDisposition::Ignore,
        FeatureDisposition::Unconformable,
        FeatureDisposition::Archaic,
        FeatureDisposition::Obsolete,
        FeatureDisposition::Warning,
    ] {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        dcfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::ControlDivision, disp);
        dcfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::DefineConstantDirective, disp);
        let mut cenv = CdfEnv::with_defines_and_env(&init_defs, &env_pairs);
        cenv.configure_dialect(&dcfg);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let src = concat!(
            "       >>DEFINE CONSTANT C1 'it''s'\u{000a}",
            "       CONTROL DIVISION.\u{000a}",
            "       SUBSTITUTION SECTION.\u{000a}",
            "       REPLACE ==OLD== BY ==NEW==.\u{000a}",
            "       DEFAULT SECTION.\u{000a}",
            "       ACCEPT NONE\u{000a}",
            "       DISPLAY TERM\u{000a}",
            "       .\u{000a}",
            "       IDENTIFICATION DIVISION.\u{000a}",
            "       PROGRAM-ID. P.\u{000a}",
        );
        let lines = normalize_text(
            fid,
            src,
            SourceFormat::Fixed,
            &dcfg,
            DebugLinePolicy::StripDebugLines,
            ExpansionId::ROOT,
            &mut sink,
        );
        let out = process_cdf_lines(&lines, &mut cenv, &mut sink);
        assert!(out.iter().any(|l| l.code.contains("REPLACE")));
    }
}

/// Exercises `$XFD`, `$SET`, `>>DEFINE PARAMETER/OVERRIDE`, `>>IMP`, and `>>IF`/`>>EVALUATE` expressions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cdf_xfd_set_define_and_expressions_coverage() {
    let fid = FileId::new(0);
    let env_pairs = vec![
        (String::from("EXT_INT"), String::from("123")),
        (
            String::from("EXT_TXT"),
            String::from("hello \u{0022}world\u{0022}"),
        ),
    ];
    let init_defs = vec![
        (String::from("CLI_TXT"), CdfValue::Text(String::from("cli"))),
        (String::from("CLI_UNIT"), CdfValue::DefinedUnit),
    ];
    let dcfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let mut cenv = CdfEnv::with_defines_and_env(&init_defs, &env_pairs);
    cenv.configure_dialect(&dcfg);
    let cdf_mix = concat!(
        "$DISPLAY 'hello display'\u{000a}",
        "$XFD DATE 'YYYYMMDD'\u{000a}",
        "$XFD DATE '12345678901234567890123456789012'\u{000a}",
        "$XFD NAME=ok_name\u{000a}",
        "$XFD NAME=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\u{000a}",
        "$UNKNOWN\u{000a}",
        "$SET CONSTANT\u{000a}",
        "$SET CONSTANT ONLYNAME\u{000a}",
        "$SET CONSTANT S1 = \u{0022}val\u{0022}\u{0022}1\u{0022}\u{000a}",
        "$SET CONSTANT S1 AS \u{0022}ignored_dup\u{0022}\u{000a}",
        "$SET NO-ODOSLIDE\u{000a}",
        ">>SET CONSTANT S2 UNQUOTED_TOK\u{000a}",
        ">>DEFINE PRE_EXISTING AS 1\u{000a}",
        ">>DEFINE PRE_EXISTING AS PARAMETER\u{000a}",
        ">>DEFINE EXT_INT AS PARAMETER OVERRIDE\u{000a}",
        ">>DEFINE EXT_TXT AS PARAMETER OVERRIDE\u{000a}",
        ">>DEFINE MISSING_ENV_10A AS PARAMETER OVERRIDE\u{000a}",
        ">>DEFINE U1\u{000a}",
        ">>DEFINE U1 OVERRIDE\u{000a}",
        ">>DEFINE U1 AS 2\u{000a}",
        ">>REF-MOD-ZERO-LENGTH\u{000a}",
        ">>REF-MOD-ZERO-LENGTH OFF\u{000a}",
        ">>IMP INCLUDE \u{0022}hdr.h\u{0022}\u{000a}",
        ">>IMP INCLUDE\u{000a}",
        ">>IF EXT_INT IS EQUAL TO 123 AND EXT_INT > 0 AND CLI_TXT DEFINED AND MISSING_ENV_10A NOT DEFINED\u{000a}",
        "01 A PIC X VALUE S1 *> keep comment\u{000a}",
        "01 B PIC X VALUE 'literal ''S1'' untouched'.\u{000a}",
        ">>END-IF\u{000a}",
        ">>IF 1 + 1\u{000a}>>END-IF\u{000a}",
        ">>IF 2 - 1\u{000a}>>END-IF\u{000a}",
        ">>IF 2 * 2\u{000a}>>END-IF\u{000a}",
        ">>IF 4 / 2\u{000a}>>END-IF\u{000a}",
        ">>IF EXT_INT\u{000a}>>END-IF\u{000a}",
        ">>IF CLI_TXT\u{000a}>>END-IF\u{000a}",
        ">>IF UNDEFINED_BARE_IDENT\u{000a}>>END-IF\u{000a}",
        ">>EVALUATE FALSE\u{000a}>>WHEN CLI_TXT\u{000a}>>WHEN 0\u{000a}01 K PIC X.\u{000a}>>END-EVALUATE\u{000a}",
        ">>TURN EC-ALL, EC-I-O; CHECKING ON\u{000a}",
    );
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let mut norm = normalize_text(
        fid,
        cdf_mix,
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    if let Some(first) = norm.first().cloned() {
        for cbl in ["*CONTROL", "*CONTROL SOURCE", "*CBL", "*CBL LIST"] {
            let mut syn = first.clone();
            syn.indicator = LineIndicator::NormalSpace;
            syn.code = String::from(cbl);
            norm.push(syn);
        }
    }
    let out = process_cdf_lines(&norm, &mut cenv, &mut sink);
    assert!(sink.has_errors());
    assert!(
        out.iter()
            .any(|l| l.code.contains("\u{0022}val\u{0022}\u{0022}1\u{0022}"))
    );
    assert!(
        cenv.turn_records
            .iter()
            .any(|r| r.state == TurnCheckingState::Disabled)
    );
}

/// Exercises `validate_listing_options` clamping and empty/headerless `render_compiler_listing` modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn listing_options_validation_and_empty_modes() {
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let clamped = validate_listing_options(
        ListingOptions {
            lines_per_page: 5,
            ..ListingOptions::default()
        },
        &mut sink,
    );
    assert_eq!(clamped.lines_per_page, MIN_LISTING_LINES_PER_PAGE);
    assert_eq!(sink.warning_count(), 1);
    let zero_lpp = validate_listing_options(
        ListingOptions {
            lines_per_page: 0,
            ..ListingOptions::default()
        },
        &mut sink,
    );
    assert_eq!(zero_lpp.lines_per_page, 0);

    let empty_lst =
        render_compiler_listing("empty.cob", &[], &[], &sink, ListingOptions::default());
    assert!(empty_lst.contains("Page 0001"));

    let no_hdr = render_compiler_listing(
        "list.cob",
        &[],
        &[],
        &sink,
        ListingOptions {
            width: ListingWidth::Narrow80,
            lines_per_page: 0,
            symbols: ListingSymbols::OmitSymbols,
            header: HeaderVisibility::HideHeader,
            messages: MessageVisibility::ShowMessages,
        },
    );
    assert!(no_hdr.contains("1 warnings in compilation group"));
}

/// Builds an [`InMemoryCopybookResolver`] populated with `items.cpy`, `hidden.cpy`, and `tail.cpy`.
fn build_listing_copybooks() -> InMemoryCopybookResolver {
    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "items.cpy",
        "items.cpy",
        concat!(
            "       01 GRP-ITEM.\u{000a}",
            "           05 ALPHA-FLD PIC IS X(10).\u{000a}",
            "           05 NUM-FLD PICTURE S9(4)V99.\u{000a}",
            "           05 EDIT-Z PIC Z,ZZ9.99.\u{000a}",
            "           05 EDIT-STAR PIC ****.\u{000a}",
            "           05 EDIT-SLASH PIC 99/99.\u{000a}",
            "           05 UNCLOSED-PIC PIC X(5.\u{000a}",
            "           05 PIC X.\u{000a}",
            "           88 COND-OK VALUE 'Y'.\u{000a}",
            "       78 CONST-ITEM VALUE 1.\u{000a}",
            "       99 IGNORED-LVL.\u{000a}",
        ),
    );
    mem.insert(
        None,
        "hidden.cpy",
        "hidden.cpy",
        "       01 HIDDEN-ITEM PIC X.\u{000a}",
    );
    mem.insert(None, "tail.cpy", "tail.cpy", "       STOP RUN.");
    mem
}

/// Exercises `listing.rs` directives (`*CONTROL`, `>>LISTING`, `TITLE`, `SKIP`, `EJECT`), `COPY`, and `-Xref`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn listing_pagination_directives_copy_and_xref_coverage() -> Result<()> {
    let mem = build_listing_copybooks();
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let prog = concat!(
        "           TITLE \u{0022}Initial Title\u{0022}\u{000a}",
        "       IDENTIFICATION DIVISION.\u{000a}",
        "       PROGRAM-ID. LISTPROG.\u{000a}",
        "           SKIP1\u{000a}",
        "       ENVIRONMENT DIVISION.\u{000a}",
        "       DATA DIVISION.\u{000a}",
        "       WORKING-STORAGE SECTION.\u{000a}",
        "       COPY 'items.cpy'.\u{000a}",
        "      *CONTROL NOSOURCE\u{000a}",
        "           SKIP2\u{000a}",
        "       COPY 'hidden.cpy'.\u{000a}",
        "      *CONTROL SOURCE\u{000a}",
        "       >>LISTING OFF\u{000a}",
        "       >>LISTING ON\u{000a}",
        "       LINKAGE SECTION.\u{000a}",
        "       01 LNK-ALPHA PIC A(4).\u{000a}",
        "           TITLE 'Second ''Title'''\u{000a}",
        "       PROCEDURE DIVISION.\u{000a}",
        "      /\u{000a}",
        "       >>PAGE\u{000a}",
        "       MAIN-SEC SECTION.\u{000a}",
        "       START-PARA.\u{000a}",
        "           EJECT\u{000a}",
        "           MOVE 'A' TO ALPHA-FLD.\u{000a}",
        "           DISPLAY ALPHA-FLD NUM-FLD.\u{000a}",
        "           PERFORM START-PARA.\u{000a}",
        "       COPY 'tail.cpy'.\u{000a}",
    );

    let mut sm = SourceMap::new();
    let mut psink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "list.cob",
        Path::new("."),
        prog,
        &pp_cfg,
        &mut sm,
        &mut psink,
    )?;
    assert!(!psink.has_errors());

    for width in [ListingWidth::Narrow80, ListingWidth::Wide120] {
        let rendered = render_compiler_listing(
            "list.cob",
            &unit.root_lines,
            &unit.tokens,
            &psink,
            ListingOptions {
                width,
                lines_per_page: 20,
                symbols: ListingSymbols::IncludeSymbols,
                header: HeaderVisibility::ShowHeader,
                messages: MessageVisibility::ShowMessages,
            },
        );
        assert!(rendered.contains("Initial Title"));
        assert!(rendered.contains("Second 'Title'"));
        assert!(rendered.contains("000001C"));
        assert!(!rendered.contains("HIDDEN-ITEM PIC"));
        assert!(rendered.contains("SYMBOL CROSS-REFERENCE"));
        assert!(rendered.contains("WORKING-STORAGE SECTION"));
        assert!(rendered.contains("LINKAGE SECTION"));
        assert!(rendered.contains("ALPHANUMERIC"));
        assert!(rendered.contains("NUMERIC-EDITED"));
        assert!(rendered.contains("CONDITION"));
        assert!(rendered.contains("CONSTANT"));
        assert!(rendered.contains("unreferenced"));
        assert!(rendered.contains("E LISTPROG"));
        assert!(rendered.contains("S MAIN-SEC"));
        assert!(rendered.contains("P START-PARA"));
    }
    Ok(())
}

/// Case-sensitive test [`CopybookResolver`] exercising `fold_copy` and `invocation_cwd` fallbacks on APFS/ext4.
#[derive(Debug)]
struct CaseSensitiveTestResolver;

impl CopybookResolver for CaseSensitiveTestResolver {
    /// Resolves only exact `"MixedCase.cpy"` when `library.is_none()` and `caller_dir == Path::new("cwd_root")`.
    ///
    /// # Arguments
    ///
    /// * `name` - Requested copybook name.
    /// * `library` - Optional library name.
    /// * `caller_dir` - Candidate directory.
    fn resolve_copybook(
        &self,
        name: &str,
        library: Option<&str>,
        caller_dir: &Path,
    ) -> Result<(PathBuf, String)> {
        let clean = name.trim_matches('\'').trim_matches('"');
        if library.is_none() && clean == "MixedCase.cpy" && caller_dir == Path::new("cwd_root") {
            return Ok((
                PathBuf::from("cwd_root/MixedCase.cpy"),
                String::from("       01 EXACT-CASE PIC X.\u{000a}"),
            ));
        }
        Err(CoblangError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            clean,
        )))
    }
}

/// Exercises `lib.rs` `SourceMap` limit propagation, `replace.rs` mid-stream overflow, and `WarningPolicy` flags.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn lib_and_replace_limits_and_warning_flags_coverage() -> Result<()> {
    let mut wp = WarningPolicy::new();
    for ok_flag in [
        "-Wfatal-errors",
        "-Wno-fatal-errors",
        "-Werror=goto-section",
        "-Wno-error=goto-section",
        "-Wno-goto-section",
        "-Wgoto-section",
    ] {
        wp.apply_cli_flag(ok_flag)?;
    }
    assert!(wp.apply_cli_flag("-Wfatal-errors=").is_err());
    assert!(wp.apply_cli_flag("-Wfatal-errors=5").is_err());
    assert!(wp.apply_cli_flag("-Wfatal-errors=abc").is_err());
    let _ignored = wp.classify(WarningGroup::GotoDifferentSection);

    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "pre_ok.cpy",
        "pre_ok.cpy",
        "       01 A PIC X.\u{000a}",
    );
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.pre_copybooks = vec![String::from("pre_ok.cpy")];
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut tiny_sm = SourceMap::with_limits(1, 10_000, 100);
    let mut sink = DiagnosticSink::new(wp, 50);
    assert!(
        preprocess_source_file_with_limits(
            "./SUB/p.cob",
            Path::new("SUB"),
            "       IDENTIFICATION DIVISION.\u{000a}",
            &pp_cfg,
            PreprocessLimits::default(),
            &mut tiny_sm,
            &mut sink,
        )
        .is_err()
    );

    let mut sm = SourceMap::new();
    let _ignored = preprocess_source_file(
        "./SUB/p.cob",
        Path::new("cwd_root/SUB"),
        "       IDENTIFICATION DIVISION.\u{000a}",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;

    let fid = sm.add_file(String::from("r.cob"), String::new())?;
    let lines = normalize_text(
        fid,
        "REPLACE ==A== BY ==B C D==. A A REPLACE OFF.\u{000a}",
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    let toks = tokenize_normalized_lines(&lines, &mut sink);
    assert!(
        apply_replace_statements_with_mode(
            &toks,
            2,
            PartialReplaceLiteralMode::DefaultOk,
            &mut sm,
            &mut sink,
        )
        .is_err()
    );
    Ok(())
}

/// Exercises case-sensitive `fold_copy`, `invocation_cwd` fallback, empty `library_dirs`, and cycle `SourceMap` limit.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn copy_case_sensitive_fold_and_cycle_limit_branches() -> Result<()> {
    let cs = CaseSensitiveTestResolver;
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.fold_copy = CopyFoldMode::Lower;
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &cs,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "sub/main.cob",
        Path::new("cwd_root/sub"),
        "COPY 'MixedCase.cpy' IN 'LIB' REPLACING == . == BY == . == .\u{000a}COPY 'Nope.cpy' IN 'LIB'.\u{000a}",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    assert!(unit.tokens.iter().any(|t| t.text == "EXACT-CASE"));
    assert!(sink.has_errors());

    let strict_cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    let strict_pp = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &strict_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &cs,
    };
    let mut s2 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "main.cob",
        Path::new("cwd_root"),
        ">>SET CONSTANT BLANK_RAW *>\u{000a}BLANK_RAW\u{000a}COPY 'MixedCase.cpy' IN 'LIB'.\u{000a}",
        &strict_pp,
        &mut sm,
        &mut s2,
    )?;
    assert!(s2.has_errors());

    let mut lib_dirs = BTreeMap::new();
    lib_dirs.insert(String::from("EMPTYLIB"), PathBuf::new());
    let fs_res = FilesystemCopybookResolver {
        include_dirs: vec![],
        extra_extensions: vec![String::from(".inc")],
        cob_copy_dir: None,
        library_dirs: lib_dirs,
    };
    assert!(
        fs_res
            .resolve_copybook(".", Some("EMPTYLIB"), Path::new("."))
            .is_err()
    );
    assert!(
        fs_res
            .resolve_copybook("CASEONLY", None, Path::new(""))
            .is_err()
    );

    let mut cyc = InMemoryCopybookResolver::new();
    cyc.insert(None, "self.cpy", "self.cpy", "COPY 'self.cpy'.\u{000a}");
    let cyc_pp = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &cyc,
    };
    let mut cyc_sm = SourceMap::with_limits(2, 10_000, 100);
    let mut cyc_sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    assert!(
        preprocess_source_file(
            "m.cob",
            Path::new("."),
            "COPY 'self.cpy'.\u{000a}",
            &cyc_pp,
            &mut cyc_sm,
            &mut cyc_sink,
        )
        .is_err()
    );
    Ok(())
}

/// Exercises remaining `cdf.rs` operators (`PATH` env, `$XFD`, `$SET`, `CONTROL DIVISION`, relational/arith ops).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cdf_remaining_operators_and_parameter_env_branches() {
    let fid = FileId::new(0);
    let env_pairs = vec![(String::from("EXT_INT"), String::from("123"))];
    let dcfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let mut cenv = CdfEnv::with_defines_and_env(&[], &env_pairs);
    cenv.configure_dialect(&dcfg);

    let xfd_long = format!("$XFD COMMENT \u{0022}{:75}\u{0022}\u{000a}", "X");
    let src = format!(
        concat!(
            "       CONTROL DIVISION.\u{000a}",
            "       UNKNOWN-HDR.\u{000a}",
            "       DEFAULT SECTION.\u{000a}",
            "       NONE.\u{000a}",
            "       IDENTIFICATION DIVISION.\u{000a}",
            "       PROGRAM-ID. P.\u{000a}",
            "       DATA DIVISION.\u{000a}",
            "{}",
            "$DISPLAY \u{0022}unclosed\u{000a}",
            "$DISPLAY FOO\u{0022}BAR\u{0022} BAZ'QUX'\u{000a}",
            "$SET SSRANGE\u{000a}",
            "$SET SSRANGE BOUND\u{000a}",
            "$SET DPC-IN-DATA\u{000a}",
            "$SET DPC-IN-DATA INVALID\u{000a}",
            ">>IMP\u{000a}",
            ">>IMP MARGIN-R AFTER END OF RECORD\u{000a}",
            ">>DEFINE PATH AS PARAMETER\u{000a}",
            ">>DEFINE EXT_INT AS 1\u{000a}",
            ">>DEFINE EXT_INT AS PARAMETER\u{000a}",
            ">>DEFINE Z0 AS 0\u{000a}",
            ">>DEFINE M_UNSET AS PARAMETER\u{000a}",
            "$SET CONSTANT S1 = 'V'\u{000a}",
            "01 DBL PIC X VALUE \u{0022}double \u{0022}\u{0022}S1\u{0022}\u{0022} ok\u{0022}.\u{000a}",
            "01 UNC PIC X VALUE \u{0022}unclosed S1\u{000a}",
            ">>IF 1 - 1\u{000a}>>END-IF\u{000a}",
            ">>IF 4 / 0\u{000a}>>END-IF\u{000a}",
            ">>IF TRUE + FALSE\u{000a}>>END-IF\u{000a}",
            ">>IF Z0\u{000a}>>END-IF\u{000a}",
            ">>IF M_UNSET\u{000a}>>END-IF\u{000a}",
            ">>IF 'A' < 'B' AND 'A' <= 'B' AND 'B' > 'A' AND 'B' >= 'A' AND 'A' = 'A' AND 'A' <> 'B'\u{000a}>>END-IF\u{000a}",
            ">>IF 'A' = 0 OR 0 = 'A'\u{000a}>>END-IF\u{000a}",
        ),
        xfd_long
    );
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let norm = normalize_text(
        fid,
        &src,
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    let out = process_cdf_lines(&norm, &mut cenv, &mut sink);
    assert!(out.iter().any(|l| l.code.contains("PROGRAM-ID")));
}

/// Exercises remaining `pseudo_text.rs` branches (`wider_spacing`, empty rules, `-E` source emit).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pseudo_text_remaining_branches() -> Result<()> {
    let fid = FileId::new(0);
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);

    let pt_src = concat!(
        "REPLACE ==DROP== BY ====, ==A.== BY ==B C==.\u{000a}",
        "(DROP)DROP(1) DROP A. DROP X DROP\u{000a}Y A.=B 'PLAIN'\u{000a}",
        "REPLACE LEADING ==PFX-== BY ==NEW-==.\u{000a}",
        "PFX-ONE\u{000a}",
    );
    let mut sm = SourceMap::new();
    let _ignored = sm.add_file(String::from("pt2.cob"), String::new())?;
    let lines = normalize_text(
        fid,
        pt_src,
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    let toks = tokenize_normalized_lines(&lines, &mut sink);
    let rep = apply_replace_statements_with_mode(
        &toks,
        500,
        PartialReplaceLiteralMode::DefaultOk,
        &mut sm,
        &mut sink,
    )?;
    let empty_rule = ReplacementRule {
        kind: ReplacementPatternKind::FullSequence,
        pattern: vec![],
        replacement: vec![],
    };
    let unchanged = apply_replacement_rules(&rep, &[empty_rule]);
    assert_eq!(unchanged.len(), rep.len());
    let emitted = emit_preprocessed_source("pt2.cob", &unchanged);
    assert!(emitted.contains("NEW-ONE"));
    assert!(emit_preprocessed_source("empty.cob", &[]).contains("#line 1"));

    let bad_rhs = normalize_text(
        fid,
        "LEADING 'A' BY SPACE IN B",
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    let bad_rhs_toks = tokenize_normalized_lines(&bad_rhs, &mut sink);
    let dummy_span = coblang_common::SourceSpan::new(
        fid,
        coblang_common::ByteOffset::ZERO,
        coblang_common::ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let _ignored = parse_replacing_clauses(&bad_rhs_toks, dummy_span, &mut sink);
    assert!(sink.has_errors());
    Ok(())
}

/// Exercises remaining `listing.rs` branches (appendix headers, early `TITLE`/`EJECT`, xref edge cases).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn listing_remaining_xref_and_pager_branches() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let def_lpp = validate_listing_options(ListingOptions::default(), &mut sink);
    assert_eq!(def_lpp.lines_per_page, 55);

    for hdr in [HeaderVisibility::ShowHeader, HeaderVisibility::HideHeader] {
        let _ignored = render_compiler_listing(
            "e.cob",
            &[],
            &[],
            &sink,
            ListingOptions {
                header: hdr,
                symbols: ListingSymbols::IncludeSymbols,
                ..ListingOptions::default()
            },
        );
    }

    let lst_prog = concat!(
        "           TITLE 'First'\u{000a}",
        "           TITLE 'Second Before Page'\u{000a}",
        "           EJECT\u{000a}",
        "       IDENTIFICATION DIVISION.\u{000a}",
        "       PROGRAM-ID LIST2.\u{000a}",
        "       PROGRAM-ID. .\u{000a}",
        "      *CONTROL NOSOURCE\u{000a}",
        "           EJECT\u{000a}",
        "      *CONTROL SOURCE\u{000a}",
        "       DATA DIVISION.\u{000a}",
        "       WORKING-STORAGE SECTION.\u{000a}",
        "       01 GRP.\u{000a}",
        "           05 EDIT-COMMA PIC 9,999.\u{000a}",
        "           05 PICTURE X.\u{000a}",
        "           05 SP-PIC PIC X (2) VALUE 'A'.\u{000a}",
        "       PROCEDURE DIVISION.\u{000a}",
        "       START-PARA.\u{000a}",
        "           ACCEPT EDIT-COMMA.\u{000a}",
        "           GO TO START-PARA.\u{000a}",
        "           PERFORM START-PARA THRU END-PARA.\u{000a}",
        "           PERFORM UNKNOWN-PARA.\u{000a}",
        "       END-PARA.\u{000a}",
        "           STOP RUN.\u{000a}",
    );
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut lsm = SourceMap::new();
    let mut lsink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "l2.cob",
        Path::new("."),
        lst_prog,
        &pp_cfg,
        &mut lsm,
        &mut lsink,
    )?;
    let out = render_compiler_listing(
        "l2.cob",
        &unit.root_lines,
        &unit.tokens,
        &lsink,
        ListingOptions {
            symbols: ListingSymbols::IncludeSymbols,
            ..ListingOptions::default()
        },
    );
    assert!(out.contains("EDIT-COMMA"));
    Ok(())
}

/// Exercises remaining `format.rs` branches (uniform tabs, free literal overflow, `COBOLX`/`TERMINAL`/`Auto`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn format_remaining_tabs_continuations_and_directives_branches() {
    let fid = FileId::new(0);
    let mut wp = WarningPolicy::new();
    let _ignored = wp.apply_cli_flag("-Wextra");

    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.max_literal_length = 4;
    dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::WordContinuation,
        FeatureDisposition::Warning,
    );
    let mut sink = DiagnosticSink::new(wp.clone(), 50);
    let _ignored = normalize_text(
        fid,
        "\u{0009}IDENTIFICATION DIVISION.\u{000a}       $SET SOURCEFORMAT\u{000a}       $SET SOURCEFORMAT\u{0022}UNKNOWN\u{0022}\u{000a}           GO\u{000a}      -    BACK.\u{000a}",
        SourceFormat::Fixed,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    let _ignored = normalize_text(
        fid,
        "DISPLAY \u{0022}abc\u{0022}-\u{000a}\u{0022}def\u{0022}-\u{000a}\u{0022}ghi\u{0022}\u{000a}DISPLAY 'ab'-\u{000a}'cde'\u{000a}",
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    assert!(sink.has_errors());

    let mut cobolx_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cobolx_cfg.format_variant = SourceFormatVariant::CobolX;
    let _ignored = normalize_text(
        fid,
        "\u{000a}*CONTROL NOSOURCE\u{000a}      MOVE A TO B.\u{000a}",
        SourceFormat::Fixed,
        &cobolx_cfg,
        DebugLinePolicy::CompileDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );

    let mut term_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    term_cfg.format_variant = SourceFormatVariant::Terminal;
    let _ignored = normalize_text(
        fid,
        "    $SET CONSTANT K 1\u{000a}\u{005c}d    MOVE A TO B.\u{000a}",
        SourceFormat::Fixed,
        &term_cfg,
        DebugLinePolicy::CompileDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );

    let _ignored = normalize_text(
        fid,
        "      *> gcobol\u{000a}]\u{000a}      *CONTROL LIST\u{000a}      d DISPLAY 'X'\u{000a}      DNOTDBG\u{000a}       MOVE A TO B.\u{000a}",
        SourceFormat::Auto,
        &DialectConfig::for_dialect(Dialect::Cobol2023),
        DebugLinePolicy::CompileDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
}

/// Closes remaining `copy.rs`, `pseudo_text.rs`, `cdf.rs`, and `listing.rs` micro-branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn micro_branches_copy_pseudo_cdf_and_listing() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("coblang_10a_micro_{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("caseonly.inc"), "       01 C PIC X.\u{000a}")?;
    let fs_res = FilesystemCopybookResolver {
        include_dirs: vec![],
        extra_extensions: vec![String::from(".inc"), String::from(".toml")],
        cob_copy_dir: None,
        library_dirs: BTreeMap::new(),
    };
    assert!(fs_res.resolve_copybook("CASEONLY", None, &dir).is_err());
    let _ignored = fs_res.resolve_copybook("Cargo", None, Path::new(""));
    let _ignored = std::fs::remove_dir_all(&dir);

    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "m2.cob",
        Path::new("."),
        "$SET CONSTANT MULTI_TOK 1(2)\u{000a}MOVE MULTI_TOK TO X.\u{000a}",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;

    let fid = FileId::new(0);
    let dummy_span = coblang_common::SourceSpan::new(
        fid,
        coblang_common::ByteOffset::ZERO,
        coblang_common::ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let pt = normalize_text(
        fid,
        "REPLACE ==DROP== BY ====, LEADING , 'PFX-' , BY , 'NEW-', ==\u{0022}dq-\u{0022}== BY ==ok-==, =='sq-'== BY ==ok-==.\u{000a}DROP DROP(1) 'sq-'A 'PLAIN' \u{0022}dq-\u{0022}B\u{000a}REPLACE A IN 'LIT' BY ==X==.\u{000a}",
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    let pt_toks = tokenize_normalized_lines(&pt, &mut sink);
    let _ignored = apply_replace_statements_with_mode(
        &pt_toks,
        500,
        PartialReplaceLiteralMode::DefaultOk,
        &mut sm,
        &mut sink,
    )?;
    let tight_word = coblang_pp::PpToken {
        text: String::from("TIGHT0"),
        kind: coblang_pp::PpTokenKind::Word,
        spacing: coblang_pp::SpacingHint::Tight,
        zone: coblang_pp::MarginZone::FreeFlow,
        span: dummy_span,
    };
    let tight_lit = coblang_pp::PpToken {
        text: String::from("'TAG-'"),
        kind: coblang_pp::PpTokenKind::StringLiteral,
        spacing: coblang_pp::SpacingHint::Tight,
        zone: coblang_pp::MarginZone::FreeFlow,
        span: dummy_span,
    };
    let q_rule = ReplacementRule {
        kind: ReplacementPatternKind::FullSequence,
        pattern: vec![String::from("'tag-'")],
        replacement: vec![tight_word.clone()],
    };
    let _ignored = apply_replacement_rules(
        std::slice::from_ref(&tight_word),
        std::slice::from_ref(&q_rule),
    );
    let _ignored = apply_replacement_rules(&[tight_lit, tight_word], &[q_rule]);
    Ok(())
}

/// Closes remaining `cdf.rs`, `copy.rs` multi-token constant, and `listing.rs` micro-branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn micro_branches_cdf_multi_token_and_listing() -> Result<()> {
    let fid = FileId::new(0);
    let dummy_span = coblang_common::SourceSpan::new(
        fid,
        coblang_common::ByteOffset::ZERO,
        coblang_common::ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);

    let mut cenv = CdfEnv::new();
    let mut cdf_lines = normalize_text(
        fid,
        "$XFD DATE\u{000a}>>IMP \u{0022}unclosed\u{000a}>>IMP FOO\u{0022}BAR\u{0022} BAZ'QUX'\u{000a}>>DEFINE PRE1 AS 1\u{000a}>>DEFINE PRE1 AS PARAMETER OVERRIDE\u{000a}$SET CONSTANT MULTI_TOK A:B\u{000a}MOVE 2 * MULTI_TOK TO X.\u{000a}",
        SourceFormat::Free,
        &dcfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    if let Some(mut extra) = cdf_lines.last().cloned() {
        extra.code = String::from("MOVE MULTI_TOK *> inline comment");
        cdf_lines.push(extra.clone());
        extra.indicator = LineIndicator::VendorDirectiveDollar;
        extra.code = String::from("UNKNOWN");
        cdf_lines.push(extra);
    }
    let _ignored = process_cdf_lines(&cdf_lines, &mut cenv, &mut sink);
    let multi_ref = coblang_pp::PpToken {
        text: String::from("MULTI_TOK"),
        kind: coblang_pp::PpTokenKind::Word,
        spacing: coblang_pp::SpacingHint::Tight,
        zone: coblang_pp::MarginZone::FreeFlow,
        span: dummy_span,
    };
    let mut copy_stack = Vec::new();
    let _ignored = coblang_pp::copy::expand_copy_tokens(
        &[multi_ref],
        Path::new("."),
        &pp_cfg,
        &mut cenv,
        &mut sm,
        &mut sink,
        &mut copy_stack,
    )?;

    render_listing_eof_and_space_edges(&dcfg, dummy_span)?;
    Ok(())
}

/// Exercises `listing.rs` EOF-truncated `DATA`/`PROCEDURE` items, blank rows, and space-first copy tokens.
///
/// # Arguments
///
/// * `dcfg` - Active [`DialectConfig`].
/// * `dummy_span` - Synthetic [`coblang_common::SourceSpan`] for the injected copybook token.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn render_listing_eof_and_space_edges(
    dcfg: &DialectConfig,
    dummy_span: coblang_common::SourceSpan,
) -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    for snippet in [
        concat!(
            "\u{000a}000100\u{000a}",
            "      *CONTROL NOSOURCE, NOLIST.\u{000a}",
            "       01 HIDDEN-LINE PIC X.\u{000a}",
            "      *CONTROL SOURCE, LIST.\u{000a}",
            "       DATA DIVISION.\u{000a}",
            "       01 NO-SEC PIC X.\u{000a}",
            "       05 .\u{000a}",
            "       05 EOF-NAME",
        ),
        "       DATA DIVISION.\u{000a}       05 EOF-PIC PIC X",
        "       PROCEDURE DIVISION.\u{000a}       EOF-PARA",
    ] {
        let mut sm = SourceMap::new();
        let mut s = DiagnosticSink::new(WarningPolicy::new(), 50);
        let u =
            preprocess_source_file("eof.cob", Path::new("."), snippet, &pp_cfg, &mut sm, &mut s)?;
        let mut toks = u.tokens;
        if let Some(first_root) = u.root_lines.first() {
            let mut copy_line = first_root.clone();
            copy_line.code = String::from("COPY 'c.cpy'.");
            let mut slash_line = first_root.clone();
            slash_line.indicator = LineIndicator::CommentSlashPageEject;
            slash_line.listing_control = None;
            let mut root_with_copy = vec![copy_line, slash_line];
            root_with_copy.extend(u.root_lines);
            toks.insert(
                0,
                coblang_pp::PpToken {
                    text: String::from("CPYTOK"),
                    kind: coblang_pp::PpTokenKind::Word,
                    spacing: coblang_pp::SpacingHint::Space,
                    zone: coblang_pp::MarginZone::AreaB,
                    span: coblang_common::SourceSpan::new(
                        FileId::new(99),
                        dummy_span.start,
                        dummy_span.len,
                        ExpansionId::ROOT,
                    ),
                },
            );
            let _ignored = render_compiler_listing(
                "eof.cob",
                &root_with_copy,
                &toks,
                &s,
                ListingOptions {
                    symbols: ListingSymbols::IncludeSymbols,
                    ..ListingOptions::default()
                },
            );
        }
    }
    Ok(())
}

/// Closes remaining `format.rs` Area A/B, col-72 quote, `$SET`, `COBOLX`, and `TERMINAL` micro-branches.
#[test]
fn micro_branches_format_coverage() {
    let fid = FileId::new(0);
    let mut wp = WarningPolicy::new();
    let _ignored = wp.apply_cli_flag("-Wextra");
    let mut sink = DiagnosticSink::new(wp, 50);

    let mut area_cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    area_cfg.area_check = coblang_diag::dialect_conf::AreaCheckMode::Error;
    area_cfg.tab_stops = vec![6, 1, 4];
    let fixed_src = concat!(
        "       CONTROL DIVISION.\u{000a}",
        "       DEFAULT SECTION.\u{000a}",
        "           ACCEPT X\u{000a}",
        "           SKIP3\u{000a}",
        "           TITLE NOQUOTES\u{000a}",
        "           TITLE \u{0022}unclosed\u{000a}",
        "       ENVIRONMENT DIVISION.\u{000a}",
        "       OBJECT-COMPUTER. X.\u{000a}",
        "           SPECIAL-NAMES.\u{000a}",
        "       DATA DIVISION.\u{000a}",
        "\u{0009}\u{0009}\u{0009}\u{0009}01 TAB-PAST-STOPS PIC X.\u{000a}",
        "       $SET\u{000a}",
        "       $SETUP\u{000a}",
        "       $SET CONSTANT K 1\u{000a}",
        "       TITLE-NOT-DIRECTIVE.\u{000a}",
        "004900     THE-BIG-OL-LITERAL-ALPHABET IS 1234567890123456789012345678901\u{000a}",
        "005000-    2.\u{000a}",
        "004900     THE-BIG-OL-LITERAL-ALPHABET IS \u{0022}A+0B-1C*2D/3E=4Fl5G,6H;7I.8J\u{0022}NC2154.2\u{000a}",
        "005000-    \u{0022}SINGLE\u{0022}.\u{000a}",
        "004900     THE-BIG-OL-LITERAL-ALPHABET IS 'A+0B-1C*2D/3E=4Fl5G,6H;7I.8J'NC2154.2\u{000a}",
        "005000-    'SINGLE'.\u{000a}",
    );
    let _ignored = normalize_text(
        fid,
        fixed_src,
        SourceFormat::Fixed,
        &area_cfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );

    let mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = normalize_text(
        fid,
        "       >>SOURCE FORMAT VARIABLE\u{000a}      * var comment\u{000a}       >>SOURCE FORMAT FREE\u{000a}",
        SourceFormat::Fixed,
        &mf_cfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );

    let mut cobolx_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cobolx_cfg.format_variant = SourceFormatVariant::CobolX;
    let _ignored = normalize_text(
        fid,
        "$SET CONSTANT K 1\u{000a}-orphan\u{000a}>>DEFINE K2 AS 1\u{000a}",
        SourceFormat::Fixed,
        &cobolx_cfg,
        DebugLinePolicy::CompileDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );

    let mut term_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    term_cfg.format_variant = SourceFormatVariant::Terminal;
    let _ignored = normalize_text(
        fid,
        ">>DEFINE K2 AS 1\u{000a}",
        SourceFormat::Fixed,
        &term_cfg,
        DebugLinePolicy::CompileDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
}

/// Closes remaining `format.rs` `acucomment` free-mode and `gcobol` `AutoExtended` micro-branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn micro_branches_format_acu_and_gcobol_auto() -> Result<()> {
    let fid = FileId::new(0);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);

    let mut acu_free_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    acu_free_cfg.apply_conf_key_value("acucomment", "yes", "<t>", 1)?;
    let _ignored = normalize_text(
        fid,
        "| standalone acu comment\u{000a}DISPLAY 'OK'\u{000a}",
        SourceFormat::Free,
        &acu_free_cfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );

    let gcobol_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = normalize_text(
        fid,
        "      >>DEFINE K AS 1\u{000a}000100 IDENTIFICATION DIVISION.\u{000a}",
        SourceFormat::Auto,
        &gcobol_cfg,
        DebugLinePolicy::StripDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    let _ignored = normalize_text(
        fid,
        "      *> gcobol\u{000a}       IDENTIFICATION DIVISION.\u{000a} [\u{000a}]\u{000a}DISPLAY 'FREE'\u{000a}      D\u{000a}      d DISPLAY 'X'\u{000a}      DNOTDBG\u{000a}           GO\u{000a}      -    BACK.\u{000a}",
        SourceFormat::Auto,
        &gcobol_cfg,
        DebugLinePolicy::CompileDebugLines,
        ExpansionId::ROOT,
        &mut sink,
    );
    Ok(())
}

/// Verifies `syn_misc/0041` (`*>` in cols 1–6), `syn_file/0052` (fixed `$XFD`), and `syn_misc/0149` (`PROGRAM-ID. replace.`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn regression_0041_0052_0149_fixed_seq_xfd_and_program_id_replace() -> Result<()> {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ControlDivision,
        FeatureDisposition::Ok,
    );
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let src = concat!(
        "       CONTROL          DIVISION.\u{000a}",
        "       REPLACE ==TEST-VAR== BY ==VAR==.\u{000a}",
        "       IDENTIFICATION   DIVISION.\u{000a}",
        "       PROGRAM-ID.      replace.\u{000a}",
        "       AUTHOR.\u{000a}",
        "           comment text\u{000a}",
        "       SOMEBODY.\u{000a}",
        "       DATA             DIVISION.\u{000a}",
        "       WORKING-STORAGE  SECTION.\u{000a}",
        "      $XFD NAME=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\u{000a}",
        "       01 TEST-VAR PIC X(2) VALUE 'OK'.\u{000a}",
        "       PROCEDURE        DIVISION.\u{000a}",
        " *>        DISPLAY VAR.\u{000a}",
        "           END PROGRAM replace.\u{000a}",
    );
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "replace.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    assert!(!sink.has_errors());
    assert!(unit.tokens.iter().any(|t| t.text == "replace"));
    assert!(unit.tokens.iter().any(|t| t.text == "DISPLAY"));
    assert!(unit.tokens.iter().any(|t| t.text == "VAR"));

    let xfd_err =
        "      $XFD NAME=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\u{000a}";
    let mut s2 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "xfd.cob",
        Path::new("."),
        xfd_err,
        &pp_cfg,
        &mut sm,
        &mut s2,
    )?;
    assert!(s2.has_errors());

    let col7_dollar_err = "      $    DISPLAY 'COMMENTDOLLAR' END-DISPLAY\u{000a}";
    let mut s3 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "prog2.cob",
        Path::new("."),
        col7_dollar_err,
        &pp_cfg,
        &mut sm,
        &mut s3,
    )?;
    assert!(
        s3.diagnostics()
            .iter()
            .any(|d| d.message.contains("invalid indicator '$' at column 7"))
    );
    Ok(())
}

/// Covers `preprocess_source_file_with_env`, `>>IF ... [IS] [NOT] SET`, `P64`, VCS conflict markers,
/// `$SET`/`>>SET SOURCEFORMAT` validation, `>>COBOL-WORDS`, and `.` before `,`/`;`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cdf_set_p64_conflict_markers_and_sourceformat_validation_coverage() -> Result<()> {
    let _ignored = CdfEnv::with_defines(&[]);
    let mem = InMemoryCopybookResolver::new();
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &gnu_cfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };

    let src = concat!(
        "<<<<<<< HEAD\n",
        "=======\n",
        ">>>>>>> branch\n",
        "       <<<<<<<<\n",
        " >>>>>>> some note\n",
        "000100 >>D DISPLAY \"SEQDBG\".\n",
        "  >>IF TRUE\n",
        "  >>END-IF\n",
        "000200 >>DEFINE ENV_P AS PARAMETER OVERRIDE\n",
        "       >>IF P64 SET AND ENV_P IS SET AND UNDEF_V NOT SET AND UNDEF_V IS NOT SET\n",
        "       >>COBOL-WORDS EQUATE \"A\" WITH \"B\"\n",
        "       ID,;DIVISION;,.,;\n",
        "       PROGRAM-ID,;.;,p1;,.;,\n",
        "       >>END-IF\n",
        "       $SET SOURCEFORMAT(COBOL85).\n",
        "       $SET SOURCEFORMAT'FREE'\n",
        "$SET SOURCEFORMAT\"FIXED\"\n",
        "       $SET SSRANGE SOURCEFORMAT \"VARIABLE\"\n",
        ">>SET SOURCEFORMAT AS FIXED\n",
        "       >>SET SOURCEFORMAT\n",
        "       >>SETUP\n",
        "       >>BOGUS_GNU\n",
        "       >>>>>>> free_chev\n",
        "       $SET SOURCEFORMAT()\n",
        "       $SET SOURCEFORMAT(FREE\n",
        "       $SET SOURCEFORMAT\"hi!\"\n",
        "       $SET SOURCEFORMAT'mis-matched\"\n",
        "       $SET SOURCEFORMAT\"\n",
        "       $SET SOURCEFORMAT '\n",
        "       $SET SOURCEFORMAT=FREE\n",
    );
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let env_pairs = vec![(String::from("ENV_P"), String::from("WHITE"))];
    let unit = coblang_pp::preprocess_source_file_with_env(
        coblang_pp::PreprocessSourceInput::new("conf_sf.cob", Path::new("."), src),
        &pp_cfg,
        &env_pairs,
        PreprocessLimits::default(),
        &mut sm,
        &mut sink,
    )?;
    assert!(
        unit.tokens
            .iter()
            .any(|t| t.kind == coblang_pp::PpTokenKind::Period && t.text == ".")
    );
    for expected in [
        "version control conflict marker in file",
        "ignoring invalid directive: '>> some'",
        "ignoring invalid directive: '>>BOGUS_GNU'",
        "invalid SOURCEFORMAT directive option 'hi!'",
        "invalid SOURCEFORMAT directive option ''",
        "unexpected period",
    ] {
        assert!(sink.diagnostics().iter().any(|d| d.message == expected));
    }
    Ok(())
}

/// Covers `-frelax-syntax-checks` period warnings on `>>SET SOURCEFORMAT` and `>`-prefixed directives in ISO mode.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn relaxed_sourceformat_period_and_iso_chevron_warning_coverage() -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    let mut gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_cfg.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let rel_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &gnu_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm_rel = SourceMap::new();
    let mut sink_rel = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "rel_sf.cob",
        Path::new("."),
        ">>SET SOURCEFORMAT \"FIXED\".\n       000100 >>D DISPLAY \"STRIPPED\".\n       >>>>>>> raw\n",
        &rel_pp_cfg,
        &mut sm_rel,
        &mut sink_rel,
    )?;
    assert!(!sink_rel.has_errors());
    assert!(sink_rel.warning_count() >= 2);

    let c23_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let c23_pp = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &c23_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm_c23 = SourceMap::new();
    let mut sink_c23 = DiagnosticSink::new(WarningPolicy::new(), 20);
    let _ignored = preprocess_source_file(
        "c23_chev.cob",
        Path::new("."),
        "   >>>>>>> chev_c23\n",
        &c23_pp,
        &mut sm_c23,
        &mut sink_c23,
    )?;
    assert_eq!(sink_c23.warning_count(), 1);
    Ok(())
}

/// Closes remaining `format.rs` branches (`AutoExtended` switches, `>>SOURCE` forms, `Auto` short headers, Area A checks).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn format_auto_source_and_area_a_branch_closure() -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let auto_c23 = PreprocessConfig {
        initial_format: SourceFormat::Auto,
        dialect_config: &c23,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);

    // `AutoExtended` inline `$SET ... SOURCEFORMAT"FREE"`, `"FIXED"`, and `"COBOL85"`, plus `>>SOURCE FORMAT FREE`/`FIXED`.
    let src_auto = concat!(
        "      >>DEFINE K AS 1\n",
        "PROGRAM-ID. A1.\n",
        "$SET NOSEQ SOURCEFORMAT\"FREE\"\n",
        "$SET NOSEQ SOURCEFORMAT\"FIXED\"\n",
        "      $SET NOSEQ SOURCEFORMAT\"COBOL85\"\n",
        "       PROCEDURE DIVISION.\n",
        "       .\n",
        "       ENTRY 'E1'.\n",
        "       END-IF\n",
    );
    let _ignored = preprocess_source_file(
        "a1.cob",
        Path::new("."),
        src_auto,
        &auto_c23,
        &mut sm,
        &mut sink,
    )?;
    assert!(sink.has_errors());

    // `AutoExtended` standalone `>>SOURCE`, `>>SOURCE FORMAT`, `>>SOURCE FORMAT IS`, quoted `'FREE'`/`"FREE"`, `>>SOURCE-COMPUTER`, `>>SOURCE FORMAT FREE`.
    let mut sink2 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let src_sdir = concat!(
        "PROGRAM-ID. A2.\n",
        ">>SOURCE\n",
        ">>SOURCE FORMAT\n",
        ">>SOURCE FORMAT IS\n",
        ">>SOURCE FORMAT \"FREE\"\n",
        ">>SOURCE FORMAT 'FREE'\n",
        ">>SOURCE-COMPUTER.\n",
        ">>SOURCE FORMAT FREE\n",
        ">>SOURCE FORMAT COBOL85\n",
    );
    let _ignored = preprocess_source_file(
        "a2.cob",
        Path::new("."),
        src_sdir,
        &auto_c23,
        &mut sm,
        &mut sink2,
    )?;
    assert!(sink2.error_count() >= 5);

    // Short first line (`<= 6` chars) in `Auto` both with and without fixed-indented body lines.
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let auto_gnu = PreprocessConfig {
        initial_format: SourceFormat::Auto,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sink3 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "s_fix.cob",
        Path::new("."),
        "ID.\n\n*> cmt\n>>DEFINE Z AS 1\nSHORT\n       PROGRAM-ID. P.\n",
        &auto_gnu,
        &mut sm,
        &mut sink3,
    )?;
    let _ignored = preprocess_source_file(
        "s_free.cob",
        Path::new("."),
        "ID.\nPROGRAM-ID. P.\n",
        &auto_gnu,
        &mut sm,
        &mut sink3,
    )?;
    Ok(())
}

/// Closes remaining `listing.rs` branches (`render_compiler_listing_with_sources`, raw copybook tabs/CRLF, multiline `COPY`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn listing_with_sources_and_multiline_copy_closure() -> Result<()> {
    use coblang_pp::{
        HeaderVisibility, ListingOptions, ListingSymbols, MessageVisibility,
        render_compiler_listing_with_sources,
    };

    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "raw.cpy",
        "raw.cpy",
        "\t01 CPY-A PIC X.\r\n   \n01 CPY-B PIC X.\n",
    );
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let src = concat!(
        "       IDENTIFICATION DIVISION.\n",
        "       PROGRAM-ID. L1.\n",
        "       DATA DIVISION.\n",
        "       WORKING-STORAGE SECTION.\n",
        "       COPY 'raw.cpy'\n",
        "      * mid-copy comment\n",
        "           REPLACING ==CPY-A . X== BY ==WS-A==\n",
        "                     ==Z== BY ==Y=1==.\n",
        "       COPY \"raw.cpy\".\n",
    );
    let unit = preprocess_source_file("l1.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;

    // `HideHeader` + `HideMessages` + `OmitSymbols` (and `IncludeSymbols`, plus empty lines).
    let quiet_opts = ListingOptions {
        header: HeaderVisibility::HideHeader,
        messages: MessageVisibility::HideMessages,
        symbols: ListingSymbols::OmitSymbols,
        ..ListingOptions::default()
    };
    let txt_raw = render_compiler_listing_with_sources(
        "l1.cob",
        &unit.root_lines,
        &unit.tokens,
        Some(&sm),
        8,
        &sink,
        quiet_opts,
    );
    assert!(txt_raw.contains("000001C "));
    assert!(txt_raw.contains("000002C\n"));

    let sym_opts = ListingOptions {
        symbols: ListingSymbols::IncludeSymbols,
        ..quiet_opts
    };
    for opts_alt in [
        sym_opts,
        ListingOptions {
            header: HeaderVisibility::HideHeader,
            messages: MessageVisibility::ShowMessages,
            ..ListingOptions::default()
        },
        ListingOptions {
            header: HeaderVisibility::ShowHeader,
            messages: MessageVisibility::HideMessages,
            ..ListingOptions::default()
        },
    ] {
        let _ignored = render_compiler_listing_with_sources(
            "l1.cob",
            &unit.root_lines,
            &unit.tokens,
            Some(&sm),
            8,
            &sink,
            opts_alt,
        );
    }
    let _ignored =
        render_compiler_listing_with_sources("e.cob", &[], &[], Some(&sm), 8, &sink, quiet_opts);
    verify_listing_fallbacks(&unit, &sm, &sink);
    Ok(())
}

/// Exercises missing-`FileId` `source_map` fallback and unclosed multiline `COPY` at EOF.
///
/// # Arguments
///
/// * `unit` - Preprocessed unit with `COPY` lines.
/// * `sm` - Populated [`SourceMap`].
/// * `sink` - Diagnostic sink.
fn verify_listing_fallbacks(
    unit: &coblang_pp::PreprocessedUnit,
    sm: &SourceMap,
    sink: &DiagnosticSink,
) {
    use coblang_pp::{ListingOptions, render_compiler_listing_with_sources};

    let empty_sm = SourceMap::new();
    let _ignored = render_compiler_listing_with_sources(
        "l1.cob",
        &unit.root_lines,
        &unit.tokens,
        Some(&empty_sm),
        8,
        sink,
        ListingOptions::default(),
    );
    let mut unclosed_lines = unit.root_lines.clone();
    if let Some(last) = unclosed_lines.last_mut() {
        last.code = String::from("COPY 'unclosed'");
    }
    let _ignored = render_compiler_listing_with_sources(
        "u.cob",
        &unclosed_lines,
        &[],
        Some(sm),
        8,
        sink,
        ListingOptions::default(),
    );
}

/// Verifies `syn_misc/0062_redundant_periods` consecutive periods on `REPLACE ==a== BY ==b==..` and `COPY a..`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn regression_0062_consecutive_periods_on_replace_and_copy() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(None, "a", "a.cpy", "       01  var PIC X\u{000a}");
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let src = concat!(
        "       IDENTIFICATION   DIVISION.\u{000a}",
        "       PROGRAM-ID.      prog.\u{000a}",
        "       DATA DIVISION.\u{000a}",
        "       WORKING-STORAGE SECTION.\u{000a}",
        "       REPLACE ==a== BY ==b==.. *> comment\u{000a}",
        "       COPY a..\u{000a}",
    );
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit =
        preprocess_source_file("prog.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    assert!(!sink.has_errors());
    assert!(unit.tokens.iter().any(|t| t.text == "var"));
    Ok(())
}

/// Verifies `$SET TRACE` / `NOTRACE` / `NO-TRACE` turn records and `>>COBOL-WORDS` / `>>CALL-CONVENTION` / `$SET` passthrough.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn stage11a_trace_set_and_directive_passthrough() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let src = concat!(
        "$SET TRACE\n",
        "$SET NOTRACE\n",
        "$SET NO-TRACE\n",
        ">>SET TRACE\n",
        ">>SET NOTRACE\n",
        ">>SET NO-TRACE\n",
        ">> COBOL-WORDS EQUATE \"FOO\" WITH \"BAR\"\n",
        ">> CALL-CONVENTION STATIC\n",
        ">>IF 0 = 1\n",
        "$SET TRACE\n",
        ">>COBOL-WORDS EQUATE \"SKIP\" WITH \"DEAD\"\n",
        ">>CALL-CONVENTION COBOL\n",
        ">>END-IF\n",
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. T11A.\n",
    );
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit =
        preprocess_source_file("t11a.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    assert!(!sink.has_errors());

    let trace_states: Vec<TurnCheckingState> = unit
        .cdf_env
        .turn_records
        .iter()
        .filter(|r| r.exception_names == [String::from("COB-TRACE")])
        .map(|r| r.state)
        .collect();
    assert_eq!(
        trace_states,
        vec![
            TurnCheckingState::Enabled,
            TurnCheckingState::Disabled,
            TurnCheckingState::Disabled,
            TurnCheckingState::Enabled,
            TurnCheckingState::Disabled,
            TurnCheckingState::Disabled,
        ]
    );
    assert_eq!(
        unit.active_lines
            .iter()
            .filter(|l| l.code.contains("COBOL-WORDS"))
            .count(),
        1
    );
    assert_eq!(
        unit.active_lines
            .iter()
            .filter(|l| l.code.contains("CALL-CONVENTION"))
            .count(),
        1
    );
    assert_eq!(
        unit.active_lines
            .iter()
            .filter(|l| {
                l.indicator == LineIndicator::VendorDirectiveDollar
                    && l.code.trim_start().starts_with("SET")
            })
            .count(),
        3
    );
    assert!(
        !unit
            .tokens
            .iter()
            .any(|t| t.text == "COBOL-WORDS" || t.text == "CALL-CONVENTION")
    );
    Ok(())
}

/// Verifies `render_compiler_listing_with_sources` leading `TITLE`, multiline `COPY`, and raw copybook tab/blank rows.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn stage11a_listing_tab_and_banner_edge_cases() -> Result<()> {
    use coblang_pp::render_compiler_listing_with_sources;

    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mut mem = InMemoryCopybookResolver::new();
    mem.insert(
        None,
        "TABBOOK",
        "tabbook.cpy",
        "\t01 TAB-VAR PIC X.\r\n\t   \r\n",
    );
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let src = concat!(
        "TITLE \"Custom Listing Banner\"\n",
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. T11B.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "COPY\n",
        "  TABBOOK.\n",
        "PROCEDURE DIVISION.\n",
        "    STOP RUN.\n",
    );
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit =
        preprocess_source_file("t11b.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    assert!(!sink.has_errors());

    let listing = render_compiler_listing_with_sources(
        "t11b.cob",
        &unit.root_lines,
        &unit.tokens,
        Some(&sm),
        4,
        &sink,
        ListingOptions {
            width: ListingWidth::Wide120,
            lines_per_page: 55,
            symbols: ListingSymbols::IncludeSymbols,
            header: HeaderVisibility::ShowHeader,
            messages: MessageVisibility::ShowMessages,
        },
    );
    assert!(listing.contains("Custom Listing Banner"));
    assert!(listing.contains("000001C     01 TAB-VAR PIC X."));
    assert!(listing.contains("000002C\n"));
    Ok(())
}
