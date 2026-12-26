//! Modularized unit tests for `layout`.

use super::*;
use coblang_common::{DigitCount, SourceFormat};
use coblang_diag::{BinarySizePolicy, FeatureDisposition, SourceMap, WarningPolicy};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::ast::CompilationUnit;
use coblang_syntax::parse_preprocessed_unit;
use std::path::Path;

/// Unit test slice `part2`.
mod part2;
/// Unit test slice `part3`.
mod part3;

/// Extracts the [`DataDivision`] of the first program unit in `grp`, or [`DataDivision::default`].
///
/// # Arguments
///
/// * `grp` - Parsed compilation group.
fn first_program_data(grp: coblang_syntax::ast::CompilationGroup) -> DataDivision {
    match grp.units.into_iter().next() {
        Some(CompilationUnit::Program(p)) => p.data,
        _ => DataDivision::default(),
    }
}

/// Parses `src` under `dcfg` and returns the first program's [`DataDivision`].
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - [`DiagnosticSink`] collecting parse diagnostics.
fn parse_data_for_test(
    src: &str,
    dcfg: &DialectConfig,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> DataDivision {
    let mut sm = SourceMap::new();
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    preprocess_source_file("lay.cob", Path::new("."), src, &pp_cfg, &mut sm, sink)
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, interner, sink).ok())
        .map_or_default(first_program_data)
}

/// Solves free-form COBOL `src` under `dcfg` and returns `(SolvedDataLayout, Vec<String>)`.
///
/// # Arguments
///
/// * `src` - Free-form COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn solve_src(src: &str, dcfg: &DialectConfig) -> (SolvedDataLayout, Vec<String>) {
    let mut interner = SymbolInterner::new();
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let _ignored = pol.apply_cli_flag("-Wredefinition");
    let mut sink = DiagnosticSink::new(pol, 250);
    let data = parse_data_for_test(src, dcfg, &mut interner, &mut sink);
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let out = solve_data_division(
        &data,
        scope,
        PictureContext::default(),
        dcfg,
        &mut symtab,
        &mut interner,
        &mut sink,
    )
    .unwrap_or_default();
    let msgs = sink
        .diagnostics()
        .iter()
        .map(|d| d.message.clone())
        .collect();
    (out, msgs)
}

/// Verifies `SyncDialectRule` wide-binary alignment caps on 64-bit and 32-bit pointer models.
///
/// # Panics
///
/// Panics if any alignment assertion fails.
fn assert_sync_dialect_rule_alignments() {
    let mut ibm_ok = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = ibm_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::IbmSync,
        FeatureDisposition::Ok,
    );
    assert_eq!(
        SyncDialectRule::from_dialect_config(&ibm_ok),
        SyncDialectRule::IbmDefault
    );
    let wide_bin = HirType::BinaryInt {
        byte_width: 16,
        digits: DigitCount::ONE,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::BigEndian,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    assert_eq!(
        SyncDialectRule::Cobol2002.alignment_for_item(SyncAlignment::SyncLeft, None, &wide_bin),
        8
    );
    assert_eq!(
        SyncDialectRule::Cobol2002.alignment_for_item_with_ptr_width(
            SyncAlignment::SyncLeft,
            None,
            &wide_bin,
            coblang_common::PointerByteWidth::Bytes4,
        ),
        4
    );
}

/// Builds a minimal synthetic [`DataEntry`] at `lvl` and `name` for AST guard unit tests.
///
/// # Arguments
///
/// * `lvl` - Entry [`LevelNumber`].
/// * `name` - Entry [`DataEntryName`].
/// * `sp` - Synthetic [`SourceSpan`].
fn mk_syn_entry(lvl: LevelNumber, name: DataEntryName, sp: SourceSpan) -> DataEntry {
    DataEntry {
        level: lvl,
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
        flags: coblang_syntax::ast::StorageLinkageFlags::default(),
        clause_counts: coblang_syntax::ast::DataClauseCounts::default(),
        span: sp,
    }
}

/// Interns `txt` into `int` without `?` branch overhead for layout unit tests.
///
/// # Arguments
///
/// * `int` - Mutable [`SymbolInterner`].
/// * `txt` - Symbol text.
fn lsym(int: &mut SymbolInterner, txt: &str) -> SymbolId {
    int.intern(txt).unwrap_or(SymbolId::new(0))
}

/// Wraps `atoms` into a single-atom-per-range [`ValueClause`].
///
/// # Arguments
///
/// * `atoms` - Ordered [`ValueAtom`] list.
/// * `sp` - Clause [`SourceSpan`].
fn mk_vc(atoms: Vec<ValueAtom>, sp: SourceSpan) -> ValueClause {
    ValueClause {
        values: atoms
            .into_iter()
            .map(|low| coblang_syntax::ast::ValueRange {
                low,
                high: None,
                span: sp,
            })
            .collect(),
        false_value: None,
        span: sp,
    }
}

