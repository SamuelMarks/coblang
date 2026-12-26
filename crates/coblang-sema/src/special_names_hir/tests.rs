//! Unit tests for `special_names_hir`.

use std::path::Path;

use super::*;
use crate::layout::solve_data_division;
use crate::picture::PictureContext;
use coblang_common::SourceFormat;
use coblang_diag::{SourceMap, WarningPolicy};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::ast::{ClassRange, CompilationUnit};
use coblang_syntax::parse_preprocessed_unit;

/// Creates a synthetic [`SourceSpan`].
fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(1),
        ByteLength::new(1),
        ExpansionId::ROOT,
    )
}

/// Interns `text` losslessly for unit tests.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `text` - Identifier text.
fn sym(interner: &mut SymbolInterner, text: &str) -> SymbolId {
    interner.intern(text).unwrap_or(SymbolId::new(0))
}

/// Parses free-form COBOL `src` and returns `(EnvironmentDivision, DataDivision, SymbolInterner)`.
///
/// # Arguments
///
/// * `src` - Free-form COBOL source text.
fn parse_env_and_data(
    src: &str,
) -> (
    EnvironmentDivision,
    coblang_syntax::ast::DataDivision,
    SymbolInterner,
) {
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let resolver = InMemoryCopybookResolver::new();
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut env_out = EnvironmentDivision::default();
    let mut data_out = coblang_syntax::ast::DataDivision::default();
    let grp = preprocess_source_file("sn.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok());
    for unit in grp.map_or_else(Vec::new, |g| g.units) {
        if let CompilationUnit::Program(prog) = unit {
            env_out = prog.environment;
            data_out = prog.data;
        }
    }
    (env_out, data_out, interner)
}

/// Tests `parse_switch_index` and `is_valid_switch_system_name` across ISO, IBM, and ACU dialects.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn switch_index_and_system_name_validation() {
    assert_eq!(ebcdic_collation_ranks().len(), 256);
    assert_eq!(parse_switch_index("SWITCH-5"), 5);
    assert_eq!(parse_switch_index("SWITCH 9"), 9);
    assert_eq!(parse_switch_index("UPSI-3"), 3);
    assert_eq!(parse_switch_index("UPSI 2"), 2);
    assert_eq!(parse_switch_index("SW-4"), 4);
    assert_eq!(parse_switch_index("SW7"), 7);
    assert_eq!(parse_switch_index("SWITCH B"), 2);
    assert_eq!(parse_switch_index_for_dialect("SWITCH B", Dialect::Gnu), 12);
    assert_eq!(parse_switch_index("CUSTOM-5"), 5);
    assert_eq!(parse_switch_index("CUSTOM-XYZ"), 0);
    assert_eq!(parse_switch_index("UNKNOWN"), 0);

    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    assert!(is_valid_switch_system_name("SWITCH-0", &gnu));
    assert!(is_valid_switch_system_name("UPSI-7", &gnu));
    assert!(!is_valid_switch_system_name("SW5", &gnu));

    let mut acu = DialectConfig::for_dialect(Dialect::Acu);
    assert!(is_valid_switch_system_name("SWITCH 12", &acu));
    assert!(is_valid_switch_system_name("SWITCH_Z", &acu));
    assert!(!is_valid_switch_system_name("SWITCH_99", &acu));
    assert!(!is_valid_switch_system_name("SWITCH_?", &acu));
    assert!(is_valid_switch_system_name("SW-5", &acu));
    assert!(is_valid_switch_system_name("SW15", &acu));
    assert!(!is_valid_switch_system_name("OTHER-SW", &acu));
    let _ignored = acu.explicit_reserved_words.insert(String::from("USW-31:1"));
    assert!(is_valid_switch_system_name("USW-31", &acu));
    let _ignored = acu
        .explicit_not_reserved_words
        .insert(String::from("SWITCH-1"));
    assert!(!is_valid_switch_system_name("SWITCH-1", &acu));
}

