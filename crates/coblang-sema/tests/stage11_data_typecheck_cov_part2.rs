//! Exhaustive function, line, and branch coverage suite for `coblang_sema::layout`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, LevelNumber, Result,
    ScaleFactor, ScopeId, SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{
    BinarySizePolicy, DiagnosticSink, DialectConfig, FeatureDisposition, RelaxedSyntaxMode,
    SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{HirDataItem, HirStorageSection, HirType, JustifiedSpec, ResolvedHirModule};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::layout::{
    DataLayoutEnv, SolvedDataLayout, SyncDialectRule, solve_data_division,
    solve_data_division_with_preload, validate_any_numeric_picture,
};
use coblang_sema::{
    PictureContext, ResolvedSymbol, SymbolCandidate, SymbolTable, lower_compilation_group,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, DataClauseCounts, DataDivision, DataEntry, DataEntryName, ExternalLinkage,
    FdOrSd, FdSdEntry, FdSyntaxMeta, FigurativeValue, GlobalVisibility, JustificationMode,
    LengthVariability, OccursClause, OccursSyntaxMeta, OccursUpperBound, RenamesRange,
    ResidencyKind, SpecialNamesDataRole, StorageLinkageFlags, SyncAlignment, TypeInstanceSyntax,
    TypeRole, UsageKind, ValueAtom, ValueClause, ValueRange,
};
use coblang_syntax::{LiteralSign, StringPrefix, parse_preprocessed_unit};

/// Returns a synthetic [`SourceSpan`] for layout unit tests.
const fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(4),
        ByteLength::new(4),
        ExpansionId::ROOT,
    )
}

/// Constructs a baseline [`DataEntry`] with `level` and `name`.
///
/// # Arguments
///
/// * `level` - Validated COBOL [`LevelNumber`].
/// * `name` - Named symbol or `FILLER`.
fn entry(level: LevelNumber, name: DataEntryName) -> DataEntry {
    DataEntry {
        level,
        name,
        redefines: None,
        renames: None,
        picture: None,
        usage: None,
        sign: None,
        occurs: None,
        sync: SyncAlignment::Unsynchronized,
        justified: JustificationMode::StandardLeft,
        blank_when_zero: BlankWhenZeroMode::Normal,
        value: None,
        flags: StorageLinkageFlags::default(),
        clause_counts: DataClauseCounts::default(),
        span: sp(),
    }
}

/// Wraps a slice of [`ValueAtom`]s into a [`ValueClause`].
///
/// # Arguments
///
/// * `atoms` - Ordered [`ValueAtom`] list.
fn val_atoms(atoms: Vec<ValueAtom>) -> ValueClause {
    ValueClause {
        values: atoms
            .into_iter()
            .map(|low| ValueRange {
                low,
                high: None,
                span: sp(),
            })
            .collect(),
        false_value: None,
        span: sp(),
    }
}

/// Compiles clean-room free-format COBOL `src` under `dcfg` with `-Wall` enabled.
///
/// # Arguments
///
/// * `src` - Clean-room COBOL source text.
/// * `dcfg` - Dialect configuration.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails fatally.
fn compile_cobol_cfg(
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
    let unit =
        preprocess_source_file("lcov.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, dcfg, &mut interner, &mut sink).ok();
    Ok((hir, sink))
}

/// Solves a [`DataDivision`] under `dcfg` and `pic_ctx` with `-Wall` diagnostics enabled.
///
/// # Arguments
///
/// * `data` - Synthetic [`DataDivision`].
/// * `dcfg` - Active [`DialectConfig`].
/// * `pic_ctx` - Active [`PictureContext`].
/// * `symtab` - Mutable [`SymbolTable`].
/// * `scope` - Target [`ScopeId`].
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if special-register interning fails.
fn solve_div(
    data: &DataDivision,
    dcfg: &DialectConfig,
    pic_ctx: PictureContext,
    symtab: &mut SymbolTable,
    scope: ScopeId,
    interner: &mut SymbolInterner,
) -> Result<(SolvedDataLayout, DiagnosticSink)> {
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 500);
    let solved = solve_data_division(data, scope, pic_ctx, dcfg, symtab, interner, &mut sink)?;
    Ok((solved, sink))
}

/// Covers `SyncDialectRule::from_dialect_config` all dialect/feature arms, `TYPEDEF` nested/self-referencing/77/level-48/alias/clause-errors,
/// `SAME AS` dispatch, and `OCCURS` group sync alignment.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn layout_ibmcomp_and_typedef_expansion_branches() -> Result<()> {
    exercise_sync_dialect_rule_matrix();

    let cob2023_td = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. TD-2023.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 TD-ELEM IS TYPEDEF PIC X(2).
01 TD-COND-T IS TYPEDEF PIC X.
   88 TD-C88 VALUE "A".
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
01 USE-COND TYPE TD-COND-T.
77 USE-77-OK TYPE TD-ELEM.
77 USE-77-BAD TYPE TD-INNER.
01 OTHER-BASE PIC X(2).
01 USE-REDEF-VAL TYPE TD-ELEM REDEFINES OTHER-BASE VALUE "AB".
01 USE-EXT TYPE TD-ELEM IS EXTERNAL IS GLOBAL BASED.
01 SA-01 SAME AS OTHER-BASE.
77 SA-77 SAME AS OTHER-BASE.
01 SA-HOST.
   05 SA-05 SAME AS OTHER-BASE.
01 SA-BAD SAME AS NO-SUCH-SA.
01 DEEP-HOST.
   48 DEEP-INST TYPE TD-INNER.
01 OCC-SYNC-HOST.
   05 ARR-TD TYPE TD-INNER OCCURS 2.
   10 AFTER-ARR PIC X.
01 OCC-NEST-SYNC.
   05 ONS-ARR OCCURS 2.
      88 ONS-88 VALUE "A".
      10 ONS-SUB.
         15 ONS-LEAF PIC X.
      10 ONS-SIB PIC S9(4) COMP SYNCHRONIZED.
01 USE-SELF TYPE TD-SELF.
LOCAL-STORAGE SECTION.
01 LS-TBL.
   05 LS-EL PIC X OCCURS 2 INDEXED BY LS-IDX.
PROCEDURE DIVISION.
    STOP RUN.
"#;
    let _ignored = compile_cobol_cfg(cob2023_td, &DialectConfig::for_dialect(Dialect::Cobol2023))?;
    let mut ign_sync = DialectConfig::for_dialect(Dialect::Cobol2023);
    ign_sync.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SynchronizedClause,
        FeatureDisposition::Ignore,
    );
    let _ignored = compile_cobol_cfg(cob2023_td, &ign_sync)?;

    exercise_typedef_dialect_and_error_edges()?;
    Ok(())
}