/// Exercises `TYPEDEF` dialect/clause errors and `LIKE` across levels, `OCCURS`, `GLOBAL`, and `REDEFINES`.
///
/// # Arguments
///
/// * `sp` - Synthetic [`SourceSpan`].
fn exercise_unit_typedef_and_like_edges(sp: SourceSpan) {
    let mut int = SymbolInterner::new();
    let mut ws = build_unit_typedef_error_entries(sp, &mut int);
    let pic_alpha4 = lsym(&mut int, "X(4)");
    let pic_letters3 = lsym(&mut int, "A(3)");
    let pic_signed92 = lsym(&mut int, "S99");
    append_unit_like_entries(
        &mut ws,
        (pic_alpha4, pic_letters3, pic_signed92),
        sp,
        &mut int,
    );

    let file_glb_sym = lsym(&mut int, "FD-G");
    let base_chr_sym = lsym(&mut int, "BASE-X");
    let fd_r = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
    let mut fd_l = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    fd_l.flags.type_role = coblang_syntax::ast::TypeRole::Like {
        path: vec![base_chr_sym],
        length_delta: 0,
    };
    let mut data = DataDivision {
        working_storage: ws,
        ..DataDivision::default()
    };
    data.file_section.push(coblang_syntax::ast::FdSdEntry {
        kind: coblang_syntax::ast::FdOrSd::Fd,
        file_name: file_glb_sym,
        external: ExternalLinkage::Internal,
        global: GlobalVisibility::Global,
        record_size: None,
        linage: Some(coblang_syntax::ast::LinageSpec {
            body_lines: Vec::new(),
            footing_at: None,
            lines_at_top: None,
            lines_at_bottom: None,
            span: sp,
        }),
        reports: Vec::new(),
        report_spans: Vec::new(),
        label_records_span: None,
        data_records_span: None,
        record_clause_span: None,
        after_fd_span: sp,
        code_set: None,
        syntax_meta: coblang_syntax::ast::FdSyntaxMeta::default(),
        records: vec![fd_r, fd_l],
        span: sp,
    });

    for (base_d, rel_m) in [
        (Dialect::Cobol85, RelaxedSyntaxMode::Strict),
        (Dialect::Cobol85, RelaxedSyntaxMode::Relaxed),
        (Dialect::Cobol2023, RelaxedSyntaxMode::Strict),
    ] {
        let mut dcfg = DialectConfig::for_dialect(base_d);
        dcfg.relaxed_syntax = rel_m;
        dcfg.larger_redefines = FeatureDisposition::Ok;
        let mut st = SymbolTable::default();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 300);
        let _ignored = solve_data_division_with_preload(
            SolvedDataLayout::default(),
            &data,
            ScopeId::new(999),
            PictureContext::default(),
            DataLayoutEnv {
                dialect: &dcfg,
                symtab: &mut st,
                interner: &mut int,
                sink: &mut sink,
            },
        );
        let sc = st.create_scope(None);
        let _ignored = solve_data_division(
            &data,
            sc,
            PictureContext::default(),
            &dcfg,
            &mut st,
            &mut int,
            &mut sink,
        );
    }
}

/// Builds synthetic `TYPEDEF` and `TYPE`/`USAGE` clause-error working-storage entries.
///
/// # Arguments
///
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn build_unit_typedef_error_entries(sp: SourceSpan, int: &mut SymbolInterner) -> Vec<DataEntry> {
    let sym_typedef = lsym(int, "TD-B");
    let sym_bad_alias = lsym(int, "TD-BAD-AL");
    let sym_missing = lsym(int, "NO-TD");
    let inst_usage_sym = lsym(int, "I-1");
    let inst_type_sym = lsym(int, "I-2");
    let grp_td_sym = lsym(int, "I-3");
    let pic_alpha4 = lsym(int, "X(4)");

    let mut td77 = mk_syn_entry(
        LevelNumber::Independent77,
        DataEntryName::Named(sym_typedef),
        sp,
    );
    td77.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
        base: None,
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };
    td77.picture = Some((pic_alpha4, sp));
    let sub77 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    let mut td5 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    td5.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
        base: None,
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };
    td5.picture = Some((pic_alpha4, sp));
    let mut bad_al = mk_syn_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(sym_bad_alias),
        sp,
    );
    bad_al.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
        base: Some((
            sym_missing,
            coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword,
        )),
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };

    let mut u_inst = mk_syn_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(inst_usage_sym),
        sp,
    );
    u_inst.flags.type_role = coblang_syntax::ast::TypeRole::TypeInstance {
        type_sym: sym_typedef,
        syntax: coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword,
    };
    u_inst.picture = Some((pic_alpha4, sp));
    let bad_sub = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);

    let mut t_inst = mk_syn_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(inst_type_sym),
        sp,
    );
    t_inst.flags.type_role = coblang_syntax::ast::TypeRole::TypeInstance {
        type_sym: sym_typedef,
        syntax: coblang_syntax::ast::TypeInstanceSyntax::TypeKeyword,
    };
    t_inst.usage = Some(UsageKind::Display);

    let mut g_td = mk_syn_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(grp_td_sym),
        sp,
    );
    g_td.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
        base: None,
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };
    let mut g_ch = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    g_ch.picture = Some((pic_alpha4, sp));
    let mut top48 = mk_syn_entry(LevelNumber::Hierarchy(48), DataEntryName::Filler, sp);
    top48.flags.type_role = coblang_syntax::ast::TypeRole::TypeInstance {
        type_sym: grp_td_sym,
        syntax: coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword,
    };
    vec![
        td77, sub77, td5, bad_al, u_inst, bad_sub, t_inst, g_td, g_ch, top48,
    ]
}

