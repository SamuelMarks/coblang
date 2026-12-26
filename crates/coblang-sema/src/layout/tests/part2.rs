//! Unit test slice `part2` for `layout`.

use super::*;

/// Exercises `SyncDialectRule` alignment tables and custom/disabled special registers.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sync_dialect_rules_and_register_overrides() {
    let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
    assert_eq!(
        SyncDialectRule::from_dialect_config(&iso),
        SyncDialectRule::Cobol2002
    );
    let mut ignored_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = ignored_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SynchronizedClause,
        FeatureDisposition::Ignore,
    );
    assert_eq!(
        SyncDialectRule::from_dialect_config(&ignored_cfg),
        SyncDialectRule::Ignored
    );
    let mf_no = DialectConfig::for_dialect(Dialect::MicroFocus);
    assert_eq!(
        SyncDialectRule::from_dialect_config(&mf_no),
        SyncDialectRule::MicroFocus
    );
    let mut mf_ibm = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf_ibm.binary_size = BinarySizePolicy::TwoFourEight;
    assert_eq!(
        SyncDialectRule::from_dialect_config(&mf_ibm),
        SyncDialectRule::IbmDefault
    );
    assert_eq!(
        SyncDialectRule::Ignored.alignment_for_item(
            SyncAlignment::SyncLeft,
            None,
            &HirType::Pointer,
        ),
        1
    );

    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TSYNC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 MY-REG PIC X(4).
01 TALLY PIC 999 VALUE 1.
01 G-SYNC.
   05 C1 PIC X.
   05 B2 PIC S9(4) COMP SYNC.
   05 B4 PIC S9(9) COMP SYNC.
   05 B8 PIC S9(18) COMP SYNC.
   05 F4 USAGE COMP-1 SYNC.
   05 F8 USAGE COMP-2 SYNC.
   05 P8 USAGE POINTER SYNC.
PROCEDURE DIVISION.
STOP RUN.
";
    let mut cfg = DialectConfig::for_dialect(Dialect::Ibm);
    let _ignored = cfg.custom_registers.insert(String::from("MY-REG"));
    let _ignored = cfg.disabled_registers.insert(String::from("RETURN-CODE"));
    let (_, msgs_ibm) = solve_src(src, &cfg);
    assert!(
        msgs_ibm
            .iter()
            .any(|m| m.contains("redefinition of `MY-REG`"))
    );
    let _ignored = solve_src(src, &iso);
    let _ignored = solve_src(src, &mf_no);
}

/// Exercises `OCCURS`, `ODO`, `ODOSLIDE`, `OCCURS UNBOUNDED`, and `INDEXED BY` diagnostics.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn occurs_odo_odoslide_and_unbounded_rules() {
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TOCC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BAD-UNB OCCURS 0 TO UNBOUNDED DEPENDING ON N1 PIC X.
01 N1 PIC 99.
01 BAD-ALPHA PIC XX.
01 G1.
   05 T1 OCCURS 5 TO 2 DEPENDING ON BAD-ALPHA INDEXED BY IDX1 ASCENDING KEY IS K1.
  10 K1 PIC X.
   05 T2 OCCURS 1 TO 4.
  10 C2 PIC X.
01 G2.
   05 ODO-A OCCURS 1 TO 3 DEPENDING ON N1 PIC X.
   05 N2 PIC 99.
   05 ODO-B OCCURS 1 TO 3 DEPENDING ON N2 PIC X.
01 G3.
   05 P-OCC OCCURS 3.
  10 NEST-ODO OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
LINKAGE SECTION.
01 LK-ROOT.
   05 LK-CNT PIC 999.
   05 LK-UNB OCCURS 0 TO UNBOUNDED DEPENDING ON LK-CNT PIC X(3).
PROCEDURE DIVISION.
STOP RUN.
";
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (out_gnu, msgs_gnu) = solve_src(src, &gnu);
    assert!(!out_gnu.dynamic_length_items.is_empty());
    assert!(msgs_gnu.iter().any(|m| m.contains("LINKAGE SECTION")));
    assert!(msgs_gnu.iter().any(|m| m.contains("elementary integer")));
    assert!(msgs_gnu.iter().any(|m| m.contains("INDEXED")));

    let mut slide = DialectConfig::for_dialect(Dialect::Gnu);
    slide.odo_slide = coblang_diag::OdoSlidePolicy::SlideVariablyLocated;
    let (_, msgs_slide) = solve_src(src, &slide);
    assert!(
        msgs_slide
            .iter()
            .any(|m| m.contains("does not have a fixed location"))
    );
}

/// Exercises `REDEFINES`, IBM pointer promotion, `66 RENAMES`, `VALUE` tables, and implicit `PICTURE` inference.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn redefines_renames_value_and_implicit_picture() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TRED.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-LEN VALUE 4.
01 CONST-ITEM PIC X(K-LEN + 2 * 1).
01 IMP-STR VALUE "HELLO".
01 IMP-INT VALUE -123.
01 IMP-DEC VALUE 12.34.
01 IBM-W PIC S9(9) COMP.
01 IBM-P REDEFINES IBM-W USAGE POINTER.
01 R-BASE PIC XX.
01 R-MID PIC X.
01 R-CHAIN REDEFINES R-BASE PIC X(4).
01 R-SUB-GRP.
   05 S-BASE PIC X.
   05 S-BIG REDEFINES S-BASE PIC XXX VALUE "ABC".
