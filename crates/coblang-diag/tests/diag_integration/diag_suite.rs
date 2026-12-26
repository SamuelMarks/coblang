//! Integration tests for `diag_suite` (diag suite).

use coblang_common::{
    ByteLength, ByteOffset, CoblangError, DiagnosticSeverity, Dialect, ExpansionId, FileId, Result,
    SourceSpan, SymbolId,
};
use coblang_diag::{
    AssignClauseDefault, BinaryByteOrder, BinarySizePolicy, Diagnostic, DiagnosticCode,
    DiagnosticSink, DialectConfig, DisplayFormatMode, ExpansionKind, FeatureDisposition,
    OdoComplexity, PerformReturnStyle, RedefinesChainPolicy, RelaxedSyntaxMode, SourceMap,
    StickyLinkageMode, SymbolInterner, TruncationMode, WarningGroup, WarningPolicy,
};

/// Exercises case-insensitive interning, original spelling lookup, capacity limits, and errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn symbol_interner_full_branch_coverage() -> Result<()> {
    let mut interner = SymbolInterner::default();
    assert!(interner.is_empty());
    assert_eq!(interner.len(), 0);
    assert!(interner.lookup("Ws-Count").is_none());

    let id1 = interner.intern("Ws-Count")?;
    let id2 = interner.intern("WS-COUNT")?;
    assert_eq!(id1, id2);
    assert!(!interner.is_empty());
    assert_eq!(interner.len(), 1);
    assert_eq!(interner.lookup("ws-count"), Some(id1));
    assert_eq!(interner.resolve_canonical(id1)?, "WS-COUNT");
    assert_eq!(interner.resolve_original(id1)?, "Ws-Count");

    let bogus = SymbolId::new(99);
    assert!(interner.resolve_canonical(bogus).is_err());
    assert!(interner.resolve_original(bogus).is_err());

    let mut tiny = SymbolInterner::with_limit(1);
    let _ignored = tiny.intern("FIRST")?;
    assert!(tiny.intern("SECOND").is_err());
    Ok(())
}

/// Exercises `SourceMap` line/column lookup (LF & CRLF), expansion unwinding, and table limits.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn source_map_and_expansion_chain_branch_coverage() -> Result<()> {
    let mut sm = SourceMap::default();
    let main_id = sm.add_file(
        String::from("main.cob"),
        String::from("000100 IDENTIFICATION DIVISION.\u{000d}\u{000a}000200 COPY SUB.\u{000a}"),
    )?;
    let cpy_id = sm.add_file(
        String::from("sub.cpy"),
        String::from("       01 BAD-ITEM PIC 9(99).\u{000a}"),
    )?;

    let main_file = sm.get_file(main_id)?;
    assert_eq!(main_file.id(), main_id);
    assert_eq!(main_file.path(), "main.cob");
    assert!(main_file.content().starts_with("000100"));
    assert_eq!(main_file.line_count(), 3);

    let (l1, c1) = main_file.resolve_line_col(ByteOffset::ZERO)?;
    assert_eq!((l1.get(), c1.get()), (1, 1));
    let (l2, c8) = main_file.resolve_line_col(ByteOffset::new(40))?;
    assert_eq!((l2.get(), c8.get()), (2, 8));
    assert!(main_file.resolve_line_col(ByteOffset::new(9999)).is_err());
    assert!(sm.get_file(FileId::new(99)).is_err());

    let call_span = SourceSpan::new(
        main_id,
        ByteOffset::new(40),
        ByteLength::new(8),
        ExpansionId::ROOT,
    );
    let exp1 = sm.record_expansion(ExpansionId::ROOT, call_span, ExpansionKind::Copybook)?;
    let exp2 = sm.record_expansion(exp1, call_span, ExpansionKind::ReplaceStatement)?;
    let exp3 = sm.record_expansion(exp2, call_span, ExpansionKind::CdfDefine)?;
    let exp4 = sm.record_expansion(exp3, call_span, ExpansionKind::CdfConditional)?;

    let inner_span = SourceSpan::new(cpy_id, ByteOffset::new(10), ByteLength::new(8), exp4);
    let chain = sm.unwind_expansion_chain(inner_span)?;
    assert_eq!(chain.len(), 4);
    for (_, kind) in &chain {
        assert_ne!(kind.diagnostic_note_text(), "");
    }

    let bad_exp_span = SourceSpan::new(
        cpy_id,
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::new(99),
    );
    assert!(sm.unwind_expansion_chain(bad_exp_span).is_err());

    let bad_callsite = SourceSpan::new(
        FileId::new(99),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let exp_bad_loc =
        sm.record_expansion(ExpansionId::ROOT, bad_callsite, ExpansionKind::Copybook)?;
    let bad_loc_span = SourceSpan::new(cpy_id, ByteOffset::ZERO, ByteLength::ZERO, exp_bad_loc);
    assert!(sm.unwind_expansion_chain(bad_loc_span).is_err());

    let mut capped = SourceMap::with_limits(1, 5, 1);
    assert!(
        capped
            .add_file(String::from("too_big.cob"), String::from("123456"))
            .is_err()
    );
    let f0 = capped.add_file(String::from("ok.cob"), String::from("123"))?;
    assert!(
        capped
            .add_file(String::from("second.cob"), String::from("1"))
            .is_err()
    );
    let sp0 = SourceSpan::new(f0, ByteOffset::ZERO, ByteLength::ZERO, ExpansionId::ROOT);
    let _ignored = capped.record_expansion(ExpansionId::ROOT, sp0, ExpansionKind::Copybook)?;
    assert!(
        capped
            .record_expansion(ExpansionId::ROOT, sp0, ExpansionKind::Copybook)
            .is_err()
    );
    Ok(())
}