/// Appends `LIKE` entries covering `01`, `77`, `05`, `OCCURS` parent, `GLOBAL`, `REDEFINES`, and value-fit edges.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `pics` - `(pic_alpha4, pic_letters3, pic_signed92)` picture symbols.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_like_entries(
    ws: &mut Vec<DataEntry>,
    pics: (SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let (pic_alpha4, pic_letters3, pic_signed92) = pics;
    let sym_grp = lsym(int, "BASE-G");
    let sym_chr = lsym(int, "BASE-X");
    let sym_let = lsym(int, "BASE-A");
    let sym_num = lsym(int, "BASE-9");
    let sym_ptr = lsym(int, "BASE-P");
    let sym_c88 = lsym(int, "C-88");

    let mut grp_e = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(sym_grp), sp);
    grp_e.flags.global = GlobalVisibility::Global;
    let mut chr_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_chr), sp);
    chr_e.picture = Some((pic_alpha4, sp));
    let mut c88_e = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(sym_c88), sp);
    c88_e.value = Some(mk_vc(
        vec![ValueAtom::Figurative(FigurativeValue::Space)],
        sp,
    ));
    let mut let_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_let), sp);
    let_e.picture = Some((pic_letters3, sp));
    let mut num_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_num), sp);
    num_e.picture = Some((pic_signed92, sp));
    num_e.value = Some(mk_vc(vec![ValueAtom::Integer(lsym(int, "+5"))], sp));
    let mut fit_zero = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    fit_zero.picture = Some((lsym(int, "9"), sp));
    fit_zero.value = Some(mk_vc(vec![ValueAtom::Integer(lsym(int, "05"))], sp));
    let mut fit_nondig = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    fit_nondig.picture = Some((lsym(int, "99"), sp));
    fit_nondig.value = Some(mk_vc(
        vec![ValueAtom::Decimal {
            digits: lsym(int, "1A"),
            scale: ScaleFactor::ZERO,
            sign: coblang_syntax::LiteralSign::Unsigned,
        }],
        sp,
    ));
    let mut ptr_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_ptr), sp);
    ptr_e.usage = Some(UsageKind::Pointer);
    ws.extend([
        grp_e, chr_e, c88_e, let_e, num_e, fit_zero, fit_nondig, ptr_e,
    ]);
    append_unit_like_instances(
        ws,
        (sym_grp, sym_chr, sym_let, sym_num, sym_ptr, sym_c88),
        pic_alpha4,
        sp,
        int,
    );
}

/// Appends `TypeRole::Like` instance entries onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `targets` - `(sym_grp, sym_chr, sym_let, sym_num, sym_ptr, sym_c88)` target symbols.
/// * `pic_alpha4` - `"X(4)"` picture symbol.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_like_instances(
    ws: &mut Vec<DataEntry>,
    targets: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    pic_alpha4: SymbolId,
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let (sym_grp, sym_chr, sym_let, sym_num, sym_ptr, sym_c88) = targets;
    let mk_like = |lvl: LevelNumber, nm: DataEntryName, path: Vec<SymbolId>, delta: i32| {
        let mut e = mk_syn_entry(lvl, nm, sp);
        e.flags.type_role = coblang_syntax::ast::TypeRole::Like {
            path,
            length_delta: delta,
        };
        e
    };
    let mut occ_host = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
    occ_host.occurs = Some(OccursClause {
        min: 2,
        max: OccursUpperBound::Bounded(2),
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    });
    let sub_g = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    let mut sub_l = mk_syn_entry(LevelNumber::Hierarchy(10), DataEntryName::Filler, sp);
    sub_l.picture = Some((pic_alpha4, sp));
    let s_l5 = lsym(int, "L5-B");
    let mut l5_base = mk_like(
        LevelNumber::Hierarchy(5),
        DataEntryName::Named(s_l5),
        vec![sym_let],
        1,
    );
    l5_base.flags.global = GlobalVisibility::Global;
    let mut l5_smaller = mk_like(
        LevelNumber::Hierarchy(5),
        DataEntryName::Filler,
        vec![sym_let],
        -1,
    );
    l5_smaller.redefines = Some(s_l5);
    let mut l5_larger = mk_like(
        LevelNumber::Hierarchy(5),
        DataEntryName::Filler,
        vec![sym_num],
        4,
    );
    l5_larger.redefines = Some(s_l5);
    ws.extend([
        mk_like(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(lsym(int, "L01")),
            vec![sym_grp],
            2,
        ),
        mk_like(
            LevelNumber::Independent77,
            DataEntryName::Named(lsym(int, "L77")),
            vec![sym_chr],
            -1,
        ),
        mk_like(
            LevelNumber::Independent77,
            DataEntryName::Filler,
            Vec::new(),
            0,
        ),
        mk_like(
            LevelNumber::Hierarchy(1),
            DataEntryName::Filler,
            vec![sym_c88],
            0,
        ),
        occ_host,
        sub_g,
        sub_l,
        l5_base,
        l5_smaller,
        l5_larger,
        mk_like(
            LevelNumber::Hierarchy(5),
            DataEntryName::Filler,
            vec![sym_ptr],
            0,
        ),
    ]);
}