01 TBL-GRP.
   05 TBL-EL PIC 99 OCCURS 2 VALUES ARE 10 20 30.
01 REN-GRP.
   05 A1 PIC X.
   05 A2 PIC X.
66 R-REV RENAMES A2 THRU A1.
PROCEDURE DIVISION.
STOP RUN.
"#;
    let ibm = DialectConfig::for_dialect(Dialect::Ibm);
    let (_, msgs_ibm) = solve_src(src, &ibm);
    assert!(msgs_ibm.iter().any(|m| m.contains("implicit picture")));
    assert!(msgs_ibm.iter().any(|m| m.contains("REDEFINES")));
    assert!(
        msgs_ibm
            .iter()
            .any(|m| m.contains("RENAMES") || m.contains("THRU"))
    );
}

/// Exercises `TYPEDEF`, `TYPE`, `SAME AS`, `IS SPECIAL-NAMES CRT STATUS`, and non-matching level hierarchies.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn typedef_same_as_crt_status_and_level_hierarchy() {
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TTYP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
CRT STATUS IS CRT-S1
CURSOR IS CUR-S1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 T-PAIR IS TYPEDEF.
   05 P-A PIC X(2).
   05 P-B PIC 9(2).
05 BAD-TD IS TYPEDEF PIC X.
01 INST-1 TYPE T-PAIR.
77 INST-77 TYPE T-PAIR.
01 INST-BAD TYPE NO-SUCH-TYPE.
01 G-OCC-SYNC.
   05 SUB-OCC OCCURS 2.
  10 S-CH PIC X.
  10 S-WD PIC S9(4) COMP SYNC.
01 IRR-GRP.
   05 I-A.
  10 I-SUB PIC X.
   03 I-B PIC X.
01 BASE-EL PIC X(4).
01 SAME-OK SAME AS BASE-EL.
01 SAME-SELF SAME AS SAME-SELF.
01 SAME-CLAUSE SAME AS BASE-EL PIC X.
01 SAME-SUB SAME AS BASE-EL.
   05 SUB-AFTER PIC X.
77 SAME-77-GRP SAME AS IRR-GRP.
01 CRT-S1 PIC 99 IS SPECIAL-NAMES CRT STATUS.
01 CRT-S2 PIC XX IS SPECIAL-NAMES CRT STATUS.
01 CRT-G1 IS SPECIAL-NAMES CRT STATUS.
   05 CG-A PIC XX.
01 CRT-PTR USAGE POINTER IS SPECIAL-NAMES CRT STATUS.
01 CUR-S1 PIC 9(4) IS SPECIAL-NAMES CURSOR.
PROCEDURE DIVISION.
STOP RUN.
";
    let mut strict_iso = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = strict_iso.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SameAsClause,
        FeatureDisposition::Unconformable,
    );
    let (_, msgs_iso) = solve_src(src, &strict_iso);
    assert!(msgs_iso.iter().any(|m| m.contains("TYPEDEF")));
    assert!(msgs_iso.iter().any(|m| m.contains("SAME AS")));
    assert!(msgs_iso.iter().any(|m| m.contains("CRT STATUS")));
    assert!(msgs_iso.iter().any(|m| m.contains("no previous data item")));

    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let _ignored = solve_src(src, &c23);
    let ibm = DialectConfig::for_dialect(Dialect::Ibm);
    let _ignored = solve_src(src, &ibm);
}

/// Exercises `66 RENAMES` spanning pointer/ODO/88/78, `88` literal capacity warnings, and `VALUES ARE` / `OCCURS` relaxations.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn renames_88_capacity_and_relaxed_occurs_values() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TREN88.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-C78 VALUE 5.
01 TOP-OCC OCCURS 2 PIC X.
01 SCALAR-PLURAL PIC 99 VALUES ARE 12.
01 GRP-VAL VALUE 123.
   05 GV-1 PIC XXX.
01 C-NUM PIC 99.
   88 C-INT-BIG VALUE 999.
   88 C-INT-BIG VALUE 12.345.
   88 C-DEC-BIG VALUE 999.9.
01 C-STR PIC XX.
   88 C-STR-BIG VALUE "ABCD".
01 REC-A.
   05 A-FIRST PIC X.
   05 A-PTR USAGE POINTER.
   05 A-CNT PIC 9.
   05 A-ODO OCCURS 1 TO 2 DEPENDING ON A-CNT PIC X.
   05 A-LAST PIC X.
66 R-SPAN RENAMES A-FIRST THRU A-LAST.
66 R-88 RENAMES C-INT-BIG.
66 R-78 RENAMES K-C78.
66 R-SELF RENAMES A-FIRST THRU A-FIRST.
LINKAGE SECTION.
01 LK-NO-DEP OCCURS 0 TO UNBOUNDED PIC X.
PROCEDURE DIVISION.
STOP RUN.
"#;
    let mut warn_occ = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = warn_occ.feature_rules.insert(
        coblang_diag::FeatureRuleKey::TopLevelOccursClause,
        FeatureDisposition::Warning,
    );
    let (_, msgs_iso) = solve_src(src, &warn_occ);
    assert!(msgs_iso.iter().any(|m| m.contains("POINTER")));
    assert!(msgs_iso.iter().any(|m| m.contains("OCCURS DEPENDING")));
    assert!(msgs_iso.iter().any(|m| m.contains("condition-name")));
    assert!(msgs_iso.iter().any(|m| m.contains("constant")));
    assert!(msgs_iso.iter().any(|m| m.contains("VALUES ARE")));

    let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
    relaxed.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    relaxed.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let _ignored = solve_src(src, &relaxed);
}