/// Exercises all `WarningGroup` names and `WarningPolicy` CLI transitions.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn warning_policy_cli_state_machine_coverage() -> Result<()> {
    for &grp in WarningGroup::ALL {
        let name = grp.flag_name();
        assert_eq!(WarningGroup::from_flag_name(name), Some(grp));
    }
    assert_eq!(
        WarningGroup::from_flag_name("truncation"),
        Some(WarningGroup::Truncate)
    );
    assert!(WarningGroup::from_flag_name("nonexistent").is_none());

    let mut pol = WarningPolicy::default();
    assert_eq!(
        pol.classify(WarningGroup::Obsolete),
        Some(DiagnosticSeverity::Warning)
    );
    assert_eq!(pol.classify(WarningGroup::Archaic), None);

    pol.apply_cli_flag("-Wall")?;
    assert_eq!(
        pol.classify(WarningGroup::Truncate),
        Some(DiagnosticSeverity::Warning)
    );

    pol.apply_cli_flag("-Wextra")?;
    assert_eq!(
        pol.classify(WarningGroup::Unused),
        Some(DiagnosticSeverity::Warning)
    );

    pol.apply_cli_flag("-Werror=unused")?;
    assert_eq!(
        pol.classify(WarningGroup::Unused),
        Some(DiagnosticSeverity::Error)
    );
    // Re-applying -Wall / -Wextra preserves explicit -Werror=unused promotion.
    pol.apply_cli_flag("-W")?;
    assert_eq!(
        pol.classify(WarningGroup::Unused),
        Some(DiagnosticSeverity::Error)
    );

    pol.apply_cli_flag("-Wno-error=unused")?;
    assert_eq!(
        pol.classify(WarningGroup::Unused),
        Some(DiagnosticSeverity::Warning)
    );
    // -Wno-error=<grp> on a non-promoted group leaves it unchanged.
    pol.apply_cli_flag("-Wno-error=unused")?;
    assert_eq!(
        pol.classify(WarningGroup::Unused),
        Some(DiagnosticSeverity::Warning)
    );

    pol.apply_cli_flag("-Werror=archaic")?;
    pol.apply_cli_flag("-Werror")?;
    assert_eq!(
        pol.classify(WarningGroup::Obsolete),
        Some(DiagnosticSeverity::Error)
    );

    pol.apply_cli_flag("-Wno-error")?;
    assert_eq!(
        pol.classify(WarningGroup::Archaic),
        Some(DiagnosticSeverity::Error)
    );
    pol.apply_cli_flag("-Wno-error=archaic")?;
    assert_eq!(
        pol.classify(WarningGroup::Archaic),
        Some(DiagnosticSeverity::Warning)
    );
    assert_eq!(
        pol.classify(WarningGroup::Obsolete),
        Some(DiagnosticSeverity::Warning)
    );

    pol.apply_cli_flag("-Wno-obsolete")?;
    assert_eq!(pol.classify(WarningGroup::Obsolete), None);
    pol.apply_cli_flag("-Wobsolete")?;
    assert_eq!(
        pol.classify(WarningGroup::Obsolete),
        Some(DiagnosticSeverity::Warning)
    );

    pol.apply_cli_flag("-w")?;
    assert_eq!(pol.classify(WarningGroup::Obsolete), None);
    pol.apply_cli_flag("-Wno-all")?;
    assert_eq!(pol.classify(WarningGroup::Unused), None);
    pol.apply_cli_flag("-Wfatal-errors")?;

    assert!(pol.apply_cli_flag("-Wunknown-group").is_err());
    assert!(pol.apply_cli_flag("-Wno-unknown-group").is_err());
    assert!(pol.apply_cli_flag("-Werror=unknown-group").is_err());
    assert!(pol.apply_cli_flag("-Wno-error=unknown-group").is_err());
    assert!(pol.apply_cli_flag("--not-a-warning").is_err());
    Ok(())
}