/// Exercises `PICTURE L`, `canonical_group_usage_label`, `validate_group_usage_compatibility`,
/// `ANY LENGTH`/`DYNAMIC LENGTH`/`ANY NUMERIC`, float ODO, `INDEXED BY`, and `PIC (K-STR)`.
///
/// # Arguments
///
/// * `sp` - Synthetic [`SourceSpan`].
fn exercise_unit_pic_l_and_group_usages(sp: SourceSpan) {
    let mut int = SymbolInterner::new();
    let s_num = lsym(&mut int, "LEN-N");
    let s_txt = lsym(&mut int, "LEN-T");
    let s_undef = lsym(&mut int, "NO-L");
    let pic_num4 = lsym(&mut int, "9(4)");
    let pic_chr1 = lsym(&mut int, "X");
    let pic_chr4 = lsym(&mut int, "X(4)");
    let pic_dig1 = lsym(&mut int, "9");
    let pic_dig2 = lsym(&mut int, "99");
    let pic_frac = lsym(&mut int, "V9");
    let p_lx = lsym(&mut int, "LX(4)");
    let p_lx_lo = lsym(&mut int, "lx(4)");

    let mut ws = Vec::new();
    let mut n_it = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_num), sp);
    n_it.picture = Some((pic_num4, sp));
    let mut t_it = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_txt), sp);
    t_it.picture = Some((pic_chr4, sp));

    let mut dep_no_l = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
    dep_no_l.picture = Some((lsym(&mut int, "X(L)"), sp));
    dep_no_l.flags.pic_depending_on = Some((vec![s_num], sp));

    let mut dep_occ = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
    dep_occ.picture = Some((pic_chr4, sp));
    dep_occ.flags.pic_depending_on = Some((vec![s_num], sp));
    dep_occ.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(2),
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    });

    let mut l_bad_nm = mk_syn_entry(
        LevelNumber::Independent77,
        DataEntryName::Named(lsym(&mut int, "BAD-L")),
        sp,
    );
    l_bad_nm.picture = Some((p_lx_lo, sp));
    l_bad_nm.value = Some(mk_vc(
        vec![ValueAtom::Figurative(FigurativeValue::Space)],
        sp,
    ));
    l_bad_nm.blank_when_zero = BlankWhenZeroMode::BlankWhenZero;
    l_bad_nm.justified = JustificationMode::JustifiedRight;
    let mut l_bad_fl = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
    l_bad_fl.picture = Some((p_lx, sp));

    ws.extend([n_it, t_it, dep_no_l, dep_occ, l_bad_nm, l_bad_fl]);
    for (p_raw, u_opt) in [
        ("L9(2)", None),
        ("XL", None),
        ("LLX", None),
        ("LX(4)", Some(UsageKind::Binary)),
    ] {
        let mut e = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
        e.picture = Some((lsym(&mut int, p_raw), sp));
        e.usage = u_opt;
        e.flags.pic_depending_on = Some((vec![s_num], sp));
        ws.push(e);
    }
    for path in [vec![s_num], vec![s_txt], vec![s_undef], Vec::new()] {
        let mut e = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
        e.picture = Some((p_lx, sp));
        e.usage = Some(UsageKind::Display);
        e.flags.pic_depending_on = Some((path, sp));
        ws.push(e);
    }

    append_unit_group_usages_and_misc(
        &mut ws,
        (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac),
        sp,
        &mut int,
    );

    let data = DataDivision {
        working_storage: ws,
        ..DataDivision::default()
    };
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.default_byte = Some(0xFF);
    for cur_ch in ['$', 'L'] {
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
        let pctx = PictureContext {
            currency_symbol: cur_ch,
            ..PictureContext::default()
        };
        let _ignored = solve_data_division(&data, sc, pctx, &dcfg, &mut st, &mut int, &mut sink);
    }
}

/// Appends group `USAGE` combinations, `CRT STATUS`, `ANY LENGTH`/`NUMERIC`, float ODO, and `PIC (K-STR)`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `pics` - `(pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac)` symbols.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_group_usages_and_misc(
    ws: &mut Vec<DataEntry>,
    pics: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac) = pics;
    for u in [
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
    ] {
        let mut g = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
        g.usage = Some(u.clone());
        let mut c_ok = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        c_ok.usage = Some(u.clone());
        c_ok.picture = Some((pic_chr1, sp));
        let mut c_bad = mk_syn_entry(
            LevelNumber::Hierarchy(5),
            DataEntryName::Named(lsym(int, "CU")),
            sp,
        );
        c_bad.usage = Some(if u == UsageKind::Display {
            UsageKind::Comp5
        } else {
            UsageKind::Display
        });
        c_bad.picture = Some((pic_dig1, sp));
        ws.extend([g, c_ok, c_bad]);
    }
    append_unit_any_len_odo_and_pic_const(
        ws,
        (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac),
        sp,
        int,
    );
}

/// Appends pointer-group children, `CRT STATUS`, `ANY LENGTH`/`NUMERIC`, float ODO, and `PIC (K-STR)`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `pics` - `(pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac)` symbols.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_any_len_odo_and_pic_const(
    ws: &mut Vec<DataEntry>,
    pics: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac) = pics;
    let mut pg = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
    pg.usage = Some(UsageKind::Pointer);
    let mut pc1 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    pc1.picture = Some((pic_chr4, sp));
    let mut pc2 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    pc2.picture = Some((pic_dig2, sp));
    let mut crt = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
    crt.picture = Some((pic_chr4, sp));
    crt.flags.special_names_role = Some(coblang_syntax::ast::SpecialNamesDataRole::CrtStatus);
    ws.extend([pg, pc1, pc2, crt]);

    for (mode, pic) in [
        (
            coblang_syntax::ast::LengthVariability::DynamicLength,
            pic_chr1,
        ),
        (coblang_syntax::ast::LengthVariability::AnyLength, pic_chr1),
        (coblang_syntax::ast::LengthVariability::AnyLength, pic_chr4),
        (coblang_syntax::ast::LengthVariability::AnyLength, pic_dig1),
        (coblang_syntax::ast::LengthVariability::AnyNumeric, pic_dig1),
        (coblang_syntax::ast::LengthVariability::AnyNumeric, pic_dig2),
        (coblang_syntax::ast::LengthVariability::AnyNumeric, pic_frac),
    ] {
        let mut e = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
        e.picture = Some((pic, sp));
        e.flags.length_mode = mode;
        ws.push(e);
    }
    let mut snk = DiagnosticSink::new(WarningPolicy::new(), 10);
    validate_any_numeric_picture(
        sp,
        &HirType::Pointer,
        Some(lsym(int, "AN-N")),
        int,
        &mut snk,
    );

    let s_flt = lsym(int, "ODO-FLT");
    let mut flt_i = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_flt), sp);
    flt_i.usage = Some(UsageKind::FloatShort);
    let odo_h = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
    let mut odo_c = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    odo_c.picture = Some((pic_chr1, sp));
    odo_c.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(3),
        depending_on: Some(vec![s_flt]),
        keys: Vec::new(),
        indexed_by: vec![lsym(int, "IDX-N")],
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    });
    let s_var = lsym(int, "PVAR");
    let mut pv = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_var), sp);
    pv.picture = Some((pic_chr1, sp));
    let s_ks = lsym(int, "K-STR-P");
    let mut ks = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_ks), sp);
    ks.value = Some(mk_vc(
        vec![ValueAtom::String {
            bytes: b"HI".to_vec(),
            prefix: coblang_syntax::StringPrefix::Plain,
        }],
        sp,
    ));
    let mut u_pv = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
    u_pv.picture = Some((lsym(int, "X(PVAR)"), sp));
    let mut u_ks = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
    u_ks.picture = Some((lsym(int, "X(K-STR-P)"), sp));
    ws.extend([flt_i, odo_h, odo_c, pv, ks, u_pv, u_ks]);
}

