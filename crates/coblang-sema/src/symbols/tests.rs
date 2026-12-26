//! Unit tests for `symbols`.

use std::path::Path;

use super::*;
use coblang_common::{ExpansionId, FileConnectorId, FileId, SourceFormat};
use coblang_diag::{SourceMap, WarningPolicy};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::parse_preprocessed_unit;

/// Creates a synthetic non-zero [`SourceSpan`].
fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(1),
        ByteLength::new(4),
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

/// Parses free-form COBOL `src` into `(CompilationGroup, SymbolInterner)`.
///
/// # Arguments
///
/// * `src` - Free-form COBOL source text.
fn parse_group(src: &str) -> (CompilationGroup, SymbolInterner) {
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let resolver = InMemoryCopybookResolver::new();
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let empty_grp = CompilationGroup {
        units: Vec::new(),
        turn_directives: Vec::new(),
        dpc_in_data_directives: Vec::new(),
        span: sp(),
    };
    let out_grp =
        preprocess_source_file("sym.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
            .ok()
            .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
            .unwrap_or(empty_grp);
    (out_grp, interner)
}

/// Exercises custom/disabled special registers and `evict_synthesized_register_chain`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn custom_registers_and_eviction_chain() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    assert!(symtab.scope(ScopeId::new(99)).is_none());
    assert!(symtab.scope_mut(ScopeId::new(99)).is_none());
    symtab.register_device_mnemonic(ScopeId::new(99), SymbolId::new(0), SymbolId::new(1));
    symtab.evict_synthesized_register_chain(ScopeId::new(99), SymbolId::new(0), &[]);

    let parent = symtab.create_scope(None);
    let child = symtab.create_scope(Some(parent));
    let pre_scope = symtab.create_scope(None);
    let mut items = Vec::new();
    let _ignored = symtab.inject_special_registers(parent, &mut items, &mut interner);

    let tally_sym = sym(&mut interner, "TALLY");
    let dbg_sym = sym(&mut interner, "DEBUG-ITEM");
    for pre_sym in [tally_sym, dbg_sym] {
        symtab.insert_symbol(
            pre_scope,
            pre_sym,
            SymbolCandidate {
                target: ResolvedSymbol::File(FileConnectorId::new(0)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    let _ignored = symtab.inject_special_registers(pre_scope, &mut items, &mut interner);
    symtab.evict_synthesized_register_chain(pre_scope, tally_sym, &items);

    let mut custom = BTreeSet::new();
    let _ignored = custom.insert(String::from("MY-REG"));
    let _ignored = custom.insert(String::from("CURRENT-DATE"));
    let _ignored = custom.insert(String::from("TIME-OF-DAY"));
    let _ignored = custom.insert(String::from("RETURN-CODE"));
    let _ignored = symtab.inject_custom_registers(child, &custom, &mut items, &mut interner);
    let _ignored = symtab.inject_custom_registers(child, &custom, &mut items, &mut interner);

    let user_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
    items.push(HirDataItem {
        id: user_id,
        scope: child,
        name: Some(tally_sym),
        level: LevelNumber::Hierarchy(1),
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        },
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 1,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: sp(),
    });
    symtab.insert_symbol(
        child,
        tally_sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(user_id),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let rc_sym = sym(&mut interner, "RETURN-CODE");
    let unused_sym = sym(&mut interner, "NEVER-INSERTED");
    symtab.evict_synthesized_register_chain(child, unused_sym, &items);
    symtab.evict_synthesized_register_chain(child, rc_sym, &items);
    symtab.evict_synthesized_register_chain(child, tally_sym, &items);
    assert!(symtab.resolve_symbol_silent(child, rc_sym, &[]).is_none());
    assert_eq!(
        symtab.resolve_symbol_silent(child, tally_sym, &[]),
        Some(ResolvedSymbol::DataItem(user_id))
    );
}

/// Fixture bundle for sectioned procedure-resolution tests.
struct SectionedProcFixture {
    /// Populated symbol interner.
    interner: SymbolInterner,
    /// Populated symbol table.
    symtab: SymbolTable,
    /// Root scope ID.
    scope: ScopeId,
    /// Section symbols `[S-1, S-2, S-3]`.
    secs: [SymbolId; 3],
    /// Paragraph symbols `[L, E-2, U-PARA, NO-SUCH-PARA]`.
    paras: [SymbolId; 4],
    /// Expected resolved [`ProcedureId`]s `[proc_local, proc_sec2, proc_ext2, proc_unsec]`.
    ids: [ProcedureId; 4],
}

/// Constructs a [`SectionedProcFixture`] with multiple sections and duplicate paragraph names.
fn build_sectioned_proc_fixture() -> SectionedProcFixture {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let s1 = sym(&mut interner, "S-1");
    let s2 = sym(&mut interner, "S-2");
    let s3 = sym(&mut interner, "S-3");
    let l_sym = sym(&mut interner, "L");
    let e2 = sym(&mut interner, "E-2");
    let unsec = sym(&mut interner, "U-PARA");
    let undef = sym(&mut interner, "NO-SUCH-PARA");
    symtab.register_device_mnemonic(scope, s1, s2);
    let proc_local = ProcedureId::new(1);
    let proc_sec2 = ProcedureId::new(2);
    let proc_ext2 = ProcedureId::new(4);
    let proc_unsec = ProcedureId::new(6);
    for sc in &mut symtab.scopes {
        sc.procedures.extend([
            ProcedureEntry {
                id: ProcedureId::new(0),
                name: s1,
                section: None,
            },
            ProcedureEntry {
                id: proc_local,
                name: l_sym,
                section: Some(s1),
            },
            ProcedureEntry {
                id: proc_sec2,
                name: s2,
                section: None,
            },
            ProcedureEntry {
                id: ProcedureId::new(3),
                name: l_sym,
                section: Some(s2),
            },
            ProcedureEntry {
                id: proc_ext2,
                name: e2,
                section: Some(s2),
            },
            ProcedureEntry {
                id: ProcedureId::new(5),
                name: s3,
                section: None,
            },
            ProcedureEntry {
                id: proc_unsec,
                name: unsec,
                section: None,
            },
        ]);
    }
    SectionedProcFixture {
        interner,
        symtab,
        scope,
        secs: [s1, s2, s3],
        paras: [l_sym, e2, unsec, undef],
        ids: [proc_local, proc_sec2, proc_ext2, proc_unsec],
    }
}

/// Exercises `resolve_procedure_in_section` local section disambiguation and cross-section `GO TO` warnings.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn resolve_procedure_local_disambiguation() {
    let fx = build_sectioned_proc_fixture();
    let [s1, s2, s3] = fx.secs;
    let [l_sym, _, _, _] = fx.paras;
    let [proc_local, proc_sec2, _, _] = fx.ids;
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let _ignored = pol.apply_cli_flag("-Wunreachable");
    let mut sink = DiagnosticSink::new(pol, 100);
    assert!(
        fx.symtab
            .resolve_procedure_in_section(
                SectionProcedureLookup {
                    scope: ScopeId::new(99),
                    name: l_sym,
                    section_qual: None,
                    current_section: None,
                    emit_goto_warnings: false,
                    span: sp(),
                },
                &fx.interner,
                &mut sink
            )
            .is_none()
    );
    assert_eq!(
        fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: l_sym,
                section_qual: Some(s1),
                current_section: Some(s3),
                emit_goto_warnings: false,
                span: sp(),
            },
            &fx.interner,
            &mut sink
        ),
        Some(proc_local)
    );
    assert_eq!(
        fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: l_sym,
                section_qual: None,
                current_section: Some(s1),
                emit_goto_warnings: true,
                span: sp(),
            },
            &fx.interner,
            &mut sink
        ),
        Some(proc_local)
    );
    let _ignored = fx.symtab.resolve_procedure_in_section(
        SectionProcedureLookup {
            scope: fx.scope,
            name: l_sym,
            section_qual: None,
            current_section: None,
            emit_goto_warnings: false,
            span: sp(),
        },
        &fx.interner,
        &mut sink,
    );
    let _ignored = fx.symtab.resolve_procedure_in_section(
        SectionProcedureLookup {
            scope: fx.scope,
            name: s1,
            section_qual: None,
            current_section: Some(s1),
            emit_goto_warnings: true,
            span: sp(),
        },
        &fx.interner,
        &mut sink,
    );
    assert_eq!(
        fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: s2,
                section_qual: None,
                current_section: Some(s1),
                emit_goto_warnings: true,
                span: sp(),
            },
            &fx.interner,
            &mut sink
        ),
        Some(proc_sec2)
    );
}