/// Exercises `GnuCOBOL`/`gcobol` warning-flag aliases and built-in `.conf` filename mappings.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn warning_and_builtin_conf_aliases_coverage() -> Result<()> {
    for (alias, grp) in [
        ("unfinished", WarningGroup::Unfinished),
        ("pending", WarningGroup::Unfinished),
        ("unsupported", WarningGroup::DialectExtension),
        ("typing", WarningGroup::Typing),
        ("strict-typing", WarningGroup::StrictTyping),
        ("segment", WarningGroup::Archaic),
        ("overlap", WarningGroup::Overlap),
        ("possible-overlap", WarningGroup::PossibleOverlap),
        ("linkage", WarningGroup::ImplicitDefine),
        ("goto-section", WarningGroup::GotoSection),
    ] {
        assert_eq!(WarningGroup::from_flag_name(alias), Some(grp));
    }
    for (fname, expected) in [
        ("default.conf", Some(Dialect::Default)),
        ("cobol60.conf", Some(Dialect::Cobol60)),
        ("cobol-60.conf", Some(Dialect::Cobol60)),
        ("cobol61.conf", Some(Dialect::Cobol61)),
        ("cobol-61.conf", Some(Dialect::Cobol61)),
        ("cobol61ext.conf", Some(Dialect::Cobol61Extended)),
        ("cobol61-extended.conf", Some(Dialect::Cobol61Extended)),
        ("cobol-61-extended.conf", Some(Dialect::Cobol61Extended)),
        ("cobol65.conf", Some(Dialect::Cobol65)),
        ("cobol-65.conf", Some(Dialect::Cobol65)),
        ("cobol68.conf", Some(Dialect::Cobol68)),
        ("cobol-68.conf", Some(Dialect::Cobol68)),
        ("cobol74.conf", Some(Dialect::Cobol74)),
        ("cobol-74.conf", Some(Dialect::Cobol74)),
        ("cobol85.conf", Some(Dialect::Cobol85)),
        ("cobol-85.conf", Some(Dialect::Cobol85)),
        ("cobol2002.conf", Some(Dialect::Cobol2002)),
        ("cobol-2002.conf", Some(Dialect::Cobol2002)),
        ("cobol2014.conf", Some(Dialect::Cobol2014)),
        ("cobol-2014.conf", Some(Dialect::Cobol2014)),
        ("cobol2023.conf", Some(Dialect::Cobol2023)),
        ("cobol-2023.conf", Some(Dialect::Cobol2023)),
        ("gnu.conf", Some(Dialect::Gnu)),
        ("ibm.conf", Some(Dialect::Ibm)),
        ("mf.conf", Some(Dialect::MicroFocus)),
        ("bs2000.conf", Some(Dialect::Bs2000)),
        ("acu.conf", Some(Dialect::Acu)),
        ("xopen.conf", Some(Dialect::XOpen)),
        ("custom.conf", None),
    ] {
        assert_eq!(DialectConfig::builtin_from_conf_filename(fname), expected);
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `DiagnosticCode`, `DiagnosticSink`, error caps, notes, and GCC/`cobc` rendering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn diagnostic_sink_and_emitter_branch_coverage() -> Result<()> {
    let all_codes = [
        DiagnosticCode::E0001Preprocessor,
        DiagnosticCode::E0002Lexical,
        DiagnosticCode::E0003Syntax,
        DiagnosticCode::E0004UndefinedSymbol,
        DiagnosticCode::E0005AmbiguousSymbol,
        DiagnosticCode::E0006InvalidPicture,
        DiagnosticCode::E0007InvalidLayout,
        DiagnosticCode::E0008TypeMismatch,
        DiagnosticCode::E0009DialectUnconformable,
        DiagnosticCode::W0001Archaic,
        DiagnosticCode::W0002Obsolete,
        DiagnosticCode::W0003Redefinition,
        DiagnosticCode::W0004Truncate,
        DiagnosticCode::W0005SourceLayout,
        DiagnosticCode::W0006GeneralWarning,
    ];
    for c in all_codes {
        assert_eq!(c.as_str().len(), 5);
    }

    let mut sm = SourceMap::new();
    let f_main = sm.add_file(String::from("prog.cob"), String::from("COPY C.\u{000a}"))?;
    let f_cpy = sm.add_file(String::from("c.cpy"), String::from("BAD.\u{000a}"))?;
    let copy_site = SourceSpan::new(
        f_main,
        ByteOffset::ZERO,
        ByteLength::new(7),
        ExpansionId::ROOT,
    );
    let exp = sm.record_expansion(ExpansionId::ROOT, copy_site, ExpansionKind::Copybook)?;
    let cpy_span = SourceSpan::new(f_cpy, ByteOffset::ZERO, ByteLength::new(3), exp);

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 1);
    assert!(!sink.has_errors());

    // Suppressed warning (Archaic is off by default) is dropped.
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0001Archaic,
        WarningGroup::Archaic,
        Some(copy_site),
        String::from("archaic construct"),
    ));
    assert_eq!(sink.warning_count(), 0);

    // Enabled warning (Obsolete is on by default) is retained.
    sink.emit(
        Diagnostic::warning(
            DiagnosticCode::W0002Obsolete,
            WarningGroup::Obsolete,
            None,
            String::from("AUTHOR is obsolete"),
        )
        .with_note(None, String::from("remove AUTHOR paragraph")),
    );
    assert_eq!(sink.warning_count(), 1);

    // Direct Note-severity diagnostic is also supported.
    sink.emit(Diagnostic {
        severity: DiagnosticSeverity::Note,
        code: DiagnosticCode::W0006GeneralWarning,
        primary_span: None,
        message: String::from("standalone note"),
        notes: Vec::new(),
        warning_group: None,
    });

    // First hard error is recorded; second hard error hits max_errors=1 cap.
    sink.emit(
        Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(cpy_span),
            String::from("unexpected token BAD"),
        )
        .with_note(Some(copy_site), String::from("while parsing copybook")),
    );
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        None,
        String::from("dropped error"),
    ));
    assert!(sink.has_errors());
    assert_eq!(sink.error_count(), 1);
    assert_eq!(sink.diagnostics().len(), 3);

    let rendered = sink.render_all(&sm)?;
    assert!(rendered.contains("coblang: warning: AUTHOR is obsolete"));
    assert!(rendered.contains("c.cpy:1:1: error: unexpected token BAD"));
    assert!(rendered.contains("prog.cob:1:1: note: in COPY included from here"));
    assert!(rendered.contains("prog.cob:1:1: note: while parsing copybook"));
    Ok(())
}