/// Exercises `78`/`01 CONSTANT` expressions (`NEXT`, `START OF`, `FROM`, `LENGTH OF`, precedence, `&`)
/// and preloaded `88` `RENAMES`.
///
/// # Arguments
///
/// * `sp` - Synthetic [`SourceSpan`].
fn exercise_unit_const_exprs_and_preload_edges(sp: SourceSpan) {
    let mut int = SymbolInterner::new();
    let s_ghost = lsym(&mut int, "GHOST-IT");
    let s_pre88 = lsym(&mut int, "PRE-88");
    let data = build_unit_const_data_division(&mut int, s_ghost, s_pre88, sp);

    let mut ibm_s = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_s.relaxed_syntax = RelaxedSyntaxMode::Strict;
    let mut ibm_r = DialectConfig::for_dialect(Dialect::Ibm);
    ibm_r.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    let mut r_err = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = r_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::LengthInDataDivision,
        FeatureDisposition::Error,
    );
    let mut r_ok = DialectConfig::for_dialect(Dialect::Ibm);
    let _ignored = r_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::LengthInDataDivision,
        FeatureDisposition::Ok,
    );

    for dcfg in [
        DialectConfig::for_dialect(Dialect::Gnu),
        ibm_s,
        ibm_r,
        r_err,
        r_ok,
    ] {
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        st.insert_symbol(
            sc,
            s_ghost,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(999_999)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        st.insert_symbol(
            sc,
            s_pre88,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(0)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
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
                justified: coblang_hir::JustifiedSpec::Left,
            },
            byte_offset: ByteOffset::ZERO,
            total_byte_size: 1,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span: sp,
        });
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
        let _ignored = solve_data_division_with_preload(
            preload,
            &data,
            sc,
            PictureContext::default(),
            DataLayoutEnv {
                dialect: &dcfg,
                symtab: &mut st,
                interner: &mut int,
                sink: &mut sink,
            },
        );
    }
}

/// Builds a [`DataDivision`] exercising all constant-expression evaluators and `RENAMES` on `s_pre88`.
///
/// # Arguments
///
/// * `int` - Mutable [`SymbolInterner`].
/// * `s_ghost` - Pre-bound out-of-bounds [`DataItemId`] symbol.
/// * `s_pre88` - Pre-bound level-`88` [`DataItemId`] symbol.
/// * `sp` - Synthetic [`SourceSpan`].
fn build_unit_const_data_division(
    int: &mut SymbolInterner,
    s_ghost: SymbolId,
    s_pre88: SymbolId,
    sp: SourceSpan,
) -> DataDivision {
    let kw_next = lsym(int, "NEXT");
    let kw_start = lsym(int, "START");
    let kw_from = lsym(int, "FROM");
    let kw_len = lsym(int, "LENGTH");
    let op_add = lsym(int, "+");
    let op_sub = lsym(int, "-");
    let op_mul = lsym(int, "*");
    let op_div = lsym(int, "/");
    let op_amp = lsym(int, "&");
    let lp = lsym(int, "(");
    let rp = lsym(int, ")");
    let pic_chr4 = lsym(int, "X(4)");
    let pic_dig2 = lsym(int, "99");
    let s_ws_x = lsym(int, "WS-X");

    let mk_c78 = |nm: SymbolId, atoms: Vec<ValueAtom>| {
        let mut e = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(nm), sp);
        e.value = Some(mk_vc(atoms, sp));
        e
    };
    let mut ren = mk_syn_entry(
        LevelNumber::Renames66,
        DataEntryName::Named(lsym(int, "R88")),
        sp,
    );
    ren.renames = Some(coblang_syntax::ast::RenamesRange {
        from: vec![s_pre88],
        thru: None,
        span: sp,
    });
    let mut ws_x = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_ws_x), sp);
    ws_x.picture = Some((pic_chr4, sp));

    let mut ws = vec![
        ren,
        mk_c78(lsym(int, "KN0"), vec![ValueAtom::Identifier(kw_next)]),
        ws_x,
        mk_c78(lsym(int, "KN1"), vec![ValueAtom::Identifier(kw_next)]),
        mk_c78(
            lsym(int, "KS1"),
            vec![
                ValueAtom::Identifier(kw_start),
                ValueAtom::Identifier(s_ws_x),
            ],
        ),
        mk_c78(
            lsym(int, "KS2"),
            vec![
                ValueAtom::Identifier(kw_start),
                ValueAtom::Identifier(lsym(int, "NO-IT")),
            ],
        ),
    ];
    append_unit_const_length_and_arith(
        &mut ws,
        (
            kw_from, kw_start, kw_len, op_add, op_sub, op_mul, op_div, op_amp, lp, rp,
        ),
        (pic_chr4, pic_dig2, s_ghost, s_ws_x),
        sp,
        int,
    );

    let s_lk = lsym(int, "LK-A");
    let s_1 = lsym(int, "1");
    let mut lk_a = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_lk), sp);
    lk_a.picture = Some((pic_chr4, sp));
    let linkage = vec![
        lk_a,
        mk_c78(lsym(int, "LKN"), vec![ValueAtom::Identifier(kw_next)]),
        mk_c78(
            lsym(int, "LKS"),
            vec![ValueAtom::Identifier(kw_start), ValueAtom::Identifier(s_lk)],
        ),
        mk_c78(
            lsym(int, "LKNS"),
            vec![
                ValueAtom::Identifier(kw_next),
                ValueAtom::Identifier(op_add),
                ValueAtom::Identifier(kw_start),
                ValueAtom::Identifier(s_lk),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(s_1),
            ],
        ),
    ];
    DataDivision {
        working_storage: ws,
        linkage,
        ..DataDivision::default()
    }
}