/// Exercises every branch of [`SyncDialectRule::from_dialect_config`].
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_sync_dialect_rule_matrix() {
    let mut d_ign = DialectConfig::for_dialect(Dialect::Gnu);
    d_ign.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SynchronizedClause,
        FeatureDisposition::Ignore,
    );
    assert_eq!(
        SyncDialectRule::from_dialect_config(&d_ign),
        SyncDialectRule::Ignored
    );

    let mut d_ibmcomp = DialectConfig::for_dialect(Dialect::Gnu);
    d_ibmcomp.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Ibmcomp,
        FeatureDisposition::Ok,
    );
    assert_eq!(
        SyncDialectRule::from_dialect_config(&d_ibmcomp),
        SyncDialectRule::IbmDefault
    );

    let mut d_ibmsync_ok = DialectConfig::for_dialect(Dialect::Gnu);
    d_ibmsync_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::IbmSync,
        FeatureDisposition::Ok,
    );
    assert_eq!(
        SyncDialectRule::from_dialect_config(&d_ibmsync_ok),
        SyncDialectRule::IbmDefault
    );

    let mut d_ibmsync_err = DialectConfig::for_dialect(Dialect::Ibm);
    d_ibmsync_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::IbmSync,
        FeatureDisposition::Error,
    );
    assert_eq!(
        SyncDialectRule::from_dialect_config(&d_ibmsync_err),
        SyncDialectRule::MicroFocus
    );

    let mut d_mf_18 = DialectConfig::for_dialect(Dialect::MicroFocus);
    d_mf_18.binary_size = BinarySizePolicy::OneToEight;
    assert_eq!(
        SyncDialectRule::from_dialect_config(&d_mf_18),
        SyncDialectRule::MicroFocus
    );

    let mut d_mf_248 = DialectConfig::for_dialect(Dialect::MicroFocus);
    d_mf_248.binary_size = BinarySizePolicy::TwoFourEight;
    assert_eq!(
        SyncDialectRule::from_dialect_config(&d_mf_248),
        SyncDialectRule::IbmDefault
    );

    assert_eq!(
        SyncDialectRule::from_dialect_config(&DialectConfig::for_dialect(Dialect::Gnu)),
        SyncDialectRule::Cobol2002
    );
}

/// Exercises `TYPEDEF` and `TYPE`/`USAGE` dialect conformance and synthetic error combinations.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or layout solving fails.
fn exercise_typedef_dialect_and_error_edges() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_td = interner.intern("TD-BASE")?;
    let s_td_bad_alias = interner.intern("TD-BAD-ALIAS")?;
    let s_undef = interner.intern("NO-SUCH-TD")?;
    let s_i1 = interner.intern("INST-1")?;
    let s_i2 = interner.intern("INST-2")?;
    let s_i3 = interner.intern("INST-3")?;
    let s_x = interner.intern("X")?;

    let mut td_77 = entry(LevelNumber::Independent77, DataEntryName::Named(s_td));
    td_77.flags.type_role = TypeRole::Typedef {
        base: None,
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };
    td_77.picture = Some((s_x, sp()));
    let sub_after_77_td = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);

    let mut td_lvl5 = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    td_lvl5.flags.type_role = TypeRole::Typedef {
        base: None,
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };
    td_lvl5.picture = Some((s_x, sp()));

    let mut td_bad_alias = entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(s_td_bad_alias),
    );
    td_bad_alias.flags.type_role = TypeRole::Typedef {
        base: Some((s_undef, TypeInstanceSyntax::UsageKeyword)),
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };

    let mut u_inst = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_i1));
    u_inst.flags.type_role = TypeRole::TypeInstance {
        type_sym: s_td,
        syntax: TypeInstanceSyntax::UsageKeyword,
    };
    u_inst.picture = Some((s_x, sp()));
    let bad_sub = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);

    let mut t_inst = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_i2));
    t_inst.flags.type_role = TypeRole::TypeInstance {
        type_sym: s_td,
        syntax: TypeInstanceSyntax::TypeKeyword,
    };
    t_inst.usage = Some(UsageKind::Display);

    let mut top_48_grp_td = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_i3));
    top_48_grp_td.flags.type_role = TypeRole::Typedef {
        base: None,
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };
    let mut grp_ch = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    grp_ch.picture = Some((s_x, sp()));
    let mut top_48_inst = entry(LevelNumber::Hierarchy(48), DataEntryName::Filler);
    top_48_inst.flags.type_role = TypeRole::TypeInstance {
        type_sym: s_i3,
        syntax: TypeInstanceSyntax::UsageKeyword,
    };

    let data = DataDivision {
        working_storage: vec![
            td_77,
            sub_after_77_td,
            td_lvl5,
            td_bad_alias,
            u_inst,
            bad_sub,
            t_inst,
            top_48_grp_td,
            grp_ch,
            top_48_inst,
        ],
        ..DataDivision::default()
    };

    for (base_d, mode) in [
        (Dialect::Cobol85, RelaxedSyntaxMode::Strict),
        (Dialect::Cobol85, RelaxedSyntaxMode::Relaxed),
        (Dialect::Cobol2023, RelaxedSyntaxMode::Relaxed),
    ] {
        let mut dcfg = DialectConfig::for_dialect(base_d);
        dcfg.relaxed_syntax = mode;
        let mut symtab = SymbolTable::default();
        let sc = symtab.create_scope(None);
        let _ignored = solve_div(
            &data,
            &dcfg,
            PictureContext::default(),
            &mut symtab,
            sc,
            &mut interner,
        )?;
    }
    Ok(())
}

/// Constructs a `TypeRole::Like` [`DataEntry`].
///
/// # Arguments
///
/// * `lvl` - Validated COBOL [`LevelNumber`].
/// * `nm` - Entry name or `FILLER`.
/// * `path` - Target identifier path.
/// * `delta` - Signed size/digit delta.
fn mk_like_entry(
    lvl: LevelNumber,
    nm: DataEntryName,
    path: Vec<SymbolId>,
    delta: i32,
) -> DataEntry {
    let mut e = entry(lvl, nm);
    e.flags.type_role = TypeRole::Like {
        path,
        length_delta: delta,
    };
    e
}