/// Exercises span-resolution error propagation paths in `DiagnosticSink::render_all`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn diagnostic_sink_span_error_propagation_coverage() -> Result<()> {
    let mut sm = SourceMap::new();
    let f_main = sm.add_file(String::from("prog.cob"), String::from("COPY C.\u{000a}"))?;

    // Propagate span error on invalid primary/expansion/note spans.
    let bad_file_span = SourceSpan::new(
        FileId::new(88),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut bad_sink = DiagnosticSink::new(WarningPolicy::new(), 5);
    bad_sink.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(bad_file_span),
        String::from("e"),
    ));
    assert!(bad_sink.render_all(&sm).is_err());

    let bad_exp_span = SourceSpan::new(
        f_main,
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::new(77),
    );
    let mut bad_exp_sink = DiagnosticSink::new(WarningPolicy::new(), 5);
    bad_exp_sink.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(bad_exp_span),
        String::from("e"),
    ));
    assert!(bad_exp_sink.render_all(&sm).is_err());

    let mut bad_note_sink = DiagnosticSink::new(WarningPolicy::new(), 5);
    bad_note_sink.emit(
        Diagnostic::error(DiagnosticCode::E0001Preprocessor, None, String::from("e"))
            .with_note(Some(bad_file_span), String::from("bad note")),
    );
    assert!(bad_note_sink.render_all(&sm).is_err());
    Ok(())
}

/// Verifies all 17 [`Dialect`] presets and pre-COBOL-85 era feature dispositions (`COBOL-60`..=`COBOL-74`).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_pre_cobol85_dialect_presets() {
    for &d in Dialect::ALL {
        let cfg = DialectConfig::for_dialect(d);
        assert_eq!(cfg.base_dialect, d);
        assert!(cfg.reserved_words.contains("MOVE"));
    }
    assert_eq!(
        DialectConfig::for_dialect(Dialect::Cobol60)
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SortStatement),
        Some(&FeatureDisposition::Unconformable)
    );
    assert_eq!(
        DialectConfig::for_dialect(Dialect::Cobol61Extended)
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SortStatement),
        Some(&FeatureDisposition::Ok)
    );
    assert_eq!(
        DialectConfig::for_dialect(Dialect::Cobol61Extended)
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SearchStatement),
        Some(&FeatureDisposition::Unconformable)
    );
    assert_eq!(
        DialectConfig::for_dialect(Dialect::Cobol65)
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SearchStatement),
        Some(&FeatureDisposition::Ok)
    );
    assert_eq!(
        DialectConfig::for_dialect(Dialect::Cobol68)
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::ConstantSection),
        Some(&FeatureDisposition::Unconformable)
    );
    assert_eq!(
        DialectConfig::for_dialect(Dialect::Cobol74)
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::ExamineStatement),
        Some(&FeatureDisposition::Obsolete)
    );
}

/// Exercises all 17 `Dialect` presets and `.conf` key/value/include parsing & error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dialect_config_presets_and_conf_parser_coverage() -> Result<()> {
    assert_pre_cobol85_dialect_presets();

    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    let conf_doc = r#"
# Top comment
include "base.conf"
includeif "missing_opt.conf"
includeif	'extra.conf'
include if-exists "missing_opt.conf"
include	'extra.conf'
name: "custom-iso#profile" # inline comment after quotes
tab-width: 4
text-column: 80
word-length: 61
pic-length: 38
reserved: MY-VERB*
reserved: MY-HARD-VERB
reserved: ALIAS=MOVE
reserved: CTX-ALIAS*=MOVE
reserved: *
not-reserved: ALTER
binary-byteorder: native
binary-byteorder: big-endian
binary-size: 1-2-4-8
binary-size: 2-4-8
binary-size: 1--8
binary-truncate: no
binary-truncate: yes
pretty-display: no
pretty-display: yes
complex-odo: yes
complex-odo: no
indirect-redefines: yes
indirect-redefines: no
larger-redefines: warning
relax-syntax-checks: yes
relax-syntax-checks: no
sticky-linkage: yes
sticky-linkage: no
perform-osvs: yes
perform-osvs: no
assign-clause: external
assign-clause: mf
assign-clause: dynamic
author-paragraph: obsolete
memory-size-clause: archaic
goto-statement-without-name: unconformable
debugging-line: skip
eject-statement: ok
stop-literal-statement: error
"#;
    cfg.load_conf_text(conf_doc, "main.conf", &mut |inc| match inc {
        "base.conf" => Ok(String::from("numeric-literal-length: 36\u{000a}")),
        "extra.conf" => Ok(String::from("# empty include\u{000a}")),
        other => Err(CoblangError::ConfigLoad {
            path: std::path::PathBuf::from(other),
            line: coblang_common::LineNumber::ONE,
            message: String::from("missing include"),
        }),
    })?;

    assert_eq!(cfg.profile_name, "custom-iso#profile");
    assert_eq!(cfg.tab_width, 4);
    assert_eq!(cfg.text_column, 80);
    assert_eq!(cfg.max_word_length, 61);
    assert_eq!(cfg.max_pic_digits, 38);
    verify_parsed_reserved_words(&cfg);
    assert_eq!(cfg.binary_byteorder, BinaryByteOrder::BigEndian);
    assert_eq!(cfg.binary_size, BinarySizePolicy::OneToEight);
    assert_eq!(cfg.binary_truncate, TruncationMode::TruncateToPic);
    assert_eq!(cfg.pretty_display, DisplayFormatMode::GnuPretty);
    assert_eq!(cfg.complex_odo, OdoComplexity::SimpleIsoOnly);
    assert_eq!(cfg.indirect_redefines, RedefinesChainPolicy::DirectOnly);
    assert_eq!(cfg.larger_redefines, FeatureDisposition::Warning);
    assert_eq!(cfg.relaxed_syntax, RelaxedSyntaxMode::Strict);
    assert_eq!(cfg.sticky_linkage, StickyLinkageMode::Disabled);
    assert_eq!(cfg.perform_style, PerformReturnStyle::IsoStack);
    assert_eq!(cfg.assign_clause, AssignClauseDefault::Dynamic);
    assert_eq!(
        cfg.feature_rules
            .get(&coblang_diag::FeatureRuleKey::AuthorParagraph),
        Some(&FeatureDisposition::Obsolete)
    );
    Ok(())
}