/// Appends `LENGTH OF`, arithmetic precedence, string `&`, and invalid constant expressions onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `ops` - Keyword and operator symbols.
/// * `refs` - `(pic_chr4, pic_dig2, s_ghost, s_ws_x)` symbols.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_const_length_and_arith(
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
        SymbolId,
        SymbolId,
    ),
    refs: (SymbolId, SymbolId, SymbolId, SymbolId),
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let (kw_from, kw_start, kw_len, op_add, op_sub, op_mul, op_div, op_amp, lp, rp) = ops;
    let (pic_chr4, pic_dig2, s_ghost, s_ws_x) = refs;
    let sym_one = lsym(int, "1");
    let s_cnt = lsym(int, "CNT-C");
    let mut cnt = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_cnt), sp);
    cnt.picture = Some((pic_dig2, sp));

    let mk_len = |nm: SymbolId, tgt: SymbolId| {
        let mut e = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(nm), sp);
        e.value = Some(mk_vc(
            vec![
                ValueAtom::Identifier(kw_len),
                ValueAtom::Identifier(tgt),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(sym_one),
            ],
            sp,
        ));
        e
    };

    let stat_grp = lsym(int, "OPEN-S");
    let os = mk_syn_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(stat_grp),
        sp,
    );
    let mut so = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    so.occurs = Some(OccursClause {
        min: 2,
        max: OccursUpperBound::Bounded(2),
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    });
    let mut sl = mk_syn_entry(LevelNumber::Hierarchy(10), DataEntryName::Filler, sp);
    sl.picture = Some((pic_chr4, sp));
    let k_open_stat = mk_len(lsym(int, "KOS"), stat_grp);

    let odo_grp = lsym(int, "OPEN-O");
    let oo = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(odo_grp), sp);
    let mut su = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
    su.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Unbounded,
        depending_on: Some(vec![s_cnt]),
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    });
    let mut go = mk_syn_entry(LevelNumber::Hierarchy(10), DataEntryName::Filler, sp);
    go.picture = Some((pic_chr4, sp));
    go.occurs = Some(OccursClause {
        min: 1,
        max: OccursUpperBound::Bounded(3),
        depending_on: Some(vec![s_cnt]),
        keys: Vec::new(),
        indexed_by: Vec::new(),
        meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
        span: sp,
    });
    let k_open_odo = mk_len(lsym(int, "KOO"), odo_grp);

    let s_dyn = lsym(int, "DYN-I");
    let mut dyn_i = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_dyn), sp);
    dyn_i.picture = Some((pic_chr4, sp));
    dyn_i.flags.length_mode = coblang_syntax::ast::LengthVariability::DynamicLength;
    ws.extend([cnt, os, so, sl, k_open_stat, oo, su, go, k_open_odo, dyn_i]);
    let no_tgt = lsym(int, "NO-T");
    let bl_ptr = lsym(int, "POINTER");
    let bl_lng = lsym(int, "BINARY-LONG");
    let bl_sht = lsym(int, "BINARY-SHORT");
    let bl_chr = lsym(int, "BINARY-CHAR");
    for (knm, tgt) in [
        ("KCO", odo_grp),
        ("KDY", s_dyn),
        ("KCS", s_ws_x),
        ("KGH", s_ghost),
        ("KUN", no_tgt),
        ("KBG", SymbolId::new(777_123)),
        ("KBP", bl_ptr),
        ("KBL", bl_lng),
        ("KBS", bl_sht),
        ("KBC", bl_chr),
    ] {
        ws.push(mk_len(lsym(int, knm), tgt));
    }
    append_unit_const_arith_and_concat(
        ws,
        [
            kw_from, kw_start, kw_len, op_add, op_sub, op_mul, op_div, op_amp, lp, rp,
        ],
        s_ws_x,
        sp,
        int,
    );
}

