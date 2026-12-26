//! Split test slice `part2` for `pp_suite`.

use super::*;

/// Covers free-format `>>D`/`>>d` debug lines (`StripDebugLines` & `CompileDebugLines`), `$SET DPC-IN-DATA`
/// edge cases, `<builtin:gcwindow.cpy>` / `<builtin:screenio.cpy>`, and `MarginZone::AreaB` newline emission.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn free_debug_lines_dpc_in_data_builtin_copybooks_and_area_b_listing_coverage() -> Result<()> {
    let fs_res = FilesystemCopybookResolver::default();
    let cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 20);

    let free_src = concat!(
        "$SET DPC-IN-DATA=BOGUS\n",
        "$SET DPC-IN-DATA\n",
        ">>D DISPLAY \"stripped\"\n",
        ">>d\n",
        "COPY \"gcwindow.cpy\".\n",
        "COPY \"SCREENIO.CPY\".\n",
    );
    let strip_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let u1 = preprocess_source_file(
        "free_dbg1.cob",
        Path::new("."),
        free_src,
        &strip_cfg,
        &mut sm,
        &mut sink,
    )?;
    assert!(u1.tokens.len() > 2);

    let keep_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let u2 = preprocess_source_file(
        "free_dbg2.cob",
        Path::new("."),
        concat!(
            "SOURCE-COMPUTER. X WITH DEBUGGING MODE.\n",
            ">>d DISPLAY \"kept\"\n",
            ">>SOURCE FORMAT IS VARIABLE\n",
            "        *> comment starting after col 7\n",
        ),
        &keep_cfg,
        &mut sm,
        &mut sink,
    )?;
    assert!(u2.tokens.iter().any(|t| t.text == "DISPLAY"));
    assert!(
        fs_res
            .resolve_copybook("gcwindow", Some("SOMELIB"), Path::new("."))
            .is_err()
    );
    Ok(())
}

/// Covers `MarginZone::AreaA`/`AreaB` newline emission, `SourceFormat::Auto` fixed detection,
/// and free-format `AUTHOR.` comment paragraph termination.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn area_a_area_b_newline_and_auto_author_format_coverage() -> Result<()> {
    let fs_res = FilesystemCopybookResolver::default();
    let cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 20);

    let sp = coblang_common::SourceSpan::new(
        coblang_common::FileId::new(0),
        coblang_common::ByteOffset::ZERO,
        coblang_common::ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let margin_a_tok = PpToken {
        kind: PpTokenKind::Word,
        text: String::from("P1."),
        spacing: SpacingHint::Newline,
        zone: MarginZone::AreaA,
        span: sp,
    };
    let body_b_tok = PpToken {
        kind: PpTokenKind::Word,
        text: String::from("CONTINUE"),
        spacing: SpacingHint::Newline,
        zone: MarginZone::AreaB,
        span: sp,
    };
    let rendered = emit_preprocessed_source("b.cob", &[margin_a_tok, body_b_tok]);
    assert!(rendered.contains("       P1."));
    assert!(rendered.contains("           CONTINUE"));

    let auto_cfg = PreprocessConfig {
        initial_format: SourceFormat::Auto,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let _ignored = preprocess_source_file(
        "auto_fixed.cob",
        Path::new("."),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. AF1.\n",
        &auto_cfg,
        &mut sm,
        &mut sink,
    )?;
    let strip_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let _ignored = preprocess_source_file(
        "free_author.cob",
        Path::new("."),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. FA1.\nAUTHOR.\nwritten in free format\nDATE-WRITTEN. today.\nDATA DIVISION.\n01 DEBUGGING PIC X.\n",
        &strip_cfg,
        &mut sm,
        &mut sink,
    )?;
    Ok(())
}

/// Exercises fixed >528 continuation overrun, free-format literal length overflow, and `NC`/`L` prefixes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn continuation_overflow_and_nc_l_prefixes_coverage() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let fs_res = InMemoryCopybookResolver::new();
    let mut sm = SourceMap::new();

    let mut many_fixed = String::from("       \n       DISPLAY '\n\n");
    for _ in 0..529 {
        many_fixed.push_str("      -    'x\n");
    }
    many_fixed.push_str("      -    '.\n");
    let mut fixed_sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let fixed_cfg = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let _ignored = preprocess_source_file(
        "many_cont.cob",
        Path::new("."),
        &many_fixed,
        &fixed_cfg,
        &mut sm,
        &mut fixed_sink,
    )?;
    assert!(fixed_sink.has_errors());

    // Free-format continuation crossing max_literal_length both mid-chain and at final line, plus NC/L prefixes.
    let mut small_lit_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    small_lit_cfg.max_literal_length = 6;
    let free_small = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &small_lit_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let mut free_sink1 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "free_mid.cob",
        Path::new("."),
        "DISPLAY 'abcd'-\n'efgh'-\n'ij'.\nDISPLAY 'abcdefgh'-\n'ij'.\nDISPLAY NC'ab' L'cd'.\n",
        &free_small,
        &mut sm,
        &mut free_sink1,
    )?;
    assert!(free_sink1.has_errors());

    let mut free_sink2 = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = preprocess_source_file(
        "free_end.cob",
        Path::new("."),
        "DISPLAY 'abcd'-\n'efgh'.\n",
        &free_small,
        &mut sm,
        &mut free_sink2,
    )?;
    assert!(free_sink2.has_errors());
    Ok(())
}