/// Asserts unconditional, context-sensitive (`*`), alias, and unreserved word sets on `cfg`.
///
/// # Arguments
///
/// * `cfg` - Loaded [`DialectConfig`] under test.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_parsed_reserved_words(cfg: &DialectConfig) {
    assert!(!cfg.reserved_words.contains("MY-VERB"));
    assert!(cfg.explicit_reserved_words.contains("MY-VERB*"));
    assert!(cfg.reserved_words.contains("MY-HARD-VERB"));
    assert!(cfg.reserved_words.contains("ALIAS"));
    assert!(!cfg.reserved_words.contains("CTX-ALIAS"));
    assert!(cfg.explicit_reserved_words.contains("CTX-ALIAS*=MOVE"));
    assert!(!cfg.reserved_words.contains("ALTER"));
}

/// Exercises all error branches in `DialectConfig::load_conf_text` and `apply_conf_key_value`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dialect_config_error_branches_coverage() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Default);

    // Cycle detection & empty include & missinginclude & malformed line.
    assert!(
        cfg.load_conf_text(r#"include "self.conf""#, "self.conf", &mut |_| {
            Ok(String::from(r#"include "self.conf""#))
        })
        .is_err()
    );
    assert!(
        cfg.load_conf_text(r#"include """#, "bad.conf", &mut |_| Ok(String::new()))
            .is_err()
    );
    assert!(
        cfg.load_conf_text(r#"include "missing.conf""#, "bad.conf", &mut |_| {
            Err(CoblangError::ConfigLoad {
                path: std::path::PathBuf::from("missing.conf"),
                line: coblang_common::LineNumber::ONE,
                message: String::from("not found"),
            })
        })
        .is_err()
    );
    assert!(
        cfg.load_conf_text("not_a_key_value_line", "bad.conf", &mut |_| {
            Ok(String::new())
        })
        .is_err()
    );
    assert!(
        cfg.load_conf_text("tab-width: 0", "bad_val.conf", &mut |_| Ok(String::new()))
            .is_err()
    );
    assert!(
        cfg.load_conf_text(r#"include "child_err.conf""#, "p.conf", &mut |_| {
            Ok(String::from("tab-width: 0"))
        })
        .is_err()
    );

    let invalid_pairs = [
        ("tab-width", "0"),
        ("tab-width", "abc"),
        ("text-column", "8"),
        ("text-column", "abc"),
        ("word-length", "0"),
        ("word-length", "abc"),
        ("pic-length", "0"),
        ("pic-length", "abc"),
        ("binary-byteorder", "middle-endian"),
        ("binary-size", "3-6-9"),
        ("binary-truncate", "maybe"),
        ("pretty-display", "maybe"),
        ("display-sign", "maybe"),
        ("complex-odo", "maybe"),
        ("indirect-redefines", "maybe"),
        ("larger-redefines", "maybe"),
        ("relax-syntax-checks", "maybe"),
        ("sticky-linkage", "maybe"),
        ("perform-osvs", "maybe"),
        ("assign-clause", "weird"),
        ("some-feature", "not-a-disposition"),
    ];
    for (k, v) in invalid_pairs {
        assert!(cfg.apply_conf_key_value(k, v, "<test>", 1).is_err());
    }
    assert!(
        cfg.apply_conf_key_value("sign-ebcdic", "yes", "<test>", 1)
            .is_ok()
    );
    assert!(
        cfg.apply_conf_key_value("display-sign", "ascii", "<test>", 1)
            .is_ok()
    );

    let large_sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    assert!(!large_sink.has_errors());

    let mut capped_sink = DiagnosticSink::with_limits(WarningPolicy::new(), 10, 1);
    capped_sink.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        None,
        String::from("n1"),
    ));
    capped_sink.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        None,
        String::from("n2"),
    ));
    assert_eq!(capped_sink.diagnostics().len(), 1);
    core::hint::black_box(Ok(()))
}