/// Builds working-storage entries exercising `TypeRole::Like` across levels `01`, `77`, `05`, and `REDEFINES`.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn build_like_ws_entries(interner: &mut SymbolInterner) -> Result<(Vec<DataEntry>, SymbolId)> {
    let s_grp = interner.intern("BASE-GRP")?;
    let s_alpha = interner.intern("BASE-X")?;
    let s_alphab = interner.intern("BASE-A")?;
    let s_zoned = interner.intern("BASE-9")?;
    let s_ptr = interner.intern("BASE-P")?;
    let s_c88 = interner.intern("COND-88")?;
    let pic_chr4 = interner.intern("X(4)")?;
    let pic_let3 = interner.intern("A(3)")?;
    let pic_sdig4 = interner.intern("S9(4)")?;

    let mut base_grp = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_grp));
    base_grp.flags.global = GlobalVisibility::Global;
    let mut ch_x = entry(LevelNumber::Hierarchy(5), DataEntryName::Named(s_alpha));
    ch_x.picture = Some((pic_chr4, sp()));
    let mut ch_88 = entry(LevelNumber::Condition88, DataEntryName::Named(s_c88));
    ch_88.value = Some(val_atoms(vec![ValueAtom::Figurative(
        FigurativeValue::Space,
    )]));
    let mut ch_a = entry(LevelNumber::Hierarchy(5), DataEntryName::Named(s_alphab));
    ch_a.picture = Some((pic_let3, sp()));
    let mut ch_9 = entry(LevelNumber::Hierarchy(5), DataEntryName::Named(s_zoned));
    ch_9.picture = Some((pic_sdig4, sp()));
    let mut ch_p = entry(LevelNumber::Hierarchy(5), DataEntryName::Named(s_ptr));
    ch_p.usage = Some(UsageKind::Pointer);

    let host_01 = entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(interner.intern("LIKE-HOST")?),
    );
    let sub_05_grp = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    let mut sub_10_leaf = entry(
        LevelNumber::Hierarchy(10),
        DataEntryName::Named(interner.intern("LEAF-BASE")?),
    );
    sub_10_leaf.picture = Some((pic_chr4, sp()));

    let s_l5_base = interner.intern("L5-BASE")?;
    let mut l5_base = mk_like_entry(
        LevelNumber::Hierarchy(5),
        DataEntryName::Named(s_l5_base),
        vec![s_alphab],
        1,
    );
    l5_base.flags.global = GlobalVisibility::Global;
    let mut l5_redef_small = mk_like_entry(
        LevelNumber::Hierarchy(5),
        DataEntryName::Filler,
        vec![s_alphab],
        -1,
    );
    l5_redef_small.redefines = Some(s_l5_base);
    let mut l5_redef_large = mk_like_entry(
        LevelNumber::Hierarchy(5),
        DataEntryName::Filler,
        vec![s_zoned],
        4,
    );
    l5_redef_large.redefines = Some(s_l5_base);

    let ws = vec![
        base_grp,
        ch_x,
        ch_88,
        ch_a,
        ch_9,
        ch_p,
        mk_like_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(interner.intern("L-01")?),
            vec![s_grp],
            2,
        ),
        mk_like_entry(
            LevelNumber::Independent77,
            DataEntryName::Named(interner.intern("L-77")?),
            vec![s_alpha],
            -1,
        ),
        mk_like_entry(
            LevelNumber::Independent77,
            DataEntryName::Filler,
            Vec::new(),
            0,
        ),
        mk_like_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Filler,
            vec![s_c88],
            0,
        ),
        host_01,
        sub_05_grp,
        sub_10_leaf,
        l5_base,
        l5_redef_small,
        l5_redef_large,
        mk_like_entry(
            LevelNumber::Hierarchy(5),
            DataEntryName::Filler,
            vec![s_ptr],
            0,
        ),
    ];
    Ok((ws, s_alpha))
}

/// Covers `TypeRole::Like` (`handle_like_entry` and `adjust_like_hir_type`) across levels `01`, `77`, and `05`,
/// target categories (`Group`, `Alphanumeric`, `Alphabetic`, `ZonedDecimal`, `Pointer`), `GLOBAL`, and `REDEFINES`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn layout_like_clause_all_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_fd = interner.intern("FD-GLB")?;
    let s_fd_base = interner.intern("FD-BASE")?;
    let p_x4 = interner.intern("X(4)")?;
    let (working_storage, _s_alpha) = build_like_ws_entries(&mut interner)?;
    let mut fd_base = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_fd_base));
    fd_base.picture = Some((p_x4, sp()));
    let fd_rec = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
    let fd_like = mk_like_entry(
        LevelNumber::Hierarchy(5),
        DataEntryName::Filler,
        vec![s_fd_base],
        0,
    );

    let mut data = DataDivision {
        working_storage,
        ..DataDivision::default()
    };
    data.file_section.push(FdSdEntry {
        kind: FdOrSd::Fd,
        file_name: s_fd,
        external: ExternalLinkage::Internal,
        global: GlobalVisibility::Global,
        record_size: None,
        linage: None,
        reports: Vec::new(),
        report_spans: Vec::new(),
        label_records_span: None,
        data_records_span: None,
        record_clause_span: None,
        after_fd_span: sp(),
        code_set: None,
        syntax_meta: FdSyntaxMeta::default(),
        records: vec![fd_base, fd_rec, fd_like],
        span: sp(),
    });

    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.larger_redefines = FeatureDisposition::Ok;
    let (solved, _) = solve_div(
        &data,
        &dcfg,
        PictureContext::default(),
        &mut symtab,
        sc,
        &mut interner,
    )?;
    assert!(solved.items.len() >= 5);
    Ok(())
}

/// Builds working-storage entries exercising `PICTURE L` clause combinations and `DEPENDING ON` target paths.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn build_pic_l_ws_entries(interner: &mut SymbolInterner) -> Result<Vec<DataEntry>> {
    let s_num = interner.intern("LEN-NUM")?;
    let s_txt = interner.intern("LEN-TXT")?;
    let s_undef = interner.intern("NO-LEN")?;
    let pic_dig4 = interner.intern("9(4)")?;
    let pic_chr4 = interner.intern("X(4)")?;
    let pic_var_x = interner.intern("lx(4)")?;
    let pic_dup_l = interner.intern("LLX")?;
    let pic_trail_l = interner.intern("X(4)L")?;
    let pic_var_9 = interner.intern("L9(2)")?;
    let pic_paren_l = interner.intern("x(l)")?;

    let mut n_item = entry(LevelNumber::Independent77, DataEntryName::Named(s_num));
    n_item.picture = Some((pic_dig4, sp()));
    let mut t_item = entry(LevelNumber::Independent77, DataEntryName::Named(s_txt));
    t_item.picture = Some((pic_chr4, sp()));

    let mut dep_no_l = entry(LevelNumber::Independent77, DataEntryName::Filler);
    dep_no_l.picture = Some((pic_paren_l, sp()));
    dep_no_l.flags.pic_depending_on = Some((vec![s_num], sp()));

    let mut dep_with_occ = entry(LevelNumber::Independent77, DataEntryName::Filler);
    dep_with_occ.picture = Some((pic_chr4, sp()));
    dep_with_occ.flags.pic_depending_on = Some((vec![s_num], sp()));
    dep_with_occ.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(2),
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: OccursSyntaxMeta::default(),
        span: sp(),
    });

    let mut l_no_dep_named = entry(
        LevelNumber::Independent77,
        DataEntryName::Named(interner.intern("BAD-L")?),
    );
    l_no_dep_named.picture = Some((pic_var_x, sp()));
    l_no_dep_named.value = Some(val_atoms(vec![ValueAtom::Figurative(
        FigurativeValue::Space,
    )]));
    l_no_dep_named.blank_when_zero = BlankWhenZeroMode::BlankWhenZero;
    l_no_dep_named.justified = JustificationMode::JustifiedRight;

    let mut l_no_dep_filler = entry(LevelNumber::Independent77, DataEntryName::Filler);
    l_no_dep_filler.picture = Some((pic_var_x, sp()));

    let mut ws = vec![
        n_item,
        t_item,
        dep_no_l,
        dep_with_occ,
        l_no_dep_named,
        l_no_dep_filler,
    ];
    for (pic, u_opt) in [
        (pic_var_9, None),
        (pic_trail_l, None),
        (pic_dup_l, None),
        (pic_var_x, Some(UsageKind::Binary)),
    ] {
        let mut e = entry(LevelNumber::Independent77, DataEntryName::Filler);
        e.picture = Some((pic, sp()));
        e.usage = u_opt;
        e.flags.pic_depending_on = Some((vec![s_num], sp()));
        ws.push(e);
    }
    for path in [vec![s_num], vec![s_txt], vec![s_undef], Vec::new()] {
        let mut e = entry(LevelNumber::Independent77, DataEntryName::Filler);
        e.picture = Some((pic_var_x, sp()));
        e.usage = Some(UsageKind::Display);
        e.flags.pic_depending_on = Some((path, sp()));
        ws.push(e);
    }
    Ok(ws)
}