/// Exercises empty `PIC.`, `78 ... GLOBAL` constants, and negative/positive constant `PICTURE` factors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn empty_pic_global_78_and_signed_pic_constants() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TPIC78.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-GLOB GLOBAL VALUE "GLOBP1".
78 K-LOC VALUE "LOC1".
01 K-C01 CONSTANT GLOBAL "C01".
01 NEG-INT CONSTANT -1.
78 NEG-DEC VALUE -2.
01 POS-INT CONSTANT 4.
01 EMPTY-PIC PIC.
01 BAD-NEG-1 PIC X(NEG-INT).
01 BAD-NEG-2 PIC X(NEG-DEC).
01 GOOD-POS PIC X(POS-INT).
PROCEDURE DIVISION.
STOP RUN.
"#;
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (_, msgs) = solve_src(src, &gnu);
    assert!(
        msgs.iter()
            .any(|m| m.contains("is not an unsigned positive integer"))
    );
}

/// Exercises `ibm-sync: ok`, 16-byte `MicroFocus` sync cap, unallocated scopes, `SYNC` on `OCCURS` groups, and non-root `ExpansionId`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sync_scope_and_precheck_edge_branches() {
    assert_sync_dialect_rule_alignments();

    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TSCP.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1 LINAGE IS 10 LINES.
01 F1-REC PIC X(4).
WORKING-STORAGE SECTION.
01 G-OCC-S.
   05 SUB-S OCCURS 2 SYNC.
  10 S-W PIC S9(4) COMP.
01 S-LR PIC X SYNC LEFT.
PROCEDURE DIVISION.
STOP RUN.
";
    let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
    let (_, msgs_iso) = solve_src(src, &iso);
    assert_eq!(msgs_iso, Vec::<String>::new());
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let (_, msgs_gnu) = solve_src(src, &gnu);
    assert!(
        msgs_gnu
            .iter()
            .any(|m| m.contains("SYNCHRONIZED LEFT/RIGHT"))
    );

    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let mut data = parse_data_for_test(src, &gnu, &mut interner, &mut sink);
    let mut symtab = SymbolTable::default();
    let _ignored = solve_data_division(
        &data,
        ScopeId::new(999),
        PictureContext::default(),
        &gnu,
        &mut symtab,
        &mut interner,
        &mut sink,
    );
    for first in data.working_storage.iter_mut().take(1) {
        first.level = LevelNumber::Hierarchy(5);
        first.span.expansion_id = coblang_common::ExpansionId::new(1);
    }
    let real_scope = symtab.create_scope(None);
    let _ignored = solve_data_division(
        &data,
        real_scope,
        PictureContext::default(),
        &gnu,
        &mut symtab,
        &mut interner,
        &mut sink,
    );
}

/// Exercises subordinate `TYPEDEF`/`SAME AS` instantiations, `TYPEDEF` with `88` & overrides, and `GLOBAL` `SAME AS`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn typedef_and_same_as_subordinate_and_clause_branches() {
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TTSA.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT FG ASSIGN TO 'fg.dat'.
DATA DIVISION.
FILE SECTION.
FD FG GLOBAL.
01 FG-REC.
   05 FG-BASE PIC X(2).
   05 FG-SA SAME AS FG-BASE.
WORKING-STORAGE SECTION.
01 FILLER IS TYPEDEF PIC X.
01 T-PAIR IS TYPEDEF.
   05 TP-A PIC X(2).
01 T-FLG IS TYPEDEF PIC X.
   88 TF-YES VALUE 'Y'.
01 R-ANCHOR PIC XX.
01 INST-OVR REDEFINES R-ANCHOR TYPE T-FLG OCCURS 2 VALUE 'YY'.
01 GRP-WRAP.
   05 SUB-TI TYPE T-PAIR.
   05 SUB-SA SAME AS FG-BASE.
77 IND-SA SAME AS FG-BASE.
01 SA-GLB GLOBAL SAME AS FG-BASE.
01 SA-QUAL SAME AS TP-A OF SUB-TI.
01 SA-UNDEF SAME AS NO-SUCH-TARGET.
01 SA-U SAME AS FG-BASE USAGE COMP.
01 SA-O SAME AS FG-BASE OCCURS 2.
01 SA-V SAME AS FG-BASE VALUE 'AB'.
PROCEDURE DIVISION.
STOP RUN.
";
    let mut rel = DialectConfig::for_dialect(Dialect::Gnu);
    rel.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let _ignored = rel.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SameAsClause,
        FeatureDisposition::Unconformable,
    );
    let (_, msgs) = solve_src(src, &rel);
    assert!(msgs.iter().any(|m| m.contains("illegal combination")));

    let orphan_src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TORPH.
DATA DIVISION.
WORKING-STORAGE SECTION.
05 ORPH-A.
   10 ORPH-B PIC X.