/// Exercises M9 `InitialBoundsChecks::apply_ec_cli_flag`, `odoslide`, and `default-colseq` config rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m9_bounds_odoslide_and_colseq_conf_coverage() -> Result<()> {
    use coblang_diag::{BoundCheckToggle, DefaultColSeqMode, InitialBoundsChecks, OdoSlidePolicy};

    let mut bc = InitialBoundsChecks::default();
    bc.apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, "bound-subscript");
    assert_eq!(bc.subscript, BoundCheckToggle::EnabledFatal);
    bc.apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, "bound-odo");
    assert_eq!(bc.odo, BoundCheckToggle::EnabledFatal);
    bc.apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, "bound-ref-mod");
    assert_eq!(bc.refmod, BoundCheckToggle::EnabledFatal);
    bc.apply_ec_cli_flag(BoundCheckToggle::Disabled, "all");
    assert_eq!(bc.subscript, BoundCheckToggle::Disabled);
    assert_eq!(bc.odo, BoundCheckToggle::Disabled);
    assert_eq!(bc.refmod, BoundCheckToggle::Disabled);
    bc.apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, "ec-unknown-xyz");
    assert_eq!(bc.subscript, BoundCheckToggle::Disabled);

    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    assert!(cfg.is_intrinsic_enabled("ABS"));
    cfg.apply_conf_key_value("odoslide", "yes", "<test>", 1)?;
    assert_eq!(cfg.odo_slide, OdoSlidePolicy::SlideVariablyLocated);
    cfg.apply_conf_key_value("odoslide", "no", "<test>", 1)?;
    assert_eq!(cfg.odo_slide, OdoSlidePolicy::FixedMaxOffsets);
    assert!(
        cfg.apply_conf_key_value("odoslide", "maybe", "<test>", 1)
            .is_err()
    );

    cfg.apply_conf_key_value("default-colseq", "ebcdic", "<test>", 1)?;
    assert_eq!(cfg.default_colseq, DefaultColSeqMode::Ebcdic);
    cfg.apply_conf_key_value("default-colseq", "ascii", "<test>", 1)?;
    assert_eq!(cfg.default_colseq, DefaultColSeqMode::AsciiNative);
    assert!(
        cfg.apply_conf_key_value("default-colseq", "bogus", "<test>", 1)
            .is_err()
    );

    cfg.apply_conf_key_value("defaultbyte", "none", "<test>", 1)?;
    assert_eq!(cfg.default_byte, None);
    cfg.apply_conf_key_value("defaultbyte", "0x41", "<test>", 1)?;
    assert_eq!(cfg.default_byte, Some(0x41));
    cfg.apply_conf_key_value("defaultbyte", "66", "<test>", 1)?;
    assert_eq!(cfg.default_byte, Some(66));
    cfg.apply_conf_key_value("defaultbyte", "\"C\"", "<test>", 1)?;
    assert_eq!(cfg.default_byte, Some(b'C'));
    cfg.apply_conf_key_value("defaultbyte", "'D'", "<test>", 1)?;
    assert_eq!(cfg.default_byte, Some(b'D'));
    for invalid_db in ["0xZZ", "\"AB\"", "unquoted_word"] {
        assert!(
            cfg.apply_conf_key_value("defaultbyte", invalid_db, "<test>", 1)
                .is_err()
        );
    }

    for (val, xml_ok, json_ok) in [
        ("none", false, false),
        ("xml", true, false),
        ("json", false, true),
        ("all", true, true),
    ] {
        cfg.apply_conf_key_value("dpc-in-data", val, "<test>", 1)?;
        assert_eq!(cfg.dpc_in_data.applies_to_xml(), xml_ok);
        assert_eq!(cfg.dpc_in_data.applies_to_json(), json_ok);
    }
    assert!(
        cfg.apply_conf_key_value("dpc-in-data", "bad", "<test>", 1)
            .is_err()
    );

    for sr in ["gc", "std", "acu", "mf", "rm", "xopen"] {
        cfg.apply_conf_key_value("screen-section-rules", sr, "<test>", 1)?;
    }
    assert!(
        cfg.apply_conf_key_value("screen-section-rules", "bad", "<test>", 1)
            .is_err()
    );

    cfg.apply_conf_key_value("constant-folding", "no", "<test>", 1)?;
    assert_eq!(
        cfg.constant_folding,
        coblang_diag::ConstantFoldingMode::Disabled
    );
    cfg.apply_conf_key_value("constant-folding", "yes", "<test>", 1)?;
    assert_eq!(
        cfg.constant_folding,
        coblang_diag::ConstantFoldingMode::Enabled
    );
    assert!(
        cfg.apply_conf_key_value("constant-folding", "maybe", "<test>", 1)
            .is_err()
    );

    cfg.apply_conf_key_value("xml-parse-xmlss", "no", "<test>", 1)?;
    cfg.apply_conf_key_value("xml-parse-xmlss", "yes", "<test>", 1)?;
    assert!(
        cfg.apply_conf_key_value("xml-parse-xmlss", "maybe", "<test>", 1)
            .is_err()
    );
    Ok(())
}