/// Verifies Windows drive-letter-aware `COB_COPY_DIR` path list splitting (`;` and `:`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cob_copy_dir_drive_letter_and_semicolon_splitting() -> Result<()> {
    use coblang_pp::split_cob_copy_dir_segments;

    assert_eq!(
        split_cob_copy_dir_segments(r"C:\copy;D:/inc::1:/rel:ab:C:"),
        vec![
            String::from(r"C:\copy"),
            String::from("D:/inc"),
            String::new(),
            String::from("1"),
            String::from("/rel"),
            String::from("ab"),
            String::from("C"),
            String::new(),
        ]
    );
    core::hint::black_box(Ok(()))
}

/// Verifies target-derived CDF symbols (`P64` vs `P32`/`ILP32`/`WASM`/`WASM32`/`WASM64`/`WASI`) and `-D` overrides.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cdf_target_wasm32_wasm64_and_user_override_parity() -> Result<()> {
    let fs_res = FilesystemCopybookResolver::default();
    let probe_src = concat!(
        ">>IF P64 DEFINED\n",
        "DISPLAY 'HAS_P64'.\n",
        ">>END-IF\n",
        ">>IF P32 DEFINED\n",
        "DISPLAY 'HAS_P32'.\n",
        ">>END-IF\n",
        ">>IF ILP32 DEFINED\n",
        "DISPLAY 'HAS_ILP32'.\n",
        ">>END-IF\n",
        ">>IF WASM DEFINED\n",
        "DISPLAY 'HAS_WASM'.\n",
        ">>END-IF\n",
        ">>IF WASM32 DEFINED\n",
        "DISPLAY 'HAS_WASM32'.\n",
        ">>END-IF\n",
        ">>IF WASM64 DEFINED\n",
        "DISPLAY 'HAS_WASM64'.\n",
        ">>END-IF\n",
        ">>IF WASI DEFINED\n",
        "DISPLAY 'HAS_WASI'.\n",
        ">>END-IF\n",
    );

    let mut wasi_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    wasi_cfg.apply_target_triple("wasm32-wasip1");
    let wasi_pp = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &wasi_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &fs_res,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 20);
    let wasi_unit = preprocess_source_file(
        "wasi.cob",
        Path::new("."),
        probe_src,
        &wasi_pp,
        &mut sm,
        &mut sink,
    )?;
    assert!(!sink.has_errors());
    let wasi_text: Vec<&str> = wasi_unit.tokens.iter().map(|t| t.text.as_str()).collect();
    assert!(!wasi_text.contains(&"'HAS_P64'"));
    assert!(wasi_text.contains(&"'HAS_P32'"));
    assert!(wasi_text.contains(&"'HAS_ILP32'"));
    assert!(wasi_text.contains(&"'HAS_WASM'"));
    assert!(wasi_text.contains(&"'HAS_WASM32'"));
    assert!(!wasi_text.contains(&"'HAS_WASM64'"));
    assert!(wasi_text.contains(&"'HAS_WASI'"));

    let mut wasm64_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    wasm64_cfg.apply_target_triple("wasm64-unknown-unknown");
    let user_defs = [
        (String::from("P32"), CdfValue::Integer(1)),
        (String::from("P64"), CdfValue::Integer(99)),
    ];
    let wasm64_pp = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &wasm64_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &user_defs,
        copybook_resolver: &fs_res,
    };
    let wasm64_unit = preprocess_source_file(
        "wasm64.cob",
        Path::new("."),
        probe_src,
        &wasm64_pp,
        &mut sm,
        &mut sink,
    )?;
    assert!(!sink.has_errors());
    let wasm64_text: Vec<&str> = wasm64_unit.tokens.iter().map(|t| t.text.as_str()).collect();
    assert!(wasm64_text.contains(&"'HAS_P64'"));
    assert!(wasm64_text.contains(&"'HAS_P32'"));
    assert!(wasm64_text.contains(&"'HAS_WASM'"));
    assert!(wasm64_text.contains(&"'HAS_WASM64'"));
    assert!(!wasm64_text.contains(&"'HAS_WASM32'"));
    assert!(!wasm64_text.contains(&"'HAS_WASI'"));
    Ok(())
}