03 ORPH-C PIC X.
PROCEDURE DIVISION.
STOP RUN.
";
    let _ignored = solve_src(orphan_src, &rel);
}

/// Exercises `CRT STATUS` group/length checks, group `USAGE`/`SIGN` inheritance, strict IBM `TALLY`, `EXTERNAL VALUE`, and duplicate qualifiers.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn crt_status_inherited_sign_tally_and_dup_branches() {
    let sp = SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::ZERO,
        coblang_common::ByteLength::new(1),
        coblang_common::ExpansionId::ROOT,
    );
    let mut d_sink = DiagnosticSink::new(WarningPolicy::new(), 32);
    validate_crt_status_item_type_named(
        None,
        &HirType::Group {
            static_byte_len: 4,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
        sp,
        &mut d_sink,
    );
    validate_crt_status_item_type_named(
        Some("CRT-GRP"),
        &HirType::Group {
            static_byte_len: 5,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
        sp,
        &mut d_sink,
    );
    assert_eq!(d_sink.diagnostics().len(), 1);

    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TCRT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 TALLY PIC 99.
01 CRT-OK PIC X(4) IS SPECIAL-NAMES CRT STATUS.
01 EXT-VAL PIC X(4) EXTERNAL VALUE "ABCD".
01 G-COMP USAGE COMP.
   05 GC-CH PIC X(4).
01 G-DISP USAGE DISPLAY.
   05 GD-CH PIC X(4).
01 G-SIGN SIGN IS LEADING SEPARATE.
   05 GS-S PIC S99.
   05 GS-U PIC 99.
   05 GS-X PIC XX.
01 G-ANC.
   05 G-ANC PIC X.
01 SHARED-NM PIC X.
01 G-BIG-VAL VALUE "ABCDEF".
   05 GBV-C PIC XX.
01 N1 PIC 99.
01 R-GRP-BASE PIC X(10).
01 R-GRP-ODO REDEFINES R-GRP-BASE OCCURS 1 TO 2 DEPENDING ON N1.
   05 RGO-C PIC X.
01 TBL-SINGLE.
   05 TS-EL PIC 99 OCCURS 2 VALUES ARE 10.
LOCAL-STORAGE SECTION.
01 SHARED-NM PIC X.
PROCEDURE DIVISION.
STOP RUN.
"#;
    let mut ibm_strict = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_strict.relaxed_syntax = RelaxedSyntaxMode::Strict;
    let (_, msgs) = solve_src(src, &ibm_strict);
    assert!(msgs.iter().any(|m| m.contains("TALLY")));
    assert!(msgs.iter().any(|m| m.contains("group `USAGE` ignored")));
    assert!(msgs.iter().any(|m| m.contains("exceeds group size")));
}

/// Exercises `REDEFINES` interventions/external, `OCCURS` relaxations/nested `ODO`, and `66 RENAMES` anchor/table/order checks.
#[test]
fn redefines_occurs_and_renames_edge_branches() {
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TROR.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 F-DUP-66 PIC XX.
WORKING-STORAGE SECTION.
66 ORPH-66 RENAMES F-DUP-66.
01 EXT-B PIC XX EXTERNAL.
01 EXT-R REDEFINES EXT-B PIC X(4) EXTERNAL.
01 W-A PIC XX.
77 W-77 PIC X.
01 W-RA REDEFINES W-A PIC XX.
01 W-INT1 PIC XX.
01 W-INT2 PIC XX.
01 W-RINT REDEFINES W-INT1 PIC XX.
01 N1 PIC 99.
01 N2 PIC 99.
01 G-OCC-EDGES.
   05 O-NO-TO OCCURS 4 DEPENDING ON N1 PIC X.
   05 O-TO-ONLY OCCURS 1 TO 4 PIC X.
   05 O-EQ OCCURS 3 TO 3 DEPENDING ON N1 PIC X.
   05 O-OUTER OCCURS 1 TO 3 DEPENDING ON N1.
  10 O-IN-GRP OCCURS 1 TO 2 DEPENDING ON N2.
     15 OIG-C PIC X.
  10 O-IN-EL OCCURS 1 TO 2 DEPENDING ON N2 PIC X.
01 REC-1.
   05 R1-F PIC XX.
   88 R1-C88 VALUE 'AA'.
66 R1-F RENAMES R1-F.
66 F-DUP-66 RENAMES R1-F.
66 R-QUAL RENAMES R1-F OF REC-1.
01 REC-2.
   05 R2-A PIC XX.
   05 R2-B PIC XX.
   05 R2-RA REDEFINES R2-A PIC XX.
   05 R2-GRP.
  10 R2-SUB PIC X.
   05 R2-TBL OCCURS 2 PIC X.
66 R-WRONG-ANC RENAMES R1-F.
66 R-XREC RENAMES R2-A THRU R1-F OF REC-1.
66 R-FROM-OCC RENAMES R2-TBL.
66 R-THRU-OCC RENAMES R2-A THRU R2-TBL.
66 R-SUB-THRU RENAMES R2-GRP THRU R2-SUB.
66 R-REDEF-ORD RENAMES R2-B THRU R2-RA.
66 R-THRU-88 RENAMES R2-A THRU R1-C88.
LINKAGE SECTION.
01 LK-A PIC XX.
01 LK-T OCCURS 2 INDEXED BY IX-LK PIC X.
01 LK-RA REDEFINES LK-A PIC XX.
PROCEDURE DIVISION.
STOP RUN.
";
    let mut iso_rel = DialectConfig::for_dialect(Dialect::Cobol2014);
    iso_rel.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = solve_src(src, &iso_rel);
    let iso_std = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = solve_src(src, &iso_std);

    let mut gnu_complex = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_complex.complex_odo = OdoComplexity::ComplexAllowed;
    let _ignored = solve_src(src, &gnu_complex);
    gnu_complex.odo_slide = coblang_diag::OdoSlidePolicy::SlideVariablyLocated;
    let _ignored = solve_src(src, &gnu_complex);

    let mut mf_complex = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf_complex.complex_odo = OdoComplexity::ComplexAllowed;
    let _ignored = solve_src(src, &mf_complex);
}

/// Exercises `VALUE` domain/redefines/dialect branches, `ODOSLIDE` candidate filters, qualified `OCCURS KEY`s, and `PIC` constant expressions.
#[test]
fn value_odoslide_keys_and_pic_const_branches() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TVOKP.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-STR VALUE "TXT".
78 K-FRAC VALUE 1.5.
01 C-SNUM PIC S99.
   88 CN-NI VALUE -5.
   88 CN-ND VALUE -1.2.
01 C-PAD PIC XX.
   88 CP-SP VALUE "AB   ".
01 RB PIC XX.
01 RF REDEFINES RB.
   05 FILLER PIC XX VALUE "AB".
   05 RF-NM PIC XX VALUE "CD".
01 PLURAL-DEF PIC 99 VALUES ARE 12.
01 ALP-SP PIC AA VALUE SPACES.
01 ALP-ZR PIC AA VALUE ZEROS.
01 NAT-OVF PIC N(1) USAGE NATIONAL VALUE N"ABCD".
01 NED-STR PIC Z9.99 VALUE "12345678".
01 NED-NUM PIC Z9.99 VALUE 12.
01 N1 PIC 99.
01 G-SLIDE.
   05 S-ANC.
  10 S-RB PIC XX.
  10 S-RA REDEFINES S-RB PIC XX.
  10 S-ST PIC XX.
  10 S-IXT OCCURS 2 INDEXED BY IX-SL PIC X.
  10 N-FIXED PIC 99.
  10 S-ODO1 OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
  10 N-VAR PIC 99.
  10 S-ODO2 OCCURS 1 TO 2 DEPENDING ON N-FIXED PIC X.
  10 S-ODO3 OCCURS 1 TO 2 DEPENDING ON N-VAR PIC X.
01 G-KEYS.
   05 T-K1 OCCURS 2 ASCENDING KEY IS K-LEAF OF T-K1, K-LEAF OF NO-GRP, K-SUBT INDEXED BY IX-D IX-D.
  10 SUB-K.
     15 K-LEAF PIC X.
  10 K-SUBT OCCURS 2 PIC X.
   05 FILLER OCCURS 2 INDEXED BY IX-UQ.
  10 F1-C PIC X.
   05 FILLER OCCURS 2 INDEXED BY IX-UQ.
  10 F2-C PIC X.
01 P-EMPTY PIC X().
01 P-UNRES PIC X(NO-SUCH-K).
01 P-UPLUS PIC X(+3).
01 P-KSTR PIC X(K-STR).
01 P-KFRAC PIC X(K-FRAC).
LINKAGE SECTION.
01 LK-UNB.
   05 LU-CNT PIC 99.
   05 LU-TBL OCCURS 0 TO UNBOUNDED DEPENDING ON LU-CNT PIC 99 VALUES ARE 1 2.
PROCEDURE DIVISION.
STOP RUN.
"#;
    let mut c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23.odo_slide = coblang_diag::OdoSlidePolicy::SlideVariablyLocated;
    let _ignored = solve_src(src, &c23);

    let def_d = DialectConfig::for_dialect(Dialect::Default);
    let _ignored = solve_src(src, &def_d);
    let mf_d = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = solve_src(src, &mf_d);

    let mut ok_rv = DialectConfig::for_dialect(Dialect::Cobol2014);
    ok_rv.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let _ignored = solve_src(src, &ok_rv);
    let _ignored = ok_rv.feature_rules.insert(
        coblang_diag::FeatureRuleKey::RedefinesWithValue,
        FeatureDisposition::Ok,
    );
    let _ignored = solve_src(src, &ok_rv);

    let c85_std = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = solve_src(src, &c85_std);
    let mut c85_rel = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_rel.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = solve_src(src, &c85_rel);
}