/// Covers `validate_and_record_pic_l_entry`, `has_unparenthesized_pic_l`, and `pending_pic_l` resolution in `resolve_odo_targets`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn layout_picture_l_and_depending_resolution_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let data = DataDivision {
        working_storage: build_pic_l_ws_entries(&mut interner)?,
        ..DataDivision::default()
    };

    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let (solved, sink) = solve_div(
        &data,
        &dcfg,
        PictureContext::default(),
        &mut symtab,
        sc,
        &mut interner,
    )?;
    assert_eq!(solved.pic_l_depending.len(), 1);
    assert!(sink.has_errors());

    let mut symtab_l = SymbolTable::default();
    let sc_l = symtab_l.create_scope(None);
    let cur_l = PictureContext {
        currency_symbol: 'L',
        ..PictureContext::default()
    };
    let _ignored = solve_div(&data, &dcfg, cur_l, &mut symtab_l, sc_l, &mut interner)?;
    Ok(())
}

/// Builds group entries covering every `UsageKind` in `canonical_group_usage_label` and `validate_group_usage_compatibility`.
///
/// # Arguments
///
/// * `pics` - `(p_x1, p_x4, p_91, p_92)` picture symbols.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn build_all_group_usage_entries(
    pics: (SymbolId, SymbolId, SymbolId, SymbolId),
    interner: &mut SymbolInterner,
) -> Result<Vec<DataEntry>> {
    let (pic_chr1, pic_chr4, pic_dig1, pic_dig2) = pics;
    let all_usages = [
        UsageKind::Display,
        UsageKind::Display1,
        UsageKind::Binary,
        UsageKind::Comp5,
        UsageKind::PackedDecimal,
        UsageKind::Comp6,
        UsageKind::CompX,
        UsageKind::CompN,
        UsageKind::FloatShort,
        UsageKind::FloatLong,
        UsageKind::FloatExtended,
        UsageKind::FloatDecimal16,
        UsageKind::FloatDecimal34,
        UsageKind::Pointer,
        UsageKind::ProgramPointer,
        UsageKind::FunctionPointer,
        UsageKind::Index,
        UsageKind::National,
        UsageKind::Utf8,
        UsageKind::Bit,
        UsageKind::ObjectReference(None),
        UsageKind::BinaryCharSigned,
        UsageKind::BinaryShortSigned,
        UsageKind::BinaryLongSigned,
        UsageKind::BinaryDoubleSigned,
        UsageKind::BinaryCLongSigned,
    ];

    let mut ws = Vec::new();
    let s_chu = interner.intern("CH-U")?;
    for u in &all_usages {
        let mut grp = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
        grp.usage = Some(u.clone());
        let mut ch_same = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
        ch_same.usage = Some(u.clone());
        ch_same.picture = Some((pic_chr1, sp()));
        let mut ch_diff = entry(LevelNumber::Hierarchy(5), DataEntryName::Named(s_chu));
        ch_diff.usage = Some(if *u == UsageKind::Display {
            UsageKind::Comp5
        } else {
            UsageKind::Display
        });
        ch_diff.picture = Some((pic_dig1, sp()));
        ws.extend([grp, ch_same, ch_diff]);
    }

    let mut ptr_grp = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
    ptr_grp.usage = Some(UsageKind::Pointer);
    let ch_no_pic = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    let mut ch_char = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    ch_char.picture = Some((pic_chr4, sp()));
    let mut ch_num = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    ch_num.picture = Some((pic_dig2, sp()));
    ws.extend([ptr_grp, ch_no_pic, ch_char, ch_num]);
    Ok(ws)
}

/// Covers all `canonical_group_usage_label` arms, `validate_group_usage_compatibility`, `FILLER` CRT STATUS,
///
/// `ANY LENGTH`/`DYNAMIC LENGTH`/`ANY NUMERIC` validation, preloaded `88` `RENAMES`, float ODO,
/// negative `default_byte` `INDEXED BY`, and `PIC (...)` constant repetition edge cases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn layout_group_usages_any_length_renames88_and_pic_const_edges() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let pic_chr1 = interner.intern("X")?;
    let pic_chr4 = interner.intern("X(4)")?;
    let pic_dig1 = interner.intern("9")?;
    let pic_dig2 = interner.intern("99")?;
    let pic_frac1 = interner.intern("V9")?;

    let mut ws =
        build_all_group_usage_entries((pic_chr1, pic_chr4, pic_dig1, pic_dig2), &mut interner)?;
    append_special_roles_lengths_odo_and_pic_consts(
        &mut ws,
        (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac1),
        &mut interner,
    )?;

    let s_pre88 = interner.intern("PRE-88-ITEM")?;
    let mut ren_66 = entry(
        LevelNumber::Renames66,
        DataEntryName::Named(interner.intern("REN-88")?),
    );
    ren_66.renames = Some(RenamesRange {
        from: vec![s_pre88],
        thru: None,
        span: sp(),
    });
    ws.push(ren_66);

    let data = DataDivision {
        working_storage: ws,
        ..DataDivision::default()
    };
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.default_byte = Some(0xFF);
    dcfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);

    let mut preload = SolvedDataLayout::default();
    preload.items.push(HirDataItem {
        id: DataItemId::new(0),
        scope: sc,
        name: Some(s_pre88),
        level: LevelNumber::Condition88,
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
        sc,
        s_pre88,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(0)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 600);
    let _ignored = solve_data_division_with_preload(
        preload,
        &data,
        sc,
        PictureContext::default(),
        DataLayoutEnv {
            dialect: &dcfg,
            symtab: &mut symtab,
            interner: &mut interner,
            sink: &mut sink,
        },
    )?;
    assert!(sink.has_errors());
    exercise_renames_01_dialect_rules(&mut interner)?;
    Ok(())
}

