//! Split test slice `cdf_directives_and_continuations` for `conformance_10a_suite`.

use super::*;

/// Exercises remaining `cdf.rs` operators (`PATH` env, `$XFD`, `$SET`, `CONTROL DIVISION`, relational/arith ops).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cdf_remaining_operators_and_parameter_env_branches() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn format_remaining_tabs_continuations_and_directives_branches() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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

/// Closes remaining `format.rs` Area A/B, col-72 quote, `$SET`, `COBOLX`, and `TERMINAL` micro-branches.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn micro_branches_format_coverage() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