/// Exercises `resolve_procedure_in_section` foreign/unsectioned `GO TO`, ambiguity, undefined, and duplicate targets.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn resolve_procedure_ambiguity_and_duplicates() {
    let mut fx = build_sectioned_proc_fixture();
    let [s1, _, s3] = fx.secs;
    let [l_sym, e2, unsec, undef] = fx.paras;
    let [_, _, proc_ext2, proc_unsec] = fx.ids;
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 100);
    assert_eq!(
        fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: e2,
                section_qual: None,
                current_section: Some(s1),
                emit_goto_warnings: true,
                span: sp(),
            },
            &fx.interner,
            &mut sink
        ),
        Some(proc_ext2)
    );
    assert_eq!(
        fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: unsec,
                section_qual: None,
                current_section: Some(s1),
                emit_goto_warnings: true,
                span: sp(),
            },
            &fx.interner,
            &mut sink
        ),
        Some(proc_unsec)
    );
    let _ignored = fx.symtab.resolve_procedure_in_section(
        SectionProcedureLookup {
            scope: fx.scope,
            name: l_sym,
            section_qual: None,
            current_section: Some(s3),
            emit_goto_warnings: false,
            span: sp(),
        },
        &fx.interner,
        &mut sink,
    );
    let _ignored = fx.symtab.resolve_procedure_in_section(
        SectionProcedureLookup {
            scope: fx.scope,
            name: undef,
            section_qual: None,
            current_section: Some(s1),
            emit_goto_warnings: true,
            span: sp(),
        },
        &fx.interner,
        &mut sink,
    );
    let _ignored = fx.symtab.resolve_procedure_in_section(
        SectionProcedureLookup {
            scope: fx.scope,
            name: undef,
            section_qual: None,
            current_section: Some(s1),
            emit_goto_warnings: false,
            span: sp(),
        },
        &fx.interner,
        &mut sink,
    );
    for sc in &mut fx.symtab.scopes {
        sc.procedures.push(ProcedureEntry {
            id: ProcedureId::new(7),
            name: l_sym,
            section: Some(s1),
        });
    }
    let _ignored = fx.symtab.resolve_procedure_in_section(
        SectionProcedureLookup {
            scope: fx.scope,
            name: l_sym,
            section_qual: Some(s1),
            current_section: Some(s1),
            emit_goto_warnings: false,
            span: sp(),
        },
        &fx.interner,
        &mut sink,
    );
    assert!(sink.has_errors());
}