/// Exercises `check_renames_target_level` across ISO `Unconformable`, explicit `Warning`, and `IBM` `Ok`.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or layout solving fails.
fn exercise_renames_01_dialect_rules(interner: &mut SymbolInterner) -> Result<()> {
    let s_r01 = interner.intern("REC-01-REN")?;
    let p_x4 = interner.intern("X(4)")?;
    let mut r01 = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_r01));
    r01.picture = Some((p_x4, sp()));
    let mut r66 = entry(
        LevelNumber::Renames66,
        DataEntryName::Named(interner.intern("REN-01-ALIAS")?),
    );
    r66.renames = Some(RenamesRange {
        from: vec![s_r01],
        thru: None,
        span: sp(),
    });
    let data = DataDivision {
        working_storage: vec![r01, r66],
        ..DataDivision::default()
    };
    let mut d_warn = DialectConfig::for_dialect(Dialect::Cobol2023);
    d_warn.feature_rules.insert(
        coblang_diag::FeatureRuleKey::RenamesUncommonLevels,
        FeatureDisposition::Warning,
    );
    for cfg in [
        DialectConfig::for_dialect(Dialect::Cobol2023),
        d_warn,
        DialectConfig::for_dialect(Dialect::Ibm),
    ] {
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let _ignored = solve_div(
            &data,
            &cfg,
            PictureContext::default(),
            &mut st,
            sc,
            interner,
        )?;
    }
    Ok(())
}

/// Appends `CRT STATUS` `FILLER`, `ANY LENGTH`/`DYNAMIC LENGTH`/`ANY NUMERIC`, float ODO, `INDEXED BY`,
/// and `PIC (...)` constant-repetition edge cases onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector to extend.
/// * `pics` - `(p_x1, p_x4, p_91, p_92, p_v9)` picture symbols.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn append_special_roles_lengths_odo_and_pic_consts(
    ws: &mut Vec<DataEntry>,
    pics: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    interner: &mut SymbolInterner,
) -> Result<()> {
    let (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac1) = pics;

    let mut crt_filler = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
    crt_filler.picture = Some((pic_chr4, sp()));
    crt_filler.flags.special_names_role = Some(SpecialNamesDataRole::CrtStatus);
    let mut crt_named = entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(interner.intern("CRT-DUP")?),
    );
    crt_named.picture = Some((pic_chr4, sp()));
    crt_named.flags.special_names_role = Some(SpecialNamesDataRole::CrtStatus);
    let mut ext_val = entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(interner.intern("EXT-VAL")?),
    );
    ext_val.picture = Some((pic_chr4, sp()));
    ext_val.flags.external = ExternalLinkage::External(None);
    ext_val.value = Some(val_atoms(vec![ValueAtom::String {
        bytes: b"ABCD".to_vec(),
        prefix: StringPrefix::Plain,
    }]));
    let mut num_str = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
    num_str.picture = Some((pic_dig2, sp()));
    num_str.value = Some(val_atoms(vec![ValueAtom::String {
        bytes: b"AB".to_vec(),
        prefix: StringPrefix::Plain,
    }]));
    let mut num_lead0 = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
    num_lead0.picture = Some((pic_dig1, sp()));
    num_lead0.value = Some(val_atoms(vec![ValueAtom::Integer(interner.intern("05")?)]));
    let mut num_non_dig = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
    num_non_dig.picture = Some((pic_dig2, sp()));
    num_non_dig.value = Some(val_atoms(vec![ValueAtom::Decimal {
        digits: interner.intern("1A")?,
        scale: ScaleFactor::ZERO,
        sign: LiteralSign::Unsigned,
    }]));
    ws.extend([
        crt_filler,
        crt_named,
        ext_val,
        num_str,
        num_lead0,
        num_non_dig,
    ]);

    for (mode, pic) in [
        (LengthVariability::DynamicLength, pic_chr1),
        (LengthVariability::AnyLength, pic_chr1),
        (LengthVariability::AnyLength, pic_chr4),
        (LengthVariability::AnyLength, pic_dig1),
        (LengthVariability::AnyNumeric, pic_dig1),
        (LengthVariability::AnyNumeric, pic_dig2),
        (LengthVariability::AnyNumeric, pic_frac1),
    ] {
        let mut e = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
        e.picture = Some((pic, sp()));
        e.flags.length_mode = mode;
        ws.push(e);
    }
    let s_an = interner.intern("AN-NAMED")?;
    let mut snk = DiagnosticSink::new(WarningPolicy::new(), 10);
    validate_any_numeric_picture(sp(), &HirType::Pointer, Some(s_an), interner, &mut snk);

    // Float ODO + `INDEXED BY` under `default_byte = Some(0xFF)` (`idx_default_num < 0`).
    let s_flt = interner.intern("ODO-FLT")?;
    let idx_dup = interner.intern("IDX-NEG")?;
    let mut flt_item = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_flt));
    flt_item.usage = Some(UsageKind::FloatShort);
    let mut odo_host = entry(LevelNumber::Hierarchy(1), DataEntryName::Filler);
    let mut odo_ch = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    odo_ch.picture = Some((pic_chr1, sp()));
    odo_ch.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(3),
        depending_on: Some(vec![s_flt]),
        keys: Vec::new(),
        indexed_by: vec![idx_dup, idx_dup],
        meta: OccursSyntaxMeta::default(),
        span: sp(),
    });
    _ = &mut odo_host;
    ws.extend([flt_item, odo_host, odo_ch]);

    append_pic_const_repetition_edges(ws, pic_chr1, interner)?;
    Ok(())
}