/// Exercises intrinsic/register CLI flags and `DiagnosticSink::downgrade_errors_since` policies.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn intrinsic_cli_flags_and_sink_downgrade_coverage() -> Result<()> {
    let mut acu_cfg = DialectConfig::for_dialect(Dialect::Acu);
    assert!(acu_cfg.is_intrinsic_enabled("ABS"));
    assert!(!acu_cfg.is_intrinsic_enabled("SUBSTITUTE"));
    assert!(!acu_cfg.is_bare_intrinsic_imported("ABS"));
    acu_cfg.apply_conf_key_value("intrinsics", "SUBSTITUTE", "<test>", 1)?;
    acu_cfg.apply_conf_key_value("intrinsics", "TRIM,", "<test>", 1)?;
    assert!(acu_cfg.is_intrinsic_enabled("SUBSTITUTE"));
    assert!(acu_cfg.is_bare_intrinsic_imported("SUBSTITUTE"));
    assert!(!acu_cfg.is_bare_intrinsic_imported("RANDOM"));
    acu_cfg.apply_conf_key_value("not-intrinsic", "SUBSTITUTE,", "<test>", 1)?;
    assert!(!acu_cfg.is_intrinsic_enabled("SUBSTITUTE"));
    assert!(!acu_cfg.is_bare_intrinsic_imported("SUBSTITUTE"));
    acu_cfg.apply_conf_key_value("intrinsic-function", "SUBSTITUTE", "<test>", 1)?;
    acu_cfg.apply_conf_key_value("intrinsic-function", "", "<test>", 1)?;
    acu_cfg.apply_conf_key_value("intrinsics", "ALL", "<test>", 1)?;
    assert!(acu_cfg.is_bare_intrinsic_imported("ABS"));
    acu_cfg.apply_conf_key_value("register", "LIN,COL,", "<test>", 1)?;
    assert!(acu_cfg.custom_registers.contains("LIN"));

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 10);
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0002Obsolete,
        WarningGroup::Obsolete,
        None,
        String::from("before"),
    ));
    let mark = sink.diagnostics().len();
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0008TypeMismatch,
        None,
        String::from("dead-branch-err"),
    ));
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0002Obsolete,
        WarningGroup::Obsolete,
        None,
        String::from("after-warn"),
    ));
    sink.downgrade_errors_since(mark, WarningGroup::Obsolete);
    assert!(!sink.has_errors());
    assert_eq!(sink.diagnostics().len(), 3);

    let mut werr_pol = WarningPolicy::new();
    werr_pol.apply_cli_flag("-Werror")?;
    let mut esink = DiagnosticSink::new(werr_pol, 10);
    esink.emit(Diagnostic::error(
        DiagnosticCode::E0008TypeMismatch,
        None,
        String::from("stays-err"),
    ));
    esink.downgrade_errors_since(0, WarningGroup::Obsolete);
    assert!(esink.has_errors());

    let mut quiet_pol = WarningPolicy::new();
    quiet_pol.apply_cli_flag("-w")?;
    let mut qsink = DiagnosticSink::new(quiet_pol, 10);
    qsink.emit(Diagnostic::error(
        DiagnosticCode::E0008TypeMismatch,
        None,
        String::from("suppressed-err"),
    ));
    qsink.downgrade_errors_since(0, WarningGroup::Obsolete);
    assert!(!qsink.has_errors());
    assert_eq!(qsink.diagnostics().len(), 0);

    let mut lcfg = DialectConfig::for_dialect(Dialect::Gnu);
    lcfg.apply_conf_key_value("literal-length", "512", "<test>", 1)?;
    assert_eq!(lcfg.max_literal_length, 512);
    assert!(
        lcfg.apply_conf_key_value("literal-length", "0", "<test>", 1)
            .is_err()
    );
    assert!(
        lcfg.apply_conf_key_value("literal-length", "abc", "<test>", 1)
            .is_err()
    );
    lcfg.apply_conf_key_value("relax-syntax-checks", "yes", "<test>", 1)?;
    lcfg.apply_conf_key_value("relax-syntax-checks", "no", "<test>", 1)?;
    Ok(())
}

/// Closes remaining branches in `warning.rs` and `dialect_conf.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dialect_conf_and_warning_remaining_branches_coverage() -> Result<()> {
    let mut wp = WarningPolicy::new();
    assert_eq!(
        wp.classify(WarningGroup::ConstantNumlitExpression),
        Some(DiagnosticSeverity::Warning)
    );
    assert!(wp.apply_cli_flag("-Wfatal-errors=extra").is_err());
    wp.apply_cli_flag("-Wno-typing")?;
    wp.apply_cli_flag("-Wno-constant-expression")?;
    wp.apply_cli_flag("-Wconstant-expression")?;
    wp.apply_cli_flag("-Werror")?;
    assert_eq!(
        wp.classify(WarningGroup::Obsolete),
        Some(DiagnosticSeverity::Error)
    );

    assert!(DialectConfig::is_reserved_in_any_dialect("MOVE"));
    assert!(DialectConfig::is_reserved_in_any_dialect("TYPEDEF"));
    assert!(!DialectConfig::is_reserved_in_any_dialect("USER-FIELD-XYZ"));

    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    assert!(cfg.is_intrinsic_enabled("ABS"));
    assert!(
        cfg.load_conf_text(
            "# comments only\n",
            "empty.conf",
            &mut |_| Ok(String::new())
        )
        .is_err()
    );
    cfg.load_conf_text(
        "include \"default.conf\"\ninclude \"sub.conf\"\n",
        "top.conf",
        &mut |p| match p {
            "default.conf" => Ok(String::new()),
            _ => Ok(String::from("tab-width: 8,16\n")),
        },
    )?;
    assert_eq!(cfg.tab_stops, vec![8, 16]);
    assert!(
        cfg.load_conf_text("include \"custom_empty.conf\"\n", "t2.conf", &mut |_| Ok(
            String::new()
        ))
        .is_ok()
    );
    assert!(
        cfg.apply_conf_key_value("tab-width", "0", "<t>", 1)
            .is_err()
    );
    assert!(
        cfg.apply_conf_key_value("tab-width", "65", "<t>", 1)
            .is_err()
    );

    for v in ["ebcdic", "ascii"] {
        cfg.apply_conf_key_value("default-file-colseq", v, "<t>", 1)?;
    }
    assert!(
        cfg.apply_conf_key_value("default-file-colseq", "bad", "<t>", 1)
            .is_err()
    );
    for v in ["mf", "gc", "default"] {
        cfg.apply_conf_key_value("file-format", v, "<t>", 1)?;
    }
    assert!(
        cfg.apply_conf_key_value("file-format", "bad", "<t>", 1)
            .is_err()
    );
    cfg.apply_conf_key_value("system-name", "SYS1, , SYS\\ TWO", "<t>", 1)?;
    for v in ["yes", "no"] {
        cfg.apply_conf_key_value("recursive-check", v, "<t>", 1)?;
    }
    assert!(
        cfg.apply_conf_key_value("recursive-check", "bad", "<t>", 1)
            .is_err()
    );
    cfg.apply_reserved_words_spec("=RHS,LHS=,*=RHS,*,WORD");
    cfg.apply_not_reserved_words_spec(" ,*,ALTER");
    cfg.apply_conf_key_value("defaultbyte", "X", "<t>", 1)?;
    Ok(())
}