/// Exercises all exact/partial/ambiguous/global/qualifier branches of `lookup_symbol_status`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn lookup_symbol_status_all_branches() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let parent = symtab.create_scope(None);
    let child = symtab.create_scope(Some(parent));
    let leaf = sym(&mut interner, "FLD");
    let q1 = sym(&mut interner, "GRP-A");
    let q2 = sym(&mut interner, "GRP-B");
    let g_const = sym(&mut interner, "G-CONST");
    symtab.insert_group_global_constant(g_const, HirConstValue::Bytes(vec![b'7']));

    symtab.insert_symbol(
        parent,
        leaf,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(1)),
            qualifiers: vec![q1],
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.insert_symbol(
        parent,
        leaf,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(2)),
            qualifiers: vec![q2],
            visibility: GlobalVisibility::Global,
        },
    );
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    assert!(
        symtab
            .resolve_symbol(ScopeId::new(99), leaf, &[], sp(), &interner, &mut sink)
            .is_none()
    );
    assert_eq!(
        symtab.resolve_symbol(child, leaf, &[q2], sp(), &interner, &mut sink),
        Some(ResolvedSymbol::DataItem(DataItemId::new(2)))
    );
    assert_eq!(
        symtab.resolve_symbol(child, leaf, &[], sp(), &interner, &mut sink),
        Some(ResolvedSymbol::DataItem(DataItemId::new(2)))
    );
    assert!(
        symtab
            .resolve_symbol(child, leaf, &[q1], sp(), &interner, &mut sink)
            .is_none()
    );
    assert_eq!(
        symtab.resolve_symbol(child, g_const, &[], sp(), &interner, &mut sink),
        Some(ResolvedSymbol::Constant(HirConstValue::Bytes(vec![b'7'])))
    );
    assert!(
        symtab
            .resolve_symbol(child, g_const, &[q1], sp(), &interner, &mut sink)
            .is_none()
    );

    symtab.insert_symbol(
        child,
        leaf,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(3)),
            qualifiers: vec![q1],
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.insert_symbol(
        child,
        leaf,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(4)),
            qualifiers: vec![q2],
            visibility: GlobalVisibility::Local,
        },
    );
    let _ignored = symtab.resolve_symbol(child, leaf, &[], sp(), &interner, &mut sink);
    symtab.insert_symbol(
        child,
        leaf,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(5)),
            qualifiers: vec![q1],
            visibility: GlobalVisibility::Local,
        },
    );
    let _ignored = symtab.resolve_symbol(child, leaf, &[q1], sp(), &interner, &mut sink);
}