/// Appends `PIC (...)` constant-repetition edge cases (unclosed `(`, empty `()`, `+`/`*`, scaled/string/negative/non-integer constants).
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector to extend.
/// * `p_x1` - `"X"` picture symbol.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn append_pic_const_repetition_edges(
    ws: &mut Vec<DataEntry>,
    p_x1: SymbolId,
    interner: &mut SymbolInterner,
) -> Result<()> {
    let s_var = interner.intern("PLAIN-VAR")?;
    let mut var_item = entry(LevelNumber::Independent77, DataEntryName::Named(s_var));
    var_item.picture = Some((p_x1, sp()));

    let mut bad_c = entry(
        LevelNumber::Constant78,
        DataEntryName::Named(interner.intern("BAD-DEC-K")?),
    );
    bad_c.value = Some(val_atoms(vec![ValueAtom::Integer(
        interner.intern("NOTINT")?,
    )]));

    let mut str_c = entry(
        LevelNumber::Constant78,
        DataEntryName::Named(interner.intern("STR-PIC-K")?),
    );
    str_c.value = Some(val_atoms(vec![ValueAtom::String {
        bytes: b"AB".to_vec(),
        prefix: StringPrefix::Plain,
    }]));

    let mut sc_c = entry(
        LevelNumber::Constant78,
        DataEntryName::Named(interner.intern("SCALED-PIC-K")?),
    );
    sc_c.value = Some(val_atoms(vec![ValueAtom::Decimal {
        digits: interner.intern("15")?,
        scale: ScaleFactor::try_new(1)?,
        sign: LiteralSign::Positive,
    }]));

    let mut neg_c = entry(
        LevelNumber::Constant78,
        DataEntryName::Named(interner.intern("NEG-PIC-K")?),
    );
    neg_c.value = Some(val_atoms(vec![ValueAtom::Integer(interner.intern("-2")?)]));

    ws.extend([var_item, bad_c, str_c, sc_c, neg_c]);
    for raw_pic in [
        "X(4",
        "X()",
        "X(1 + )",
        "X(+2)",
        "X(1+2)",
        "X(2*3)",
        "X(PLAIN-VAR)",
        "X(BAD-DEC-K)",
        "X(STR-PIC-K)",
        "X(SCALED-PIC-K)",
        "X(NEG-PIC-K)",
    ] {
        let ps = interner.intern(raw_pic)?;
        let mut e = entry(LevelNumber::Independent77, DataEntryName::Filler);
        e.picture = Some((ps, sp()));
        ws.push(e);
    }
    Ok(())
}

/// Covers `78 VALUE` and `01 CONSTANT` compile-time expressions: `NEXT`, `START OF`, `FROM`, `LENGTH OF`,
///
/// open/closed static & variable targets, `is_layout_descendant`, `parse_truncated_i128`, left-to-right vs
/// standard operator precedence, string `&` concatenation, and error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn layout_constant_expressions_next_start_length_and_precedence() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);

    let s_ghost = interner.intern("GHOST-ITEM")?;
    symtab.insert_symbol(
        sc,
        s_ghost,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(999_999)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );

    let data = build_const_expr_data_division(&mut interner, s_ghost)?;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let (_, sink) = solve_div(
        &data,
        &dcfg,
        PictureContext::default(),
        &mut symtab,
        sc,
        &mut interner,
    )?;
    assert!(sink.has_errors());

    exercise_const_length_dialect_dispositions(&data, &mut interner)?;
    Ok(())
}

/// Builds a synthetic [`DataDivision`] exercising all `78` / `01 CONSTANT` expression branches.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `s_ghost` - Pre-bound out-of-bounds [`DataItemId`] symbol.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn build_const_expr_data_division(
    interner: &mut SymbolInterner,
    s_ghost: SymbolId,
) -> Result<DataDivision> {
    let kw_next = interner.intern("NEXT")?;
    let kw_start = interner.intern("START")?;
    let kw_from = interner.intern("FROM")?;
    let kw_len = interner.intern("LENGTH")?;
    let kw_other = interner.intern("OTHERKW")?;
    let op_add = interner.intern("+")?;
    let op_sub = interner.intern("-")?;
    let op_mul = interner.intern("*")?;
    let op_div = interner.intern("/")?;
    let op_amp = interner.intern("&")?;
    let lp = interner.intern("(")?;
    let rp = interner.intern(")")?;
    let pic_chr4 = interner.intern("X(4)")?;
    let pic_dig2 = interner.intern("99")?;

    let mk_c78 = |nm: SymbolId, atoms: Vec<ValueAtom>| {
        let mut e = entry(LevelNumber::Constant78, DataEntryName::Named(nm));
        e.value = Some(val_atoms(atoms));
        e
    };

    let s_ws_x = interner.intern("WS-X")?;
    let mut ws_x = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_ws_x));
    ws_x.picture = Some((pic_chr4, sp()));

    let mut ws = vec![
        mk_c78(
            interner.intern("K-NEXT-EMPTY")?,
            vec![ValueAtom::Identifier(kw_next)],
        ),
        ws_x,
        mk_c78(
            interner.intern("K-NEXT-WS")?,
            vec![ValueAtom::Identifier(kw_next)],
        ),
        mk_c78(
            interner.intern("K-START-WS")?,
            vec![
                ValueAtom::Identifier(kw_start),
                ValueAtom::Identifier(s_ws_x),
            ],
        ),
        mk_c78(
            interner.intern("K-START-MISS")?,
            vec![
                ValueAtom::Identifier(kw_start),
                ValueAtom::Identifier(interner.intern("NO-ITEM")?),
            ],
        ),
    ];

    append_open_and_closed_length_targets(
        &mut ws,
        (kw_len, op_add, pic_chr4, pic_dig2, s_ghost, s_ws_x),
        interner,
    )?;
    append_arith_precedence_variants(
        &mut ws,
        (kw_from, kw_other, op_add, op_sub, op_mul, op_div, lp, rp),
        interner,
    )?;
    append_concat_and_error_variants(
        &mut ws,
        (kw_start, kw_len, op_add, op_sub, op_amp),
        s_ws_x,
        interner,
    )?;

    let linkage =
        build_linkage_next_and_start_entries(kw_next, kw_start, op_add, pic_chr4, interner)?;
    Ok(DataDivision {
        working_storage: ws,
        linkage,
        ..DataDivision::default()
    })
}