/// Exercises synthetic AST invariants in `build_entry_hir_type`, `resolve_occurs_key_list`, and `eval_pic_const_expr`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_const_residency_empty_key_and_pic_expr_branches() {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let sp = SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::ZERO,
        coblang_common::ByteLength::new(1),
        coblang_common::ExpansionId::ROOT,
    );
    let mini = "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 SYN-CONST CONSTANT 5.\n";
    let const_entries = parse_data_for_test(mini, &dcfg, &mut interner, &mut sink).working_storage;

    let neg_txt = lsym(&mut interner, "-3");
    let neg_sym = lsym(&mut interner, "K-EMB-NEG");
    symtab.insert_symbol(
        scope,
        neg_sym,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                text: neg_txt,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let neg_dec_txt = lsym(&mut interner, "5");
    let neg_dec_sym = lsym(&mut interner, "K-EXP-NEG");
    symtab.insert_symbol(
        scope,
        neg_dec_sym,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                text: neg_dec_txt,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::Negative,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let mut ctx = SectionLayoutCtx {
        scope,
        section: HirStorageSection::WorkingStorage,
        file_qual: None,
        inherited_global: GlobalVisibility::Local,
        pic_ctx: PictureContext::default(),
        dialect: &dcfg,
        symtab: &mut symtab,
        interner: &mut interner,
        sink: &mut sink,
    };
    assert_eq!(eval_pic_const_expr("   ", &ctx), None);
    assert_eq!(eval_pic_const_expr("+4", &ctx), Some(4));
    assert_eq!(eval_pic_const_expr("K-EMB-NEG + 2 * 3", &ctx), Some(3));
    assert_eq!(eval_pic_const_expr("K-EXP-NEG", &ctx), Some(-5));

    for entry in &const_entries {
        let _ignored = build_entry_hir_type(entry, EntryKind::Elementary, None, None, &mut ctx);
    }
    let specs = vec![coblang_syntax::ast::OccursKeySpec {
        order: KeyOrder::Descending,
        keys: vec![Vec::new()],
    }];
    let table_keys = resolve_occurs_key_list(
        &[],
        DataItemId::new(0),
        &specs,
        &[],
        sp,
        ctx.interner,
        ctx.sink,
    );
    assert_eq!(table_keys, Vec::<HirTableKey>::new());
}

/// Exercises `SyncDialectRule` variants, `atom_to_hir_const`, and `SAME AS` subordinate/redefines cloning.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sync_atom_const_and_same_as_closure() {
    let _ignored = solve_src("", &DialectConfig::for_dialect(Dialect::Gnu));
    let b1 = HirType::BinaryInt {
        byte_width: 1,
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::BigEndian,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let f16 = HirType::FloatDecimal {
        width: coblang_hir::FloatDecimalWidth::Decimal128,
    };
    let nat = HirType::National {
        char_len: 2,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let nat_ed = HirType::NationalEdited {
        char_len: 2,
        edit_ops: Vec::new(),
    };
    let alp = HirType::Alphanumeric {
        byte_len: 2,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    assert_eq!(
        SyncDialectRule::Cobol2002.alignment_for_item(
            SyncAlignment::SyncLeft,
            Some(&UsageKind::CompX),
            &alp,
        ),
        1
    );
    for rule in [
        SyncDialectRule::MicroFocus,
        SyncDialectRule::IbmDefault,
        SyncDialectRule::Cobol2002,
    ] {
        let _ignored = rule.alignment_for_item(SyncAlignment::SyncLeft, None, &b1);
        let _ignored = rule.alignment_for_item(SyncAlignment::SyncLeft, None, &f16);
        assert_eq!(
            rule.alignment_for_item(SyncAlignment::SyncLeft, None, &nat),
            2
        );
        assert_eq!(
            rule.alignment_for_item(SyncAlignment::SyncLeft, None, &nat_ed),
            2
        );
        let _ignored = rule.alignment_for_item(SyncAlignment::SyncLeft, None, &alp);
    }

    let mut interner = SymbolInterner::new();
    let s1 = lsym(&mut interner, "10");
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    symtab.insert_symbol(
        sc,
        s1,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Bytes(vec![b'X'])),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let s_unres = lsym(&mut interner, "UNRES");
    for atom in [
        ValueAtom::String {
            bytes: vec![b'A'],
            prefix: coblang_syntax::StringPrefix::Plain,
        },
        ValueAtom::Integer(s1),
        ValueAtom::Decimal {
            digits: s1,
            scale: ScaleFactor::ZERO,
            sign: coblang_syntax::LiteralSign::Unsigned,
        },
        ValueAtom::Decimal {
            digits: s1,
            scale: ScaleFactor::ZERO,
            sign: coblang_syntax::LiteralSign::Positive,
        },
        ValueAtom::Decimal {
            digits: s1,
            scale: ScaleFactor::ZERO,
            sign: coblang_syntax::LiteralSign::Negative,
        },
        ValueAtom::Float(s1),
        ValueAtom::Figurative(FigurativeValue::Zero),
        ValueAtom::Figurative(FigurativeValue::Space),
        ValueAtom::Figurative(FigurativeValue::HighValue),
        ValueAtom::Figurative(FigurativeValue::LowValue),
        ValueAtom::Figurative(FigurativeValue::Quote),
        ValueAtom::Figurative(FigurativeValue::Null),
        ValueAtom::Figurative(FigurativeValue::All(vec![b'*'])),
        ValueAtom::Identifier(s1),
        ValueAtom::Identifier(s_unres),
    ] {
        let _ignored = atom_to_hir_const(&atom, sc, &symtab);
    }
}

/// Exercises `SAME AS` hierarchy cloning, `REDEFINES` `OCCURS`/`BASED`/`ANY LENGTH`, and `RENAMES` dialect rules.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn same_as_redefines_and_renames_closure() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TSAREC.
ENVIRONMENT DIVISION. INPUT-OUTPUT SECTION.
FILE-CONTROL. SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION. FILE SECTION.
FD F1.
01 F1-REC.
   05 F1-CHILD PIC XX.
   05 F1-SUB-REDEF REDEFINES F1-CHILD PIC XX.
   05 F1-SA SAME AS F1-REC.
01 F1-REDEF REDEFINES F1-REC PIC XX.
WORKING-STORAGE SECTION.
01 FILLER VALUE "IMP".
01 DUP-SIB PIC X.
01 DUP-SIB PIC X.
77 W-BASED-77 PIC X BASED.
01 G-NEST.
   05 GN-1.
  10 GN-1A.
     15 GN-LEAF PIC X.
   05 GN-2 PIC X.
01 G-OCC-DEEP.
   05 SUB-D OCCURS 2 SYNC.
  10 D-SUBGRP.
     15 D-LEAF PIC S9(4) COMP SYNC.
  10 D-AFTER PIC X.
  88 D-A88 VALUE 'X'.
   05 SUB-VAL-GRP OCCURS 2 VALUE "ABCD".
  10 SVG-CH PIC XX.
01 W-ORIG PIC XX.
01 W-BASED PIC XX BASED.
01 W-REDEF-ORIG REDEFINES W-ORIG PIC XX.
01 R-AFTER-PIC PIC XX REDEFINES W-ORIG.
01 R-MISSING REDEFINES NO-SUCH-ORIG PIC X.
01 G-MISM.
   05 MM-5 PIC XX.
   03 MM-3 REDEFINES MM-5 PIC XX.
01 G-OCC-REDEF.
   05 T-OCC OCCURS 2 PIC X.
   05 R-OCC REDEFINES T-OCC PIC XX.
01 C-A PIC X.
01 C-B REDEFINES C-A PIC X.
01 C-C REDEFINES C-B PIC X.
01 SA-SRC EXTERNAL.
   02 SA-LEAF PIC X(4).
   02 SA-RLEAF REDEFINES SA-LEAF PIC 9(4).
   02 FILLER.
  05 FILLER PIC X.
   02 SA-SUB.
  05 SA-DEEP PIC 9999.
01 SA-PRE88 SAME AS SA-LEAF.
   88 SA-OK88 VALUE 'ABCD'.
01 SA-PRE78 SAME AS SA-LEAF.
   78 SA-OK78 VALUE 2.
01 SA-BAD-SUB SAME AS SA-SRC.
   05 SA-ILL-1 PIC 9999.
   88 SA-ILL-88 VALUE 1.
   78 SA-ILL-78 VALUE 2.
   05 SA-ILL-2 PIC 9999.
01 SA-CLONE SAME AS SA-SUB.
01 SA-WRAP.
   05 FILLER SAME AS SA-SUB.
   05 SA-M1 PIC X.
   05 SA-M2 REDEFINES SA-M1 SAME AS SA-SRC.
   05 SA-M3 REDEFINES SA-M2 SAME AS SA-LEAF.
66 REN-01 RENAMES SA-CLONE.
LINKAGE SECTION.
01 LK-ANY PIC X ANY LENGTH.
01 LK-RANY REDEFINES LK-ANY PIC X.
PROCEDURE DIVISION. STOP RUN.
"#;
    let mut ignored_sync = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = ignored_sync.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SynchronizedClause,
        FeatureDisposition::Ignore,
    );
    let _ignored = ignored_sync.feature_rules.insert(
        coblang_diag::FeatureRuleKey::RenamesUncommonLevels,
        FeatureDisposition::Warning,
    );
    let (_, msgs_w) = solve_src(src, &ignored_sync);
    assert!(msgs_w.iter().any(|m| m.contains("OCCURS")));
    assert!(msgs_w.iter().any(|m| m.contains("RENAMES")));

    let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Cobol2014));
    let mut ok_ren = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = ok_ren.feature_rules.insert(
        coblang_diag::FeatureRuleKey::RenamesUncommonLevels,
        FeatureDisposition::Ok,
    );
    let _ignored = ok_ren.feature_rules.insert(
        coblang_diag::FeatureRuleKey::FreeRedefinesPosition,
        FeatureDisposition::Ok,
    );
    let (_, msgs_mf) = solve_src(src, &ok_ren);
    assert!(msgs_mf.iter().any(|m| m.contains("SAME AS")));
}