/// Exercises `build_special_names_tables` and `build_special_names_tables_with_dialect`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn build_tables_alphabets_classes_and_switches() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. T1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. M1 PROGRAM COLLATING SEQUENCE IS A-EBC.
SPECIAL-NAMES.
ALPHABET A-STD1 IS STANDARD-1
ALPHABET A-STD2 IS STANDARD-2
ALPHABET A-NAT IS NATIVE
ALPHABET A-EBC IS EBCDIC
ALPHABET A-CUST IS "A" THRU "C" "Z" THRU "X" 1 ALSO 66 SPACE ZERO QUOTE LOW-VALUE HIGH-VALUE
SYMBOLIC CHARACTERS SYM-A IS 66 IN A-EBC
SWITCH-2 IS SW-M ON IS SW-ON OFF IS SW-OFF
CLASS CLS-1 IS "A" THRU "C" "D" THRU "B" "MN" IN A-CUST
CLASS CLS-2 IS "A" THRU "C" "D" THRU "B".
PROCEDURE DIVISION.
STOP RUN.
END PROGRAM T1.
IDENTIFICATION DIVISION.
CLASS-ID. T1-CLS.
END CLASS T1-CLS.
"#;
    let (env, _, mut interner) = parse_env_and_data(src);
    let out_std = build_special_names_tables(&env, DefaultColSeqMode::AsciiNative, &interner);
    assert_eq!(out_std.alphabets.len(), 5);
    assert_eq!(out_std.custom_classes.len(), 2);
    assert_eq!(out_std.switches.len(), 1);

    let mut ibm = DialectConfig::for_dialect(Dialect::Ibm);
    ibm.default_colseq = DefaultColSeqMode::Ebcdic;
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let empty_env = EnvironmentDivision::default();
    assert!(
        build_special_names_tables_with_dialect(&empty_env, &ibm, &interner)
            .collating_sequence
            .is_some()
    );
    let mut ibm_ebc = ibm.clone();
    ibm_ebc.internal_charset = InternalCharsetMode::Ebcdic;
    assert!(
        build_special_names_tables_with_dialect(&empty_env, &ibm_ebc, &interner)
            .collating_sequence
            .is_none()
    );
    assert!(
        build_special_names_tables_with_dialect(&empty_env, &gnu, &interner)
            .collating_sequence
            .is_none()
    );
    assert!(
        build_special_names_tables_with_dialect(&env, &ibm, &interner)
            .collating_sequence
            .is_some()
    );

    let s_thru = sym(&mut interner, "THRU");
    let s_also = sym(&mut interner, "ALSO");
    let s_word = sym(&mut interner, "CUSTOMWORD");
    let _ignored = compile_custom_alphabet_specs(
        &[
            SpecialNamesAtom::Word(s_word),
            SpecialNamesAtom::Word(s_thru),
        ],
        &gnu,
        &interner,
    );
    let _ignored = compile_custom_alphabet_specs(
        &[
            SpecialNamesAtom::Word(s_word),
            SpecialNamesAtom::Word(s_also),
        ],
        &gnu,
        &interner,
    );
    let cls_empty = ClassDecl {
        name: s_word,
        ranges: vec![ClassRange {
            low: SpecialNamesAtom::StringBytes(vec![0]),
            high: Some(SpecialNamesAtom::StringBytes(vec![255])),
        }],
        alphabet: Some(sym(&mut interner, "NO-ALPHA")),
        span: sp(),
    };
    let _ignored = compile_custom_class(&cls_empty, &[], &gnu, &interner);
}

/// Parses the shared `SPECIAL-NAMES` fixture and returns `(EnvironmentDivision, DataDivision, SymbolInterner)`.
fn parse_special_names_diag_fixture() -> (
    EnvironmentDivision,
    coblang_syntax::ast::DataDivision,
    SymbolInterner,
) {
    let src = r##"
IDENTIFICATION DIVISION.
PROGRAM-ID. T2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. M1 PROGRAM COLLATING SEQUENCE IS UNDEF-ALPHA.
SPECIAL-NAMES.
CURRENCY SIGN IS "   "
CURRENCY SIGN IS "9"
CURRENCY SIGN IS "#"
CURRENCY SIGN IS "   " WITH PICTURE SYMBOL "$"
CURRENCY SIGN IS "9" WITH PICTURE SYMBOL "$"
CURRENCY SIGN IS "US+" WITH PICTURE SYMBOL "AB"
CURRENCY SIGN IS "EUR" WITH PICTURE SYMBOL "$"
ALPHABET EBCDIC IS EBCDIC
ALPHABET EBCDIC IS ASCII
ALPHABET CLEAN-ALPHA IS "A" "B" 65
ALPHABET MY-ALPHA IS "A" THRU "C" "D" THROUGH "B" 300 ALSO "A" "A" ALSO "Z" "Q" ALSO "A"
SYMBOLIC CHARACTERS SC1 IS 1 IN NOT-AN-ALPHA
SYMBOLIC CHARACTERS SC2 IS 2
SWITCH-1 IS S1
SWITCH-1 IS S2
SWITCH-3 IS S3
BAD-SW IS S4
CRT STATUS IS WS-CRT
CURSOR IS WS-CUR
CLASS OK-CLS IS "A" THRU "C"
CLASS MY-CLS IS "A" THRU "C" "D" THRU "B" "X" "X" IN MY-ALPHA
CLASS MY-CLS IS "Z".
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CRT PIC XX.
01 WS-CUR PIC 9(4).
01 NOT-AN-ALPHA PIC X.
PROCEDURE DIVISION.
STOP RUN.
"##;
    let (mut env, data, mut interner) = parse_env_and_data(src);
    env.span = None;
    env.configuration.special_names.switches.push(SwitchDecl {
        system_name: sym(&mut interner, "BAD-SW"),
        mnemonic: None,
        on_condition: None,
        off_condition: None,
        status_clauses: Vec::new(),
        span: sp(),
    });
    (env, data, interner)
}