/// Appends `78` left-to-right, `01 CONSTANT` precedence, `&` concatenation, and invalid constant expressions.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `ops` - Keyword and operator symbol array.
/// * `s_ws_x` - Non-constant working-storage item symbol.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_const_arith_and_concat(
    ws: &mut Vec<DataEntry>,
    ops: [SymbolId; 10],
    s_ws_x: SymbolId,
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let [
        kw_from,
        kw_start,
        kw_len,
        op_add,
        op_sub,
        op_mul,
        op_div,
        op_amp,
        lp,
        rp,
    ] = ops;
    let sym_two = lsym(int, "2");
    let sym_ten = lsym(int, "10");
    let sym_zero = lsym(int, "0");
    let cst_pos = lsym(int, "KP");
    let cst_neg = lsym(int, "KN");
    let cst_str = lsym(int, "KSTR");
    let sc5 = ScaleFactor::try_new(5).unwrap_or(ScaleFactor::ZERO);
    let sc1 = ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO);
    for (nm, atoms) in [
        (cst_pos, vec![ValueAtom::Integer(sym_ten)]),
        (
            cst_neg,
            vec![ValueAtom::Identifier(op_sub), ValueAtom::Integer(sym_two)],
        ),
        (
            lsym(int, "KFR"),
            vec![
                ValueAtom::Identifier(kw_from),
                ValueAtom::Identifier(cst_pos),
            ],
        ),
        (
            lsym(int, "K2I"),
            vec![
                ValueAtom::Identifier(lsym(int, "OKW")),
                ValueAtom::Identifier(cst_pos),
            ],
        ),
        (
            lsym(int, "K2N"),
            vec![ValueAtom::Integer(sym_ten), ValueAtom::Integer(sym_two)],
        ),
        (
            lsym(int, "K-EMPTY-TXT"),
            vec![ValueAtom::Integer(lsym(int, ""))],
        ),
        (
            lsym(int, "K-PLUS-TXT"),
            vec![ValueAtom::Integer(lsym(int, "+"))],
        ),
        (
            cst_str,
            vec![ValueAtom::String {
                bytes: b"AB".to_vec(),
                prefix: coblang_syntax::StringPrefix::Plain,
            }],
        ),
    ] {
        let mut e = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(nm), sp);
        e.value = Some(mk_vc(atoms, sp));
        ws.push(e);
    }
    append_unit_ltr_c78_entry(
        ws,
        [
            op_add, op_sub, op_mul, op_div, rp, cst_pos, cst_neg, sym_zero,
        ],
        (sc5, sc1),
        sp,
        int,
    );
    append_unit_c01_and_concat_entries(
        ws,
        [op_add, op_sub, op_mul, op_div, op_amp, lp, rp],
        [sym_two, sym_ten, sym_zero, cst_str],
        sp,
        int,
    );
    append_unit_malformed_c78_entries(ws, [kw_start, kw_len, op_add, sym_two, s_ws_x], sp, int);
}

/// Appends the left-to-right `78 KLTR` constant expression onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `syms` - `[op_add, op_sub, op_mul, op_div, rp, cst_pos, cst_neg, sym_zero]` symbols.
/// * `scales` - `(sc5, sc1)` scale factors.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_ltr_c78_entry(
    ws: &mut Vec<DataEntry>,
    syms: [SymbolId; 8],
    scales: (ScaleFactor, ScaleFactor),
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let [
        op_add,
        op_sub,
        op_mul,
        op_div,
        rp,
        cst_pos,
        cst_neg,
        sym_zero,
    ] = syms;
    let (sc5, sc1) = scales;
    let s_125 = lsym(int, "125");
    let mut e = mk_syn_entry(
        LevelNumber::Constant78,
        DataEntryName::Named(lsym(int, "KLTR")),
        sp,
    );
    e.value = Some(mk_vc(
        vec![
            ValueAtom::Integer(lsym(int, ".5")),
            ValueAtom::Identifier(op_add),
            ValueAtom::Float(lsym(int, "+.5")),
            ValueAtom::Identifier(op_sub),
            ValueAtom::Integer(lsym(int, "-.5")),
            ValueAtom::Identifier(op_add),
            ValueAtom::Integer(lsym(int, "12,3")),
            ValueAtom::Identifier(op_add),
            ValueAtom::Decimal {
                digits: s_125,
                scale: sc5,
                sign: coblang_syntax::LiteralSign::Positive,
            },
            ValueAtom::Identifier(op_add),
            ValueAtom::Decimal {
                digits: s_125,
                scale: sc1,
                sign: coblang_syntax::LiteralSign::Negative,
            },
            ValueAtom::Identifier(op_mul),
            ValueAtom::Identifier(cst_pos),
            ValueAtom::Identifier(op_div),
            ValueAtom::Identifier(cst_neg),
            ValueAtom::Identifier(op_div),
            ValueAtom::Integer(sym_zero),
            ValueAtom::Identifier(rp),
        ],
        sp,
    ));
    ws.push(e);
}

