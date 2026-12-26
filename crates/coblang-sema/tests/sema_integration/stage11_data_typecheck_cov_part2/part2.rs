//! Split test slice `part2` for `stage11_data_typecheck_cov_part2`.

use super::*;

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