/// Exercises `validate_special_names_division` across alphabets, classes, currency signs, switches, CRT STATUS, and CURSOR.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn validate_special_names_currency_alphabets_and_classes() {
    let (env, data, mut interner) = parse_special_names_diag_fixture();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 300);
    let items = solve_data_division(
        &data,
        scope,
        PictureContext::default(),
        &gnu,
        &mut symtab,
        &mut interner,
        &mut sink,
    )
    .map_or_default(|l| l.items);
    let roles = vec![
        (SpecialNamesDataRole::CrtStatus, DataItemId::new(0)),
        (SpecialNamesDataRole::Cursor, DataItemId::new(1)),
    ];
    validate_special_names_division(
        &env,
        &items,
        &roles,
        SpecialNamesCheckEnv {
            scope,
            symtab: &symtab,
            dialect: &gnu,
            interner: &interner,
        },
        &mut sink,
    );
    assert!(sink.has_errors());
}

/// Exercises out-of-bounds role IDs, empty symbol tables, `EBCDIC` collating sequence, and default `EnvironmentDivision`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn validate_special_names_roles_and_empty_tables() {
    let (mut env, data, mut interner) = parse_special_names_diag_fixture();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 300);
    let items = solve_data_division(
        &data,
        scope,
        PictureContext::default(),
        &gnu,
        &mut symtab,
        &mut interner,
        &mut sink,
    )
    .map_or_default(|l| l.items);
    let roles_oob = vec![
        (SpecialNamesDataRole::CrtStatus, DataItemId::new(99)),
        (SpecialNamesDataRole::Cursor, DataItemId::new(99)),
    ];
    validate_special_names_division(
        &env,
        &[],
        &roles_oob,
        SpecialNamesCheckEnv {
            scope,
            symtab: &symtab,
            dialect: &gnu,
            interner: &interner,
        },
        &mut sink,
    );
    let empty_st = SymbolTable::default();
    validate_special_names_division(
        &env,
        &[],
        &roles_oob,
        SpecialNamesCheckEnv {
            scope,
            symtab: &empty_st,
            dialect: &gnu,
            interner: &interner,
        },
        &mut sink,
    );
    env.configuration.program_collating_sequence = Some(sym(&mut interner, "EBCDIC"));
    validate_special_names_division(
        &env,
        &items,
        &[],
        SpecialNamesCheckEnv {
            scope,
            symtab: &symtab,
            dialect: &gnu,
            interner: &interner,
        },
        &mut sink,
    );
    env.configuration.special_names.crt_status = None;
    env.configuration.special_names.cursor = None;
    env.configuration.program_collating_sequence = None;
    validate_special_names_division(
        &env,
        &items,
        &[],
        SpecialNamesCheckEnv {
            scope,
            symtab: &symtab,
            dialect: &gnu,
            interner: &interner,
        },
        &mut sink,
    );
    exercise_mismatched_alphabets_and_dup_switches(
        &mut env,
        scope,
        &symtab,
        &items,
        &mut interner,
        &mut sink,
    );
    let def_env = EnvironmentDivision::default();
    validate_special_names_division(
        &def_env,
        &[],
        &[],
        SpecialNamesCheckEnv {
            scope,
            symtab: &symtab,
            dialect: &gnu,
            interner: &interner,
        },
        &mut sink,
    );
    assert!(sink.has_errors());
}