/// Exercises `validate_compilation_group_definitions` on C keywords, `COMMON`, nested collisions, and `PROGRAM-ID` identifiers.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn compilation_group_program_id_and_nesting_diagnostics() {
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. short IS COMMON.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F-IN ASSIGN TO 'f'.
DATA DIVISION.
FILE SECTION.
FD F-IN.
01 F-REC PIC X.
WORKING-STORAGE SECTION.
01 FILLER PIC X.
01 short PIC X.
01 OUTER-VAR PIC X.
PROCEDURE DIVISION RETURNING UNDEF-RET.
short.
P-OK.
S-SEC SECTION.
short.
P-OK2.
STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-CMN IS COMMON.
PROCEDURE DIVISION.
GOBACK.
END PROGRAM SUB-CMN.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-VAR.
PROCEDURE DIVISION.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-VAR.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM OUTER-VAR.
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-CMN.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM SUB-CMN.
END PROGRAM OUTER-VAR.
END PROGRAM short.
IDENTIFICATION DIVISION.
PROGRAM-ID. short.
PROCEDURE DIVISION.
short SECTION.
STOP RUN.
END PROGRAM short.
IDENTIFICATION DIVISION.
CLASS-ID. C-DUMMY.
END CLASS C-DUMMY.
";
    let (grp, interner) = parse_group(src);
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 200);
    validate_compilation_group_definitions(&grp, Some("short"), &interner, &mut sink);
    validate_compilation_group_definitions(&grp, Some("ok_stem"), &interner, &mut sink);
    let iso2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    validate_program_group_definitions(&grp, &iso2023, &interner, &mut sink);
    validate_program_group_definitions(&grp, &gnu_cfg, &interner, &mut sink);
    validate_main_program_returning_omitted(
        ProgramEntryRole::ExecutableMain,
        ReturningHeaderClause::Omitted,
        sp(),
        &mut sink,
    );
    validate_main_program_returning_omitted(
        ProgramEntryRole::ExecutableMain,
        ReturningHeaderClause::NamedOrAbsent,
        sp(),
        &mut sink,
    );
    validate_main_program_returning_omitted(
        ProgramEntryRole::Subprogram,
        ReturningHeaderClause::Omitted,
        sp(),
        &mut sink,
    );
    let long_id = "A".repeat(35);
    for bad_id in [
        "",
        " p",
        "p ",
        "-p",
        "A/B",
        "A\\B",
        "A'B",
        "A\"B",
        long_id.as_str(),
    ] {
        validate_program_id_identifier(bad_id, sp(), &mut sink);
    }
    assert!(sink.has_errors());
}

/// Exercises `FUNCTION-ID` prototypes/definitions and `RETURNING` validation.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn function_units_returning_and_procedure_labels() {
    let src = r#"
IDENTIFICATION DIVISION.
FUNCTION-ID. F1 AS "f1" IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R1 PIC 9.
PROCEDURE DIVISION RETURNING R1.
END FUNCTION F1.
IDENTIFICATION DIVISION.
FUNCTION-ID. F1 AS "f1" IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R1 PIC 9.
PROCEDURE DIVISION RETURNING R1.
END FUNCTION F1.
IDENTIFICATION DIVISION.
FUNCTION-ID. F1 AS "f1".
DATA DIVISION.
LINKAGE SECTION.
01 R1 PIC 9.
PROCEDURE DIVISION RETURNING R1.
GOBACK.
END FUNCTION F1.
IDENTIFICATION DIVISION.
FUNCTION-ID. F2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-R PIC 9.
PROCEDURE DIVISION RETURNING WS-R.
GOBACK.
END FUNCTION F2.
IDENTIFICATION DIVISION.
FUNCTION-ID. F2.
PROCEDURE DIVISION.
GOBACK.
END FUNCTION F2.
IDENTIFICATION DIVISION.
FUNCTION-ID. F3.
DATA DIVISION.
LINKAGE SECTION.
01 G1.
   05 SUB-R PIC 9 OCCURS 2.