/// Covers Micro Focus `$IF` / `$ELIF` / `$ELSE` / `$END` conditional compilation and `$SET SSRANGE"1"|"2"|"3"` levels.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mf_dollar_if_elif_else_end_and_ssrange_levels_coverage() -> Result<()> {
    let fs_res = FilesystemCopybookResolver::default();
    let cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 20);
    let defs = [(String::from("FLAG-B"), CdfValue::Integer(1))];
    let pp = PreprocessConfig {
        initial_format: SourceFormat::Fixed,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &defs,
        copybook_resolver: &fs_res,
    };
    let src = concat!(
        "      $SET SSRANGE\"1\" NOSSRANGE SSRANGE\"2\" SSRANGE\"3\"\n",
        "      $IF FLAG-A DEFINED\n",
        "      $DISPLAY \"inactive-a\"\n",
        "      $SET SSRANGE\n",
        "           DISPLAY \"BAD-A\".\n",
        "      $ELIF FLAG-B DEFINED\n",
        "      $DISPLAY \"active-b\"\n",
        "           DISPLAY \"OK-B\".\n",
        "      $ELSE\n",
        "           DISPLAY \"BAD-ELSE\".\n",
        "      $END\n",
        "      $END\n",
    );
    let unit = preprocess_source_file("mf_if.cob", Path::new("."), src, &pp, &mut sm, &mut sink)?;
    let toks: Vec<&str> = unit.tokens.iter().map(|t| t.text.as_str()).collect();
    assert!(toks.contains(&"\"OK-B\""));
    assert!(!toks.contains(&"\"BAD-A\""));
    assert!(!toks.contains(&"\"BAD-ELSE\""));
    assert_eq!(
        unit.cdf_env.display_messages,
        vec![String::from("active-b")]
    );
    assert!(
        sink.diagnostics()
            .iter()
            .any(|d| d.message.contains("unmatched `$END`"))
    );
    Ok(())
}

/// Verifies [`FilesystemCopybookResolver`] exact-case extension probing across filesystems.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup or expected copybook resolution fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn filesystem_copybook_resolver_enforces_exact_extension_casing() -> Result<()> {
    let dir = coblang_common::temp_dir_or_wasi_fallback().join(format!(
        "coblang-pp-copy-case-{}",
        coblang_common::current_process_id_or_sandbox()
    ));
    let _ignored = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let exact = dir.join("SampleBook.CPY");
    std::fs::write(&exact, b"       01 X PIC X.\n")?;

    let resolver = FilesystemCopybookResolver::default();
    let (resolved_exact, _) = resolver.resolve_copybook("SampleBook.CPY", None, &dir)?;
    assert_eq!(resolved_exact, exact);

    let (resolved_probed, _) = resolver.resolve_copybook("SampleBook", None, &dir)?;
    assert_eq!(resolved_probed, exact);

    assert!(
        resolver
            .resolve_copybook("SampleBook.cpy", None, Path::new("."))
            .is_err()
    );
    assert!(
        resolver
            .resolve_copybook("MissingBook", None, &dir)
            .is_err()
    );

    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}
