//! Unit test slice `part3` for `layout`.

use super::*;

/// Exercises synthetic AST error guards on `88` conditions and `VALIDATE` role entries.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_88_and_validate_guards() {
    let mut interner = SymbolInterner::new();
    let sp = SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::ZERO,
        coblang_common::ByteLength::new(1),
        coblang_common::ExpansionId::ROOT,
    );
    let pic_99 = lsym(&mut interner, "99");
    let s_a = lsym(&mut interner, "SYN-A");
    let s_b = lsym(&mut interner, "SYN-B");
    let bad_int = lsym(&mut interner, "1A");
    let occ_min = OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(2),
        depending_on: Some(Vec::new()),
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    };
    let val_1 = ValueClause {
        values: vec![coblang_syntax::ast::ValueRange {
            low: ValueAtom::Integer(bad_int),
            high: Some(ValueAtom::Integer(bad_int)),
            span: sp,
        }],
        false_value: None,
        span: sp,
    };

    let mut e88_orphan = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
    e88_orphan.picture = Some((pic_99, sp));
    let mut e88_u = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
    e88_u.usage = Some(UsageKind::Display);
    let mut e88_o = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
    e88_o.occurs = Some(occ_min.clone());
    let mut e88_r = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
    e88_r.redefines = Some(s_a);

    let mut host = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_b), sp);
    host.picture = Some((pic_99, sp));
    host.occurs = Some(occ_min);
    host.value = Some(ValueClause {
        values: vec![coblang_syntax::ast::ValueRange {
            low: ValueAtom::Integer(bad_int),
            high: None,
            span: sp,
        }],
        false_value: None,
        span: sp,
    });
    host.flags.validation = Some(Box::new(coblang_syntax::ast::DataValidationSpec::default()));

    let e88_filler_err = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Filler, sp);
    let e88_no_val = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
    let mut e88_valid = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Filler, sp);
    e88_valid.value = Some(val_1.clone());
    e88_valid.flags.validation = Some(Box::new(coblang_syntax::ast::DataValidationSpec {
        cond88_role: Some(coblang_syntax::ast::Validate88Role::Valid),
        ..coblang_syntax::ast::DataValidationSpec::default()
    }));
    let mut e88_invalid = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Filler, sp);
    e88_invalid.value = Some(val_1);
    e88_invalid.flags.validation = Some(Box::new(coblang_syntax::ast::DataValidationSpec {
        cond88_role: Some(coblang_syntax::ast::Validate88Role::Invalid),
        ..coblang_syntax::ast::DataValidationSpec::default()
    }));

    let data = DataDivision {
        working_storage: vec![
            e88_orphan,
            e88_u,
            e88_o,
            e88_r,
            host,
            e88_filler_err,
            e88_no_val,
            e88_valid,
            e88_invalid,
        ],
        ..DataDivision::default()
    };
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = solve_data_division(
        &data,
        scope,
        PictureContext::default(),
        &gnu,
        &mut symtab,
        &mut interner,
        &mut sink,
    );
    assert!(sink.has_errors());
}

/// Exercises synthetic AST error guards on `66 RENAMES`, `78` constants, and empty `SAME AS` paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_renames_and_78_guards() {
    let mut interner = SymbolInterner::new();
    let sp = SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::ZERO,
        coblang_common::ByteLength::new(1),
        coblang_common::ExpansionId::ROOT,
    );
    let pic_x = lsym(&mut interner, "X");
    let s_a = lsym(&mut interner, "SYN-A");
    let bad_int = lsym(&mut interner, "NOT_AN_INT");
    let occ_min = OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(2),
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    };

    let mut e78_p = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Filler, sp);
    e78_p.picture = Some((pic_x, sp));
    let mut e78_o = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
    e78_o.occurs = Some(occ_min.clone());
    let mut e78_r = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
    e78_r.redefines = Some(s_a);
    let mut e78_empty_v = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
    e78_empty_v.value = Some(ValueClause {
        values: Vec::new(),
        false_value: None,
        span: sp,
    });
    let mut e78_unres = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
    e78_unres.value = Some(ValueClause {
        values: vec![coblang_syntax::ast::ValueRange {
            low: ValueAtom::Identifier(bad_int),
            high: None,
            span: sp,
        }],
        false_value: None,
        span: sp,
    });

    let mut e66_p = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Filler, sp);
    e66_p.picture = Some((pic_x, sp));
    let mut e66_u = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(s_a), sp);
    e66_u.usage = Some(UsageKind::Display);
    let mut e66_o = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(s_a), sp);
    e66_o.occurs = Some(occ_min);
    let mut e66_v = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(s_a), sp);
    e66_v.value = Some(ValueClause {
        values: Vec::new(),
        false_value: None,
        span: sp,
    });

    let mut same_empty = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_a), sp);
    same_empty.flags.type_role = coblang_syntax::ast::TypeRole::SameAs(Vec::new());

    let data = DataDivision {
        working_storage: vec![
            e78_p,
            e78_o,
            e78_r,
            e78_empty_v,
            e78_unres,
            e66_p,
            e66_u,
            e66_o,
            e66_v,
            same_empty,
        ],
        ..DataDivision::default()
    };
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = solve_data_division(
        &data,
        scope,
        PictureContext::default(),
        &gnu,
        &mut symtab,
        &mut interner,
        &mut sink,
    );
    assert!(sink.has_errors());
}