PROCEDURE DIVISION USING SUB-R RETURNING SUB-R.
GOBACK.
END FUNCTION F3.
IDENTIFICATION DIVISION.
FUNCTION-ID. F4.
DATA DIVISION.
LINKAGE SECTION.
01 BASE-R PIC 9.
01 RED-R REDEFINES BASE-R PIC 9.
PROCEDURE DIVISION RETURNING RED-R.
GOBACK.
END FUNCTION F4.
IDENTIFICATION DIVISION.
FUNCTION-ID. F2 IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
77 R77 PIC 9.
PROCEDURE DIVISION RETURNING R77.
END FUNCTION F2.
"#;
    let (grp, interner) = parse_group(src);
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 200);
    validate_compilation_group_definitions(&grp, None, &interner, &mut sink);
    assert!(sink.has_errors());
}

/// Exercises `validate_procedure_division_labels` duplicate sections/paragraphs and COBOL-2014 variable reuse.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn procedure_label_redefinitions_and_iso_reuse() {
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 200);
    let lbl_src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. LBLPROG.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 WORD PIC 9.
PROCEDURE DIVISION.
U1.
U1.
U1 SECTION.
WORD SECTION.
WORD.
P-CLEAN.
STOP RUN.
END PROGRAM LBLPROG.
IDENTIFICATION DIVISION.
CLASS-ID. LBL-CLS.
END CLASS LBL-CLS.
";
    let (lbl_grp, mut lbl_int) = parse_group(lbl_src);
    let mut st = SymbolTable::default();
    let sc = st.create_scope(None);
    let w_sym = sym(&mut lbl_int, "WORD");
    st.insert_symbol(
        sc,
        w_sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(0)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    for unit in &lbl_grp.units {
        if let CompilationUnit::Program(p) = unit {
            validate_procedure_division_labels(&p.procedure, sc, &st, &iso, &lbl_int, &mut sink);
            validate_procedure_division_labels(&p.procedure, sc, &st, &gnu, &lbl_int, &mut sink);
        }
    }
    assert!(sink.has_errors());
}

/// Exercises `insert_group_global_constant` resolution across sibling scopes and qualified non-fallback.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn group_global_constant_resolution_branches() {
    let mut interner = SymbolInterner::new();
    let mut st = SymbolTable::default();
    let sc = st.create_scope(None);
    let g_sym = sym(&mut interner, "GLOB-78");
    let q_sym = sym(&mut interner, "SOME-GRP");
    let missing_sym = sym(&mut interner, "MISSING-78");
    st.insert_group_global_constant(g_sym, HirConstValue::Bytes(b"GVAL".to_vec()));

    assert!(matches!(
        st.resolve_symbol_silent(sc, g_sym, &[]),
        Some(ResolvedSymbol::Constant(_))
    ));
    assert!(st.resolve_symbol_silent(sc, g_sym, &[q_sym]).is_none());
    assert!(st.resolve_symbol_silent(sc, missing_sym, &[]).is_none());
}