/// Audits `WarningGroup` (`-Werror=<grp>` / `-Wno-error=<grp>`), `Dialect::display_label`, and `gcos`/`realia` aliases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn stage11a_warning_error_override_display_label_and_gcos_realia_audit() -> Result<()> {
    let mut wp = WarningPolicy::new();
    // `-Wno-error=<grp>` on a suppressed group must NOT implicitly enable it.
    wp.apply_cli_flag("-Wno-error=strict-typing")?;
    assert_eq!(wp.classify(WarningGroup::StrictTyping), None);
    // Once enabled under global `-Werror`, `NeverError` keeps it at `Warning`.
    wp.apply_cli_flag("-Werror")?;
    wp.apply_cli_flag("-Wstrict-typing")?;
    assert_eq!(
        wp.classify(WarningGroup::StrictTyping),
        Some(DiagnosticSeverity::Warning)
    );
    // `-Werror=<grp>` promotes even `DefaultSoft` groups and survives `-Wno-error`.
    wp.apply_cli_flag("-Werror=constant-numlit-expression")?;
    wp.apply_cli_flag("-Wno-error")?;
    assert_eq!(
        wp.classify(WarningGroup::ConstantNumlitExpression),
        Some(DiagnosticSeverity::Error)
    );

    assert_eq!(Dialect::Default.display_label(), "GnuCOBOL");
    assert_eq!(Dialect::Gnu.display_label(), "GnuCOBOL");
    assert_eq!(Dialect::Cobol60.display_label(), "COBOL-60");
    assert_eq!(Dialect::Cobol61.display_label(), "COBOL-61");
    assert_eq!(
        Dialect::Cobol61Extended.display_label(),
        "COBOL-61 Extended"
    );
    assert_eq!(Dialect::Cobol65.display_label(), "COBOL-65");
    assert_eq!(Dialect::Cobol68.display_label(), "COBOL-68");
    assert_eq!(Dialect::Cobol74.display_label(), "COBOL-74");
    assert_eq!(Dialect::Cobol85.display_label(), "COBOL 85");
    assert_eq!(Dialect::Cobol2002.display_label(), "COBOL 2002");
    assert_eq!(Dialect::Cobol2014.display_label(), "COBOL 2014");
    assert_eq!(Dialect::Cobol2023.display_label(), "COBOL 2023");
    assert_eq!(Dialect::Ibm.display_label(), "IBM COBOL");
    assert_eq!(Dialect::MicroFocus.display_label(), "Micro Focus COBOL");
    assert_eq!(Dialect::Bs2000.display_label(), "BS2000 COBOL");
    assert_eq!(Dialect::Acu.display_label(), "ACUCOBOL-GT");
    assert_eq!(Dialect::XOpen.display_label(), "X/Open COBOL");

    for alias in ["gcos", "gcos-strict", "realia", "realia-strict"] {
        assert_eq!(Dialect::from_cli_name(alias)?, Dialect::MicroFocus);
    }
    for conf_alias in [
        "gcos.conf",
        "gcos-strict.conf",
        "realia.conf",
        "realia-strict.conf",
    ] {
        assert_eq!(
            DialectConfig::builtin_from_conf_filename(conf_alias),
            Some(Dialect::MicroFocus)
        );
    }
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    for sf in [
        "cobol60",
        "cobol61",
        "cobol61ext",
        "cobol65",
        "cobol68",
        "cobol74",
        "cobol85",
    ] {
        cfg.apply_conf_key_value("source-format", sf, "<t>", 1)?;
    }
    for rw in [
        "cobol60",
        "cobol61",
        "cobol61ext",
        "cobol65",
        "cobol68",
        "cobol74",
        "cobol2023",
        "gcos",
        "realia",
    ] {
        cfg.apply_conf_key_value("reserved-words", rw, "<t>", 1)?;
    }
    cfg.apply_target_triple("x86_64-pc-windows-msvc");
    assert_eq!(cfg.data_model, coblang_common::TargetDataModel::Llp64);
    cfg.apply_target_triple("x86_64-unknown-linux-gnu");
    assert_eq!(cfg.data_model, coblang_common::TargetDataModel::Lp64);
    Ok(())
}