/// Exercises `OCCURS`, `ODO`, `CRT STATUS`, `BASED`/`EXTERNAL` levels, and `INDEXED BY` warnings.
#[test]
fn occurs_odo_crt_status_and_section_edges() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TOCCSEC.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
CRT STATUS IS CRT-OK4.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F85 ASSIGN TO 'f85.dat'.
DATA DIVISION.
FILE SECTION.
FD F85.
01 F85-REC PIC XX VALUE "AB".
WORKING-STORAGE SECTION.
01 CRT-OK4 PIC 9(4) IS SPECIAL-NAMES CRT STATUS.
01 DUP-PIC PIC X PIC X.
01 GRP-WITH-PIC PIC X.
   05 GWP-C PIC X.
01 EXP-SIGN PIC S99 SIGN IS LEADING SEPARATE.
01 G-BE-ERR.
   05 SUB-BASED PIC X BASED.
   05 SUB-EXT PIC X EXTERNAL.
01 FILLER EXTERNAL PIC X.
01 EXT-AL PIC X EXTERNAL AS "EXT_ALIAS_1".
01 N1 PIC 99.
01 RB-ODO PIC X(4).
01 RE-ODO REDEFINES RB-ODO OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
01 G-VODO.
   05 V-ODO.
  10 V-SUB OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
   05 V-R REDEFINES V-ODO PIC XX.
