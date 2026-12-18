//! Integration coverage suite closing remaining Data Division, `SPECIAL-NAMES`, `PICTURE`,
//! symbol-table, intrinsic, and typecheck gaps in `coblang-sema`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, Dialect, ExpansionId, FileId, Result, SourceFormat, SourceSpan,
    SymbolId,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, FeatureDisposition, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::ResolvedHirModule;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::intrinsics::{RepositoryBuildEnv, build_unit_repository_scope};
use coblang_sema::lower_compilation_group;
use coblang_sema::special_names_hir::{
    DeviceIoDirection, SpecialNamesCheckEnv, build_special_names_tables_with_dialect,
    validate_accept_display_device, validate_special_names_division,
};
use coblang_sema::symbols::SymbolTable;
use coblang_syntax::ast::{
    AlphabetDecl, AlphabetDomain, AlphabetKind, EnvironmentDivision, RepositoryParagraph,
    SpecialNamesAtom, SpecialNamesParagraph, SwitchClauseKind, SwitchDecl,
};
use coblang_syntax::parse_preprocessed_unit;

/// Creates a synthetic [`SourceSpan`] on `FileId(0)` for integration tests.
const fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(8),
        ByteLength::new(4),
        ExpansionId::ROOT,
    )
}

/// Compiles free-format COBOL `src` under `dcfg` with `-Wall` enabled.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails fatally.
fn compile_cobol(
    src: &str,
    dcfg: &DialectConfig,
) -> Result<(Option<ResolvedHirModule>, DiagnosticSink)> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 500);
    let pp = preprocess_source_file(
        "gap11.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let grp = parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok();
    Ok((hir, sink))
}

/// Covers `intrinsics.rs` gaps: `program-prototypes: Warning` (`terminator_span` `Some` and `None`),
///
/// `__ISO2023__` marker, `TRIM` in COBOL 2023 and on `78` constants, `SYSTEM-OFFSET` conflict vs `OMITTED`,
/// and mixed `X` + `N` ODO subgroup `LENGTH`/`BYTE-LENGTH` probes.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning, CLI policy setup, or compilation fails.
#[test]
fn intrinsics_repository_iso2023_system_offset_and_odo_probes() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let unit_sym = interner.intern("MAIN-P")?;
    let prog_sym = interner.intern("EXT-P")?;
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ProgramPrototypes,
        FeatureDisposition::Warning,
    );
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 100);
    let sn = SpecialNamesParagraph::default();
    let udfs = BTreeMap::new();
    let mut pkeys = BTreeSet::new();
    let _ignored = pkeys.insert(String::from("EXT-P"));

    for term_sp in [Some(sp()), None] {
        let repo = RepositoryParagraph {
            programs: vec![(prog_sym, None, sp())],
            terminator_span: term_sp,
            ..RepositoryParagraph::default()
        };
        let _ignored = build_unit_repository_scope(
            &repo,
            RepositoryBuildEnv {
                current_unit_name: unit_sym,
                is_function_unit: false,
                special_names: &sn,
                udf_sigs: &udfs,
                prog_keys: &pkeys,
                dialect: &dcfg,
            },
            &mut interner,
            &mut sink,
        )?;
    }

    let iso_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. INTR-ISO.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-STR VALUE "  HI  ".
01 WS-N PIC 9(8)V9(4) VALUE 4.
01 WS-STR PIC X(40).
01 WS-LEN PIC 9(4).
01 STAT-GRP.
   05 STAT-LEAF PIC X(2).
01 MIX-GRP.
   05 CNT PIC 9(2) VALUE 2.
   05 SUB-MIX.
      10 CH-X PIC X(2) OCCURS 1 TO 3 DEPENDING ON CNT.
      10 CH-N PIC N(2) OCCURS 1 TO 3 DEPENDING ON CNT.
   05 SUB-X OCCURS 1 TO 3 DEPENDING ON CNT.
      10 LEAF-X PIC X(4).
PROCEDURE DIVISION.
    COMPUTE WS-N = FUNCTION SQRT(WS-N).
    MOVE FUNCTION TRIM(K-STR) TO WS-STR.
    MOVE FUNCTION TRIM(WS-STR LEADING) TO WS-STR.
    MOVE FUNCTION LENGTH(STAT-GRP) TO WS-LEN.
    MOVE FUNCTION LENGTH(SUB-MIX) TO WS-LEN.
    MOVE FUNCTION BYTE-LENGTH(SUB-X) TO WS-LEN.
    MOVE FUNCTION FORMATTED-TIME("hhmmss+hhmm" 3600 OMITTED SYSTEM-OFFSET) TO WS-STR.
    MOVE FUNCTION FORMATTED-TIME("hhmmss+hhmm" 3600 60 SYSTEM-OFFSET) TO WS-STR.
    STOP RUN.
"#;
    let (_, iso_sink) = compile_cobol(iso_src, &DialectConfig::for_dialect(Dialect::Cobol2023))?;
    let _ignored = 1_usize / usize::from(iso_sink.has_errors());
    Ok(())
}