/// Exercises mismatched alphabet literal domains, `NATIONAL COLLATING`, and duplicate `ON`/`OFF` switch clauses.
///
/// # Arguments
///
/// * `env` - Mutable [`EnvironmentDivision`].
/// * `scope` - Unit [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] slice.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
fn exercise_mismatched_alphabets_and_dup_switches(
    env: &mut EnvironmentDivision,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    env.configuration.national_collating_spans.push(sp());
    env.configuration.special_names.alphabets.extend([
        AlphabetDecl {
            name: sym(interner, "MIS-ALNUM"),
            domain: coblang_syntax::ast::AlphabetDomain::Alphanumeric,
            mismatched_literal_span: Some(sp()),
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
        AlphabetDecl {
            name: sym(interner, "MIS-NAT"),
            domain: coblang_syntax::ast::AlphabetDomain::National,
            mismatched_literal_span: Some(sp()),
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
        AlphabetDecl {
            name: sym(interner, "OK-NAT"),
            domain: coblang_syntax::ast::AlphabetDomain::National,
            mismatched_literal_span: None,
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
    ]);
    env.configuration.special_names.switches.push(SwitchDecl {
        system_name: sym(interner, "SWITCH-0"),
        mnemonic: None,
        on_condition: None,
        off_condition: None,
        status_clauses: vec![
            (coblang_syntax::ast::SwitchClauseKind::On, sp()),
            (coblang_syntax::ast::SwitchClauseKind::On, sp()),
            (coblang_syntax::ast::SwitchClauseKind::Off, sp()),
            (coblang_syntax::ast::SwitchClauseKind::Off, sp()),
        ],
        span: sp(),
    });
    let cob23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    validate_special_names_division(
        env,
        items,
        &[],
        SpecialNamesCheckEnv {
            scope,
            symtab,
            dialect: &cob23,
            interner,
        },
        sink,
    );
}

/// Exercises trailing `THRU` and `ALSO` atoms in `validate_custom_alphabet_duplicates`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn custom_alphabet_trailing_keywords() {
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let s_thru = sym(&mut interner, "THRU");
    let s_also = sym(&mut interner, "ALSO");
    validate_custom_alphabet_duplicates(
        &[
            SpecialNamesAtom::StringBytes(vec![b'Z']),
            SpecialNamesAtom::Word(s_thru),
        ],
        "T",
        sp(),
        &gnu,
        &interner,
        &mut sink,
    );
    validate_custom_alphabet_duplicates(
        &[
            SpecialNamesAtom::StringBytes(vec![b'Z']),
            SpecialNamesAtom::Word(s_also),
        ],
        "T",
        sp(),
        &gnu,
        &interner,
        &mut sink,
    );
    assert!(!sink.has_errors());
}

/// Exercises `validate_accept_display_device` across input-only, output-only, bidirectional, mnemonic, and disabled devices.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn accept_display_device_checks() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let sysin = sym(&mut interner, "SYSIN");
    let sysout = sym(&mut interner, "SYSOUT");
    let console = sym(&mut interner, "CONSOLE");
    let mnem_out = sym(&mut interner, "MY-OUT");
    let mnem_plain = sym(&mut interner, "MY-PLAIN");
    let custom_dev = sym(&mut interner, "CUSTOM-DEV");
    let undef_dev = sym(&mut interner, "NO-SUCH-DEV");
    let disabled_dev = sym(&mut interner, "PRINTER");
    symtab.register_device_mnemonic(scope, mnem_out, sysout);
    for candidate in [scope, ScopeId::new(99)] {
        if let Some(sc) = symtab.scope_mut(candidate) {
            let _ignored = sc.device_mnemonics.insert(mnem_plain);
        }
    }
    let mut dialect = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = dialect
        .explicit_reserved_words
        .insert(String::from("CUSTOM-DEV"));
    let _ignored = dialect
        .explicit_not_reserved_words
        .insert(String::from("PRINTER"));

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    for (dev, dir) in [
        (disabled_dev, DeviceIoDirection::DisplayOutput),
        (disabled_dev, DeviceIoDirection::DisplayOutput),
        (mnem_out, DeviceIoDirection::AcceptInput),
        (mnem_out, DeviceIoDirection::DisplayOutput),
        (sysin, DeviceIoDirection::DisplayOutput),
        (sysin, DeviceIoDirection::AcceptInput),
        (console, DeviceIoDirection::AcceptInput),
        (mnem_plain, DeviceIoDirection::DisplayOutput),
        (custom_dev, DeviceIoDirection::DisplayOutput),
        (undef_dev, DeviceIoDirection::DisplayOutput),
        (undef_dev, DeviceIoDirection::DisplayOutput),
    ] {
        validate_accept_display_device(
            dev,
            dir,
            sp(),
            SpecialNamesCheckEnv {
                scope,
                symtab: &symtab,
                dialect: &dialect,
                interner: &interner,
            },
            &mut sink,
        );
    }
    assert!(sink.has_errors());
}