/// Appends `01 CONSTANT` precedence and `&` concatenation entries onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `ops` - `[op_add, op_sub, op_mul, op_div, op_amp, lp, rp]` symbols.
/// * `vals` - `[sym_two, sym_ten, sym_zero, cst_str]` symbols.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_c01_and_concat_entries(
    ws: &mut Vec<DataEntry>,
    ops: [SymbolId; 7],
    vals: [SymbolId; 4],
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let [op_add, op_sub, op_mul, op_div, op_amp, lp, rp] = ops;
    let [sym_two, sym_ten, sym_zero, cst_str] = vals;
    let push_c01 = |out: &mut Vec<DataEntry>, nm: SymbolId, atoms: Vec<ValueAtom>| {
        let mut e = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(nm), sp);
        e.flags.residency = ResidencyKind::CompileTimeConstant;
        e.value = Some(mk_vc(atoms, sp));
        out.push(e);
    };
    push_c01(
        ws,
        lsym(int, "CPREC"),
        vec![
            ValueAtom::Identifier(op_add),
            ValueAtom::Integer(sym_two),
            ValueAtom::Identifier(op_sub),
            ValueAtom::Identifier(lp),
            ValueAtom::Identifier(op_sub),
            ValueAtom::Integer(sym_two),
            ValueAtom::Identifier(rp),
            ValueAtom::Identifier(op_mul),
            ValueAtom::Integer(sym_two),
            ValueAtom::Identifier(op_div),
            ValueAtom::Integer(sym_two),
            ValueAtom::Identifier(op_div),
            ValueAtom::Integer(sym_zero),
            ValueAtom::Identifier(op_sub),
            ValueAtom::Integer(sym_ten),
            ValueAtom::Identifier(rp),
        ],
    );
    for (nm, atoms) in [
        (
            "CUNC",
            vec![ValueAtom::Identifier(lp), ValueAtom::Integer(sym_two)],
        ),
        (
            "CBAD",
            vec![ValueAtom::Identifier(rp), ValueAtom::Integer(sym_two)],
        ),
        (
            "CCAT1",
            vec![
                ValueAtom::Identifier(cst_str),
                ValueAtom::Identifier(op_amp),
                ValueAtom::Identifier(op_sub),
                ValueAtom::String {
                    bytes: b"CD".to_vec(),
                    prefix: coblang_syntax::StringPrefix::Plain,
                },
            ],
        ),
        (
            "CCAT2",
            vec![
                ValueAtom::Identifier(cst_str),
                ValueAtom::Identifier(op_amp),
                ValueAtom::Integer(sym_two),
            ],
        ),
    ] {
        push_c01(ws, lsym(int, nm), atoms);
    }
}

/// Appends malformed `78` constant-expression entries onto `ws`.
///
/// # Arguments
///
/// * `ws` - Working-storage entry vector.
/// * `syms` - `[kw_start, kw_len, op_add, sym_two, s_ws_x]` symbols.
/// * `sp` - Synthetic [`SourceSpan`].
/// * `int` - Mutable [`SymbolInterner`].
fn append_unit_malformed_c78_entries(
    ws: &mut Vec<DataEntry>,
    syms: [SymbolId; 5],
    sp: SourceSpan,
    int: &mut SymbolInterner,
) {
    let [kw_start, kw_len, op_add, sym_two, s_ws_x] = syms;
    for (nm, atoms) in [
        (
            "KSBAD",
            vec![ValueAtom::Identifier(kw_start), ValueAtom::Integer(sym_two)],
        ),
        (
            "KLBAD",
            vec![ValueAtom::Identifier(kw_len), ValueAtom::Integer(sym_two)],
        ),
        (
            "KNC",
            vec![
                ValueAtom::Identifier(s_ws_x),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(sym_two),
            ],
        ),
        (
            "KFIG",
            vec![
                ValueAtom::Figurative(FigurativeValue::Zero),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(sym_two),
            ],
        ),
    ] {
        let mut e = mk_syn_entry(
            LevelNumber::Constant78,
            DataEntryName::Named(lsym(int, nm)),
            sp,
        );
        e.value = Some(mk_vc(atoms, sp));
        ws.push(e);
    }
}

/// Builds synthetic `66 RENAMES` entries exercising empty endpoints and all three `CONSTANT SECTION` residency arms.
///
/// # Arguments
///
/// * `int` - Mutable [`SymbolInterner`].
/// * `sp` - Synthetic [`SourceSpan`].
fn build_constant_section_renames_fixture(
    int: &mut SymbolInterner,
    sp: SourceSpan,
) -> DataDivision {
    let pic_x = lsym(int, "X");
    let s_f1 = lsym(int, "F1");
    let s_c77 = lsym(int, "C77");
    let mut e_empty66 = mk_syn_entry(
        LevelNumber::Renames66,
        DataEntryName::Named(lsym(int, "R-EMPTY")),
        sp,
    );
    e_empty66.renames = Some(coblang_syntax::ast::RenamesRange {
        from: Vec::new(),
        thru: None,
        span: sp,
    });
    let mut cgrp = mk_syn_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(lsym(int, "CGRP")),
        sp,
    );
    cgrp.flags.residency = ResidencyKind::ConstantSection;
    let mut f1 = mk_syn_entry(LevelNumber::Hierarchy(2), DataEntryName::Named(s_f1), sp);
    f1.picture = Some((pic_x, sp));
    let mk_ren = |nm: SymbolId, target: SymbolId, res: ResidencyKind| {
        let mut r = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(nm), sp);
        r.flags.residency = res;
        r.renames = Some(coblang_syntax::ast::RenamesRange {
            from: vec![target],
            thru: None,
            span: sp,
        });
        r
    };
    let r1 = mk_ren(lsym(int, "R-CS1"), s_f1, ResidencyKind::ConstantSection);
    let r2 = mk_ren(lsym(int, "R-CS2"), s_f1, ResidencyKind::AutomaticOrStatic);
    let mut c77 = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_c77), sp);
    c77.flags.residency = ResidencyKind::ConstantSection;
    c77.picture = Some((pic_x, sp));
    let grp2 = mk_syn_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(lsym(int, "GRP2")),
        sp,
    );
    let mut g2 = mk_syn_entry(
        LevelNumber::Hierarchy(2),
        DataEntryName::Named(lsym(int, "G2")),
        sp,
    );
    g2.picture = Some((pic_x, sp));
    let r3 = mk_ren(lsym(int, "R-CS3"), s_c77, ResidencyKind::AutomaticOrStatic);
    DataDivision {
        working_storage: vec![cgrp, f1, e_empty66, r1, r2, c77, grp2, g2, r3],
        ..DataDivision::default()
    }
}