/// Appends open-stack and closed-item `LENGTH OF` constant expressions (static, ODO, unbounded, builtin, ghost).
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector to extend.
/// * `syms` - `(kw_len, op_add, p_x4, p_92, s_ghost, s_ws_x)` symbols.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn append_open_and_closed_length_targets(
    ws: &mut Vec<DataEntry>,
    syms: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    interner: &mut SymbolInterner,
) -> Result<()> {
    let (kw_len, op_add, pic_chr4, pic_dig2, s_ghost, s_ws_x) = syms;
    let s_one = interner.intern("1")?;
    let s_cnt = interner.intern("CNT-L")?;
    let mut cnt = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_cnt));
    cnt.picture = Some((pic_dig2, sp()));

    let s_open_stat = interner.intern("OPEN-STAT")?;
    let open_stat = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_open_stat));
    let mut sub_occ = entry(LevelNumber::Hierarchy(5), DataEntryName::Filler);
    sub_occ.occurs = Some(OccursClause {
        min: 2,
        max: OccursUpperBound::Bounded(2),
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: OccursSyntaxMeta::default(),
        span: sp(),
    });
    let mut leaf_s = entry(LevelNumber::Hierarchy(10), DataEntryName::Filler);
    leaf_s.picture = Some((pic_chr4, sp()));

    let mk_len_plus_1 = |nm: SymbolId, tgt: SymbolId| {
        let mut e = entry(LevelNumber::Constant78, DataEntryName::Named(nm));
        e.value = Some(val_atoms(vec![
            ValueAtom::Identifier(kw_len),
            ValueAtom::Identifier(tgt),
            ValueAtom::Identifier(op_add),
            ValueAtom::Integer(s_one),
        ]));
        e
    };
    let k_open_stat = mk_len_plus_1(interner.intern("K-OPEN-S")?, s_open_stat);

    let s_open_odo = interner.intern("OPEN-ODO")?;
    let s_sub_unb = interner.intern("SUB-UNB")?;
    let open_odo = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_open_odo));
    let mut sub_unb = entry(LevelNumber::Hierarchy(5), DataEntryName::Named(s_sub_unb));
    sub_unb.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Unbounded,
        depending_on: Some(vec![s_cnt]),
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: OccursSyntaxMeta::default(),
        span: sp(),
    });
    let mut grand_odo = entry(LevelNumber::Hierarchy(10), DataEntryName::Filler);
    grand_odo.picture = Some((pic_chr4, sp()));
    grand_odo.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(3),
        depending_on: Some(vec![s_cnt]),
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: OccursSyntaxMeta::default(),
        span: sp(),
    });
    let k_open_odo = mk_len_plus_1(interner.intern("K-OPEN-O")?, s_open_odo);
    let k_self_odo = mk_len_plus_1(interner.intern("K-SELF-O")?, s_sub_unb);

    let s_dyn = interner.intern("DYN-IT")?;
    let mut dyn_it = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_dyn));
    dyn_it.picture = Some((pic_chr4, sp()));
    dyn_it.flags.length_mode = LengthVariability::DynamicLength;

    ws.extend([
        cnt,
        open_stat,
        sub_occ,
        leaf_s,
        k_open_stat,
        open_odo,
        sub_unb,
        grand_odo,
        k_open_odo,
        k_self_odo,
        dyn_it,
        mk_len_plus_1(interner.intern("K-CLOSED-O")?, s_open_odo),
        mk_len_plus_1(interner.intern("K-DYN")?, s_dyn),
        mk_len_plus_1(interner.intern("K-CLOSED-S")?, s_ws_x),
        mk_len_plus_1(interner.intern("K-GHOST")?, s_ghost),
        mk_len_plus_1(interner.intern("K-UNDEF-L")?, interner.intern("NO-TGT")?),
        mk_len_plus_1(interner.intern("K-BOGUS-L")?, SymbolId::new(777_123)),
        mk_len_plus_1(interner.intern("K-BL-PTR")?, interner.intern("POINTER")?),
        mk_len_plus_1(interner.intern("K-BL-BL")?, interner.intern("BINARY-LONG")?),
        mk_len_plus_1(
            interner.intern("K-BL-BS")?,
            interner.intern("BINARY-SHORT")?,
        ),
        mk_len_plus_1(interner.intern("K-BL-BC")?, interner.intern("BINARY-CHAR")?),
    ]);
    Ok(())
}

/// Appends `78` left-to-right vs `01 CONSTANT` standard-precedence arithmetic expressions and `FROM` clauses.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector to extend.
/// * `ops` - `(kw_from, kw_other, op_add, op_sub, op_mul, op_div, lp, rp)` symbols.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn append_arith_precedence_variants(
    ws: &mut Vec<DataEntry>,
    ops: (
        SymbolId,
        SymbolId,
        SymbolId,
        SymbolId,
        SymbolId,
        SymbolId,
        SymbolId,
        SymbolId,
    ),
    interner: &mut SymbolInterner,
) -> Result<()> {
    let (kw_from, kw_other, op_add, op_sub, op_mul, op_div, lp, rp) = ops;
    let s_ten = interner.intern("10")?;
    let s_two = interner.intern("2")?;
    let s_zero = interner.intern("0")?;
    let lit_half = interner.intern(".5")?;
    let lit_plus_half = interner.intern("+.5")?;
    let lit_minus_half = interner.intern("-.5")?;
    let s_125 = interner.intern("125")?;
    let k_pos = interner.intern("K-POS")?;
    let k_neg = interner.intern("K-NEG")?;

    let mk_c78 = |nm: SymbolId, atoms: Vec<ValueAtom>| {
        let mut e = entry(LevelNumber::Constant78, DataEntryName::Named(nm));
        e.value = Some(val_atoms(atoms));
        e
    };

    ws.extend([
        mk_c78(k_pos, vec![ValueAtom::Integer(s_ten)]),
        mk_c78(
            k_neg,
            vec![ValueAtom::Identifier(op_sub), ValueAtom::Integer(s_two)],
        ),
        mk_c78(
            interner.intern("K-FROM")?,
            vec![ValueAtom::Identifier(kw_from), ValueAtom::Identifier(k_pos)],
        ),
        mk_c78(
            interner.intern("K-2IDENT")?,
            vec![
                ValueAtom::Identifier(kw_other),
                ValueAtom::Identifier(k_pos),
            ],
        ),
        mk_c78(
            interner.intern("K-2INT")?,
            vec![ValueAtom::Integer(s_ten), ValueAtom::Integer(s_two)],
        ),
        mk_c78(
            interner.intern("K-LTR")?,
            vec![
                ValueAtom::Integer(lit_half),
                ValueAtom::Identifier(op_add),
                ValueAtom::Float(lit_plus_half),
                ValueAtom::Identifier(op_sub),
                ValueAtom::Integer(lit_minus_half),
                ValueAtom::Identifier(op_add),
                ValueAtom::Decimal {
                    digits: s_125,
                    scale: ScaleFactor::try_new(5)?,
                    sign: LiteralSign::Positive,
                },
                ValueAtom::Identifier(op_add),
                ValueAtom::Decimal {
                    digits: s_125,
                    scale: ScaleFactor::try_new(1)?,
                    sign: LiteralSign::Negative,
                },
                ValueAtom::Identifier(op_mul),
                ValueAtom::Identifier(k_pos),
                ValueAtom::Identifier(op_div),
                ValueAtom::Identifier(k_neg),
                ValueAtom::Identifier(op_div),
                ValueAtom::Integer(s_zero),
                ValueAtom::Identifier(rp),
            ],
        ),
    ]);
    append_c01_precedence_entries(
        ws,
        (op_add, op_sub, op_mul, op_div, lp, rp),
        (s_ten, s_two),
        interner,
    )
}