/// Exercises `in_ignored_branch`, `evict_synthesized_debug_item_group`, `__MISSING_IDENT`,
///
/// dialect-reserved undefined words, duplicate `resolve_procedure`, synthetic/prototype programs,
/// section redefinitions, and `validate_main_program_using_params`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ignored_branch_debug_evict_synth_prog_and_main_using() {
    let mut interner = SymbolInterner::new();
    let s_undef = sym(&mut interner, "UNDEF-IG");
    let s_missing = sym(&mut interner, "__MISSING_IDENT");
    let s_other_res = sym(&mut interner, "CONSOLE");
    let s_proc_miss = sym(&mut interner, "NO-SUCH-PARA");

    let mut symtab = SymbolTable::default();
    let parent = symtab.create_scope(None);
    let child = symtab.create_scope(Some(parent));
    let mut items = Vec::new();
    let _ignored = symtab.inject_special_registers(parent, &mut items, &mut interner);
    let _ignored = symtab.inject_special_registers(child, &mut items, &mut interner);
    symtab.insert_symbol(
        child,
        SymbolId::new(99_999),
        SymbolCandidate {
            target: ResolvedSymbol::Condition88(0),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.evict_synthesized_debug_item_group(ScopeId::new(999), &items, &interner);
    symtab.evict_synthesized_debug_item_group(child, &items, &interner);

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    assert!(
        symtab
            .resolve_symbol(parent, s_missing, &[], sp(), &interner, &mut sink)
            .is_none()
    );
    let _ignored = symtab.resolve_symbol(parent, s_other_res, &[], sp(), &interner, &mut sink);
    let prev = symtab.set_in_ignored_branch(true);
    assert!(!prev);
    let _ignored = symtab.resolve_symbol(parent, s_undef, &[], sp(), &interner, &mut sink);
    let _ignored = symtab.resolve_symbol(parent, s_undef, &[], sp(), &interner, &mut sink);
    let _ignored = symtab.set_in_ignored_branch(false);
    let _ignored = symtab.resolve_procedure(parent, s_proc_miss, None, sp(), &interner, &mut sink);
    let _ignored = symtab.resolve_procedure(parent, s_proc_miss, None, sp(), &interner, &mut sink);

    let prog_src = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. FN-DUM.
END FUNCTION FN-DUM.
IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-P.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OUTER-P PIC X.
01 __SYNTH PIC X.
PROCEDURE DIVISION.
TOP-DUP.
CONTINUE.
SEC-A SECTION.
CONTINUE.
SEC-A SECTION.
SEC-A.
CONTINUE.
TOP-DUP SECTION.
STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. __SYNTH.
END PROGRAM __SYNTH.
END PROGRAM OUTER-P.
";
    let (mut grp, p_int) = parse_group(prog_src);
    let mut ignore_redef = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = ignore_redef.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ProgramNameRedefinition,
        coblang_diag::FeatureDisposition::Ignore,
    );
    for u in &mut grp.units {
        if let CompilationUnit::Program(p) = u {
            p.identification.program_id.raw_name = None;
            validate_procedure_section_redefinitions(&p.procedure, &p_int, &mut sink);
        }
    }
    validate_program_group_definitions(&grp, &ignore_redef, &p_int, &mut sink);
    exercise_main_using_unit_helper();
}

/// Exercises `validate_main_program_using_params` and `first_proc_division_stmt_span` across all AST shapes.
fn exercise_main_using_unit_helper() {
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 200);
    let snippets = [
        "IDENTIFICATION DIVISION.\nFUNCTION-ID. F0.\nEND FUNCTION F0.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. M0.\nPROCEDURE DIVISION USING P-G.\n    STOP RUN.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. M1.\nPROCEDURE DIVISION.\nP1.\n    CONTINUE.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. M2.\nPROCEDURE DIVISION.\nSEC1 SECTION.\n    CONTINUE.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. M3.\nPROCEDURE DIVISION.\nSEC1 SECTION.\nP1.\n    CONTINUE.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. M4.\nPROCEDURE DIVISION.\nP1.\nSEC1 SECTION.\nP2.\n",
    ];
    for (idx, snippet) in snippets.iter().enumerate() {
        let (mut grp, mut int) = parse_group(snippet);
        let p_sym = sym(&mut int, "P-G");
        let c0_sym = sym(&mut int, "C-LEN");
        let c1_sym = sym(&mut int, "C-TXT");
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        for u in &mut grp.units {
            if let CompilationUnit::Program(p) = u {
                if idx > 0 {
                    p.procedure.span = None;
                    p.procedure
                        .header
                        .using_params
                        .push(coblang_syntax::ast::UsingParam {
                            mode: coblang_syntax::ast::PassingMode::ByReference,
                            optionality: coblang_syntax::ast::ParamOptionality::Required,
                            name: p_sym,
                            span: sp(),
                        });
                }
                validate_main_program_using_params(
                    ProgramEntryRole::ExecutableMain,
                    &p.procedure,
                    sc,
                    &st,
                    &[],
                    &int,
                    &mut sink,
                );
                if idx == 0 {
                    validate_main_program_using_params(
                        ProgramEntryRole::Subprogram,
                        &p.procedure,
                        sc,
                        &st,
                        &[],
                        &int,
                        &mut sink,
                    );
                    let mut ch_proc = p.procedure.clone();
                    ch_proc.header.chaining_params.push(p_sym);
                    validate_main_program_using_params(
                        ProgramEntryRole::ExecutableMain,
                        &ch_proc,
                        sc,
                        &st,
                        &[],
                        &int,
                        &mut sink,
                    );
                    let mut no_u = p.procedure.clone();
                    no_u.header.using_params.clear();
                    validate_main_program_using_params(
                        ProgramEntryRole::ExecutableMain,
                        &no_u,
                        sc,
                        &st,
                        &[],
                        &int,
                        &mut sink,
                    );
                    check_main_using_item_variants(
                        &p.procedure,
                        sc,
                        &mut st,
                        (p_sym, c0_sym, c1_sym),
                        &int,
                        &mut sink,
                    );
                }
            }
        }
    }
}