01 G-SR.
   05 SR-A PIC X(4).
   05 SR-SM REDEFINES SR-A.
  10 SRSM-C PIC X.
   05 SR-LG REDEFINES SR-A.
  10 SRLG-C PIC X(6).
01 IBM-ARR OCCURS 2 PIC S9(9) COMP.
01 IBM-PR REDEFINES IBM-ARR USAGE POINTER.
01 IBM-X4 PIC X(4).
01 IBM-PX REDEFINES IBM-X4 USAGE POINTER.
01 G-OCC0.
   05 T-ZERO OCCURS 0 PIC X.
   05 T-IO OCCURS 2 INDEXED BY IX-ORD ASCENDING KEY IS IO-K.
  10 IO-K PIC X.
   05 TV-UNDEF PIC 99 OCCURS 2 VALUES ARE NO-C1 NO-C2.
   05 N-TBL OCCURS 2 PIC 99.
   05 D-TBL OCCURS 1 TO 2 DEPENDING ON N-TBL PIC X.
   05 D-UNRES OCCURS 1 TO 2 DEPENDING ON NO-ODO-SYM PIC X.
01 PRE-IX PIC X.
01 G-IXW.
   05 T-IXW OCCURS 2 INDEXED BY PRE-IX PIC X.
LINKAGE SECTION.
01 LK-U.
   05 LKU-N PIC 99.
   05 LKU-E OCCURS 0 TO UNBOUNDED DEPENDING ON LKU-N INDEXED BY IX-UE PIC X.
   05 LKU-G OCCURS 0 TO UNBOUNDED DEPENDING ON LKU-N INDEXED BY IX-UG.
  10 LKUG-C PIC X.