/// Appends `01 CONSTANT` standard-precedence parenthesized and malformed expression entries onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector to extend.
/// * `ops` - `(op_add, op_sub, op_mul, op_div, lp, rp)` symbols.
/// * `nums` - `(s_ten, s_two)` integer symbols.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn append_c01_precedence_entries(
    ws: &mut Vec<DataEntry>,
    ops: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    nums: (SymbolId, SymbolId),
    interner: &mut SymbolInterner,
) -> Result<()> {
    let (op_add, op_sub, op_mul, op_div, lp, rp) = ops;
    let (s_ten, s_two) = nums;
    let mk_c01 = |nm: SymbolId, atoms: Vec<ValueAtom>| {
        let mut e = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(nm));
        e.flags.residency = ResidencyKind::CompileTimeConstant;
        e.value = Some(val_atoms(atoms));
        e
    };
    ws.extend([
        mk_c01(
            interner.intern("C01-PREC")?,
            vec![
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(s_ten),
                ValueAtom::Identifier(op_sub),
                ValueAtom::Identifier(lp),
                ValueAtom::Identifier(op_sub),
                ValueAtom::Integer(s_two),
                ValueAtom::Identifier(rp),
                ValueAtom::Identifier(op_mul),
                ValueAtom::Integer(s_two),
                ValueAtom::Identifier(op_div),
                ValueAtom::Integer(s_two),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(s_two),
                ValueAtom::Identifier(rp),
            ],
        ),
        mk_c01(
            interner.intern("C01-UNCLOSED")?,
            vec![ValueAtom::Identifier(lp), ValueAtom::Integer(s_two)],
        ),
        mk_c01(
            interner.intern("C01-BAD-PRIM")?,
            vec![ValueAtom::Identifier(rp), ValueAtom::Integer(s_two)],
        ),
    ]);
    Ok(())
}

/// Appends string `&` concatenation and malformed multi-atom constant expressions onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector to extend.
/// * `ops` - `(kw_start, kw_len, op_add, op_sub, op_amp)` symbols.
/// * `s_ws_x` - Non-constant data item symbol.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn append_concat_and_error_variants(
    ws: &mut Vec<DataEntry>,
    ops: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    s_ws_x: SymbolId,
    interner: &mut SymbolInterner,
) -> Result<()> {
    let (kw_start, kw_len, op_add, op_sub, op_amp) = ops;
    let s_two = interner.intern("2")?;
    let k_str = interner.intern("K-STR")?;

    let mk_c78 = |nm: SymbolId, atoms: Vec<ValueAtom>| {
        let mut e = entry(LevelNumber::Constant78, DataEntryName::Named(nm));
        e.value = Some(val_atoms(atoms));
        e
    };
    let mk_c01 = |nm: SymbolId, atoms: Vec<ValueAtom>| {
        let mut e = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(nm));
        e.flags.residency = ResidencyKind::CompileTimeConstant;
        e.value = Some(val_atoms(atoms));
        e
    };

    ws.extend([
        mk_c78(
            k_str,
            vec![ValueAtom::String {
                bytes: b"AB".to_vec(),
                prefix: StringPrefix::Plain,
            }],
        ),
        mk_c01(
            interner.intern("C01-CAT-OK")?,
            vec![
                ValueAtom::Identifier(k_str),
                ValueAtom::Identifier(op_amp),
                ValueAtom::Identifier(op_sub),
                ValueAtom::String {
                    bytes: b"CD".to_vec(),
                    prefix: StringPrefix::Plain,
                },
            ],
        ),
        mk_c01(
            interner.intern("C01-CAT-BAD")?,
            vec![
                ValueAtom::Identifier(k_str),
                ValueAtom::Identifier(op_amp),
                ValueAtom::Integer(s_two),
            ],
        ),
        mk_c78(
            interner.intern("K-START-BADTOK")?,
            vec![ValueAtom::Identifier(kw_start), ValueAtom::Integer(s_two)],
        ),
        mk_c78(
            interner.intern("K-LEN-BADTOK")?,
            vec![ValueAtom::Identifier(kw_len), ValueAtom::Integer(s_two)],
        ),
        mk_c78(
            interner.intern("K-NONCONST")?,
            vec![
                ValueAtom::Identifier(s_ws_x),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(s_two),
            ],
        ),
        mk_c78(
            interner.intern("K-FIG-EXPR")?,
            vec![
                ValueAtom::Figurative(FigurativeValue::Zero),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(s_two),
            ],
        ),
    ]);
    Ok(())
}

/// Builds `LINKAGE SECTION` entries exercising valid single-atom and multi-atom `NEXT` and `START OF`.
///
/// # Arguments
///
/// * `kw_next` - `"NEXT"` symbol.
/// * `kw_start` - `"START"` symbol.
/// * `op_add` - `"+"` symbol.
/// * `p_x4` - `"X(4)"` symbol.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn build_linkage_next_and_start_entries(
    kw_next: SymbolId,
    kw_start: SymbolId,
    op_add: SymbolId,
    p_x4: SymbolId,
    interner: &mut SymbolInterner,
) -> Result<Vec<DataEntry>> {
    let s_lk_a = interner.intern("LK-A")?;
    let s_one = interner.intern("1")?;
    let mut lk_a = entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_lk_a));
    lk_a.picture = Some((p_x4, sp()));

    let mut k_next_ok = entry(
        LevelNumber::Constant78,
        DataEntryName::Named(interner.intern("LK-NEXT-1")?),
    );
    k_next_ok.value = Some(val_atoms(vec![ValueAtom::Identifier(kw_next)]));

    let mut k_start_ok = entry(
        LevelNumber::Constant78,
        DataEntryName::Named(interner.intern("LK-START-1")?),
    );
    k_start_ok.value = Some(val_atoms(vec![
        ValueAtom::Identifier(kw_start),
        ValueAtom::Identifier(s_lk_a),
    ]));

    let mut k_expr_ns = entry(
        LevelNumber::Constant78,
        DataEntryName::Named(interner.intern("LK-NS-EXPR")?),
    );
    k_expr_ns.value = Some(val_atoms(vec![
        ValueAtom::Identifier(kw_next),
        ValueAtom::Identifier(op_add),
        ValueAtom::Identifier(kw_start),
        ValueAtom::Identifier(s_lk_a),
        ValueAtom::Identifier(op_add),
        ValueAtom::Integer(s_one),
    ]));

    Ok(vec![lk_a, k_next_ok, k_start_ok, k_expr_ns])
}

/// Exercises `eval_const_length_of` dialect dispositions (`IBM` strict vs relaxed, and explicit `length-in-data-division`).
///
/// # Arguments
///
/// * `data` - Synthetic [`DataDivision`] containing `LENGTH OF` constants.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if layout solving fails.
fn exercise_const_length_dialect_dispositions(
    data: &DataDivision,
    interner: &mut SymbolInterner,
) -> Result<()> {
    let mut ibm_strict = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_strict.relaxed_syntax = RelaxedSyntaxMode::Strict;
    let mut ibm_relaxed = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_relaxed.relaxed_syntax = RelaxedSyntaxMode::Relaxed;

    let mut rule_err = DialectConfig::for_dialect(Dialect::Gnu);
    rule_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::LengthInDataDivision,
        FeatureDisposition::Error,
    );
    let mut rule_ok = DialectConfig::for_dialect(Dialect::Ibm);
    rule_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::LengthInDataDivision,
        FeatureDisposition::Ok,
    );

    for cfg in [&ibm_strict, &ibm_relaxed, &rule_err, &rule_ok] {
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let _ignored = solve_div(data, cfg, PictureContext::default(), &mut st, sc, interner)?;
    }
    Ok(())
}