/// Exercises `ibmcomp`, `TYPEDEF`, `LIKE`, `PICTURE L`, group `USAGE`, `ANY LENGTH`/`NUMERIC`,
/// preloaded `88` `RENAMES`, `78`/`01 CONSTANT` expressions, and `INDEXED BY` edge branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn typedef_like_pic_l_group_usage_and_const_expr_closure() {
    let sp = SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::new(2),
        coblang_common::ByteLength::new(2),
        coblang_common::ExpansionId::ROOT,
    );
    let mut ibm_c = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = ibm_c.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Ibmcomp,
        FeatureDisposition::Ok,
    );
    assert_eq!(
        SyncDialectRule::from_dialect_config(&ibm_c),
        SyncDialectRule::IbmDefault
    );

    let cob23_td = r"IDENTIFICATION DIVISION.
PROGRAM-ID. TD-U.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 TD-ELEM IS TYPEDEF PIC X(2).
01 TD-INNER IS TYPEDEF.
   05 IN-SYNC PIC S9(4) COMP SYNCHRONIZED.
01 TD-OUTER IS TYPEDEF.
   05 OUT-GRP.
  10 OUT-LEAF PIC X.
   05 OUT-CH TYPE TD-INNER.
01 TD-ALIAS IS TYPEDEF TYPE TD-INNER.
   05 ALIAS-EXTRA PIC X.
01 TD-SELF IS TYPEDEF.
   05 SELF-1 TYPE TD-SELF.
   05 SELF-2 IS TYPEDEF TYPE TD-SELF.
   05 SELF-OK TYPE TD-ELEM.
01 USE-OUTER TYPE TD-OUTER.
77 USE-77-OK TYPE TD-ELEM.
77 USE-77-BAD TYPE TD-INNER.
01 USE-EXT TYPE TD-ELEM IS EXTERNAL IS GLOBAL BASED.
01 DEEP-HOST.
   48 DEEP-INST TYPE TD-INNER.
01 OCC-SYNC-HOST.
   05 ARR-TD TYPE TD-INNER OCCURS 2.
   10 AFTER-ARR PIC X.
01 USE-SELF TYPE TD-SELF.
LOCAL-STORAGE SECTION.
01 LS-TBL.
   05 LS-EL PIC X OCCURS 2 INDEXED BY LS-IDX.
";
    let _ignored = solve_src(cob23_td, &DialectConfig::for_dialect(Dialect::Cobol2023));

    exercise_unit_typedef_and_like_edges(sp);
    exercise_unit_pic_l_and_group_usages(sp);
    exercise_unit_const_exprs_and_preload_edges(sp);
}

/// Exercises `COBOL-60` `SIZE` items, `STRONG` `TYPEDEF` `REDEFINES`, empty `66 RENAMES`, and `CONSTANT SECTION` `RENAMES`.
///
/// # Panics
///
/// Panics if any layout assertion fails.
#[test]
fn unit_c60_strong_redefines_and_constant_section_renames() {
    let d60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let (c60_out, _) = solve_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. C60T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C60-A SIZE IS 4 DIGITS.\n",
        &d60,
    );
    assert_ne!(c60_out.items.len(), 0);

    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (_, strong_msgs) = solve_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. STRT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T-STR IS TYPEDEF STRONG PIC 9(4).\n01 GRP-S.\n   02 CHILD-S TYPE T-STR.\n01 BAD-R REDEFINES GRP-S PIC X(4).\n",
        &d2023,
    );
    assert!(strong_msgs.iter().any(|m| m.contains("STRONG")));

    let sp = SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::ZERO,
        coblang_common::ByteLength::ZERO,
        coblang_common::ExpansionId::ROOT,
    );
    let mut int = SymbolInterner::new();
    let dd = build_constant_section_renames_fixture(&mut int, sp);
    let mut st = SymbolTable::default();
    let sc = st.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let solved = solve_data_division(
        &dd,
        sc,
        PictureContext::default(),
        &d2023,
        &mut st,
        &mut int,
        &mut sink,
    );
    assert!(solved.is_ok());
}