PROCEDURE DIVISION.
STOP RUN.
"#;
    let mut gnu_rel = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_rel.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = solve_src(src, &gnu_rel);
    let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Ibm));
    let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Cobol85));
    let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Default));
}

/// Exercises `VALUE` domain/fit/range checks, binary widths, and level-`77` follower transitions.
#[test]
fn value_domains_binary_widths_and_77_followers() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TVALFIT.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-STR-OK VALUE "AB".
78 K-NUM-OK VALUE 12.
01 BWZ-VAL PIC 99 BLANK WHEN ZERO VALUE 12.
01 NAT-NUM PIC N(2) USAGE NATIONAL VALUE 12.
01 NAT-STR PIC N(2) USAGE NATIONAL VALUE "AB".
01 NAT-FIG PIC N(2) USAGE NATIONAL VALUE SPACES.
01 NED-FIG PIC Z9.99 VALUE ZERO.
01 NED-FIT PIC Z9.99 VALUE " 1.23".
01 EL-THRU PIC 99 VALUE 1 THRU 5.
01 EL-MULTI PIC 99 VALUES ARE 1 2.
01 ID-VAL PIC XX VALUE K-STR-OK.
01 PTR-VAL USAGE POINTER VALUE NULL.
01 NUM-STR PIC 99 VALUE "AB".
01 NUM-SP PIC 99 VALUE SPACES.
01 NUM-ZR PIC 99 VALUE ZERO.
01 UNSIGN-I PIC 99 VALUE +5.
01 UNSIGN-D PIC 99V9 VALUE +1.2.
01 UNSIGN-P3 PIC 99 COMP-3 VALUE +5.
01 FLOAT-V USAGE COMP-1 VALUE +1.5.
01 NUM-ID PIC 99 VALUE K-NUM-OK.
01 ALP-OK PIC AA VALUE "AB".
01 ALP-BAD PIC AA VALUE "A1".
01 B-TRUNC PIC 9(4) COMP VALUE 10.
01 B-W3 PIC 9(6) COMP-5 VALUE 10.
01 B-W4 PIC 9(9) COMP-5 VALUE 10.
01 B-W6 PIC 9(12) COMP-5 VALUE 10.
01 B-W8 PIC 9(18) COMP-5 VALUE 10.
01 B-W16 PIC 9(30) COMP-5 VALUE 10.
01 C88-HOST PIC XX.
   88 C88-STR-BAD VALUE "Z" THRU "A".
   88 C88-STR-OK VALUE "A" THRU "Z".
   88 C88-UNRES VALUE NO-C88-ID.
01 C88-NHOST PIC 99.
   88 C88-INT-BAD VALUE 9 THRU 2.
   88 C88-INT-OK VALUE 2 THRU 9.
01 FILLER PIC X.
   88 C88-ON-FILLER VALUE "X".
01 SAME-GRP.
   05 SAME-GRP PIC X.
  88 C88-SAME-P VALUE "X".
77 IND-BEFORE-88 PIC X.
   88 IND-88 VALUE "A".
77 IND-BEFORE-77 PIC X.
77 IND-BEFORE-66 PIC X.
66 REN-UNDEF RENAMES NO-SUCH-REN.
77 IND-LAST PIC X.
PROCEDURE DIVISION.
STOP RUN.
"#;
    let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
    gnu.binary_size = BinarySizePolicy::OneToEight;
    let _ignored = solve_src(src, &gnu);
}