/// Constructs a synthetic `LINKAGE SECTION` [`HirDataItem`] for `USING` parameter validation tests.
///
/// # Arguments
///
/// * `sc` - Scope ID.
/// * `id` - Raw item ID.
/// * `nm` - Optional item name.
/// * `ty` - Item [`HirType`].
/// * `children` - Child [`DataItemId`] list.
fn mk_using_test_item(
    sc: ScopeId,
    id: u32,
    nm: Option<SymbolId>,
    ty: HirType,
    children: Vec<DataItemId>,
) -> HirDataItem {
    HirDataItem {
        id: DataItemId::new(id),
        scope: sc,
        name: nm,
        level: LevelNumber::Hierarchy(1),
        parent: None,
        children,
        section: HirStorageSection::Linkage,
        ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 4,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: sp(),
    }
}

/// Exercises valid, invalid, named, `FILLER`, and out-of-bounds parameter item trees for `validate_main_program_using_params`.
///
/// # Arguments
///
/// * `proc_div` - Parsed [`ProcedureDivision`].
/// * `sc` - Scope ID.
/// * `st` - Mutable [`SymbolTable`].
/// * `syms` - `(p_sym, c0_sym, c1_sym)` parameter and child symbols.
/// * `int` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn check_main_using_item_variants(
    proc_div: &ProcedureDivision,
    sc: ScopeId,
    st: &mut SymbolTable,
    syms: (SymbolId, SymbolId, SymbolId),
    int: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (p_sym, c0_sym, c1_sym) = syms;
    st.insert_symbol(
        sc,
        p_sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(0)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let run = |items: &[HirDataItem], sink_ref: &mut DiagnosticSink| {
        validate_main_program_using_params(
            ProgramEntryRole::ExecutableMain,
            proc_div,
            sc,
            st,
            items,
            int,
            sink_ref,
        );
    };
    run(&[], sink);
    let gty = HirType::Group {
        static_byte_len: 4,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    run(
        &[mk_using_test_item(sc, 0, None, gty.clone(), Vec::new())],
        sink,
    );
    run(
        &[mk_using_test_item(
            sc,
            0,
            None,
            gty.clone(),
            vec![DataItemId::new(9), DataItemId::new(10)],
        )],
        sink,
    );
    let s16_ty = HirType::BinaryInt {
        byte_width: 2,
        digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::BigEndian,
        trunc: TruncationPolicy::TruncateToPic,
    };
    let disp_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let grp_12 = mk_using_test_item(
        sc,
        0,
        None,
        gty,
        vec![DataItemId::new(1), DataItemId::new(2)],
    );
    run(
        &[
            grp_12.clone(),
            mk_using_test_item(sc, 1, Some(c0_sym), s16_ty, Vec::new()),
            mk_using_test_item(sc, 2, Some(c1_sym), disp_ty, Vec::new()),
        ],
        sink,
    );
    for (n0, n1) in [(Some(c0_sym), Some(c1_sym)), (None, None)] {
        run(
            &[
                grp_12.clone(),
                mk_using_test_item(sc, 1, n0, HirType::Pointer, Vec::new()),
                mk_using_test_item(sc, 2, n1, HirType::Pointer, Vec::new()),
            ],
            sink,
        );
    }
}

/// Exercises `SymbolTable::inject_custom_registers` when the interner reaches its capacity limit.
///
/// # Panics
///
/// Panics if the capacity-limited interner unexpectedly succeeds.
#[test]
fn inject_custom_registers_interner_limit_error() {
    let mut st = SymbolTable::default();
    let sc = st.create_scope(None);
    let regs = BTreeSet::from([String::from("TIME-OF-DAY")]);
    let mut items = Vec::new();
    let mut capped = SymbolInterner::with_limit(0);
    assert!(
        st.inject_custom_registers(sc, &regs, &mut items, &mut capped)
            .is_err()
    );
}