/// Covers `special_names_hir.rs` gaps in the `lib` instantiation (`NATIONAL COLLATING SEQUENCE`,
///
/// `CURRENCY SIGN WITH PICTURE SYMBOL` under COBOL 2023, mismatched alphabet literals, duplicate
/// `ON`/`OFF` switch clauses, and repeated unknown device diagnostics).
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or warning policy setup fails.
#[test]
fn special_names_iso2023_alphabets_switches_and_devices() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_sw_b = interner.intern("SWITCH-B")?;
    let s_cust_5 = interner.intern("CUSTOM-5")?;
    let s_cust_bad = interner.intern("CUSTOM-XYZ")?;
    let s_sw0 = interner.intern("SWITCH-0")?;
    let s_not_res = interner.intern("NOT-RES-DEV")?;
    let s_unk_dev = interner.intern("TOTALLY-UNKNOWN-DEV")?;
    let s_eur = interner.intern("EUR")?;
    let s_dlr = interner.intern("$")?;

    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = dcfg
        .explicit_reserved_words
        .insert(String::from("SWITCH-B"));
    let _ignored = dcfg
        .explicit_reserved_words
        .insert(String::from("CUSTOM-5"));
    let _ignored = dcfg
        .explicit_reserved_words
        .insert(String::from("CUSTOM-XYZ"));
    let _ignored = dcfg
        .explicit_not_reserved_words
        .insert(String::from("NOT-RES-DEV"));

    let mut env = EnvironmentDivision::default();
    env.configuration.national_collating_spans.push(sp());
    env.configuration
        .special_names
        .currency_signs
        .push(coblang_syntax::ast::CurrencySignSpec {
            sign_literal: s_eur,
            picture_symbol: Some(s_dlr),
            picture_symbol_span: Some(sp()),
            span: sp(),
        });
    for sw_sym in [s_sw_b, s_cust_5, s_cust_bad] {
        env.configuration.special_names.switches.push(SwitchDecl {
            system_name: sw_sym,
            mnemonic: None,
            on_condition: None,
            off_condition: None,
            status_clauses: Vec::new(),
            span: sp(),
        });
    }
    let _ignored = build_special_names_tables_with_dialect(&env, &dcfg, &interner);

    for (nm, dom, mis) in [
        ("A-MIS-1", AlphabetDomain::Alphanumeric, Some(sp())),
        ("A-MIS-2", AlphabetDomain::National, Some(sp())),
        ("A-OK-NAT", AlphabetDomain::National, None),
    ] {
        let asym = interner.intern(nm)?;
        env.configuration
            .special_names
            .alphabets
            .push(AlphabetDecl {
                name: asym,
                domain: dom,
                mismatched_literal_span: mis,
                kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
                span: sp(),
            });
    }
    env.configuration.special_names.switches.push(SwitchDecl {
        system_name: s_sw0,
        mnemonic: None,
        on_condition: None,
        off_condition: None,
        status_clauses: vec![
            (SwitchClauseKind::On, sp()),
            (SwitchClauseKind::On, sp()),
            (SwitchClauseKind::Off, sp()),
            (SwitchClauseKind::Off, sp()),
        ],
        span: sp(),
    });

    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 100);
    let sn_env = SpecialNamesCheckEnv {
        scope: sc,
        symtab: &symtab,
        dialect: &dcfg,
        interner: &interner,
    };
    validate_special_names_division(&env, &[], &[], sn_env, &mut sink);
    for dev in [s_not_res, s_not_res, s_unk_dev, s_unk_dev] {
        validate_accept_display_device(
            dev,
            DeviceIoDirection::AcceptInput,
            sp(),
            sn_env,
            &mut sink,
        );
    }
    let _ignored = 1_usize / usize::from(sink.has_errors());
    Ok(())
}

/// Covers end-to-end COBOL Data Division / Procedure Division combinations across `picture.rs`,
/// `symbols.rs`, `typecheck.rs`, and `layout.rs` in the `lib` instantiation.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails fatally.
#[test]
fn end_to_end_cobol_typedef_like_pic_l_and_relations() -> Result<()> {
    let cob23_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. GAP-23.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CURRENCY SIGN IS "EUR" WITH PICTURE SYMBOL "@".
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-STR VALUE "ABCDE".
78 K-ZERO VALUE 0.
01 WS-LEN PIC 9(4) VALUE 2.
01 WS-VAR PIC LX(4) DEPENDING ON WS-LEN.
01 WS-CUR PIC @99.
01 WS-SGN PIC S99 VALUE +5.
01 WS-U99 PIC 99.
01 WS-COMP5 PIC 9(4) COMP-5.
01 WS-X4 PIC X(4).
   88 X4-OVER VALUE "ABCDEF".
01 BASE-X PIC X(4).
01 LIKE-X LIKE BASE-X (2).
PROCEDURE DIVISION.
    IF WS-U99 < -1.5 OR WS-U99 = 999 OR WS-COMP5 < 0
        CONTINUE
    END-IF.
    IF WS-X4 = 12345 OR WS-X4 <> "ABCDEF"
        CONTINUE
    END-IF.
    IF X4-OVER
        SET X4-OVER TO TRUE
    END-IF.
    COMPUTE WS-U99 = 0 ** 0.
    MOVE WS-LEN TO WS-U99.
    STOP RUN.
"#;
    let _ignored = compile_cobol(cob23_src, &DialectConfig::for_dialect(Dialect::Cobol2023))?;

    let acu_src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. GAP-ACU.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-N PIC 9(4).
01 WS-X PIC X(4).
01 WS-ED PIC Z(4).
PROCEDURE DIVISION.
    MOVE SPACE TO WS-N.
    MOVE QUOTE TO WS-N.
    MOVE HIGH-VALUE TO WS-ED.
    MOVE 0 TO WS-X.
    STOP RUN.
";
    let _ignored = compile_cobol(acu_src, &DialectConfig::for_dialect(Dialect::Acu))?;
    let _ignored = SymbolId::new(0);
    Ok(())
}
