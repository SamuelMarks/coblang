//! Modularized integration tests for `stage11_data_typecheck_cov_suite`.

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileId, LevelNumber,
    Result, ScaleFactor, ScopeId, SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{
    ConstantFoldingMode, DiagnosticSink, DialectConfig, FeatureDisposition, RelaxedSyntaxMode,
    ScreenConflictPolicy, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DynamicOdoPresence, ExceptionCheckMask,
    HirCondition88, HirConstValue, HirDataItem, HirDecimalSign, HirExpr, HirFigurative,
    HirOccursDim, HirPlace, HirStorageSection, HirType, JustifiedSpec, NumericSignSpec,
    ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::intrinsics::{RepositoryBuildEnv, build_unit_repository_scope};
use coblang_sema::picture::CurrencySymbolEntry;
use coblang_sema::special_names_hir::{
    DeviceIoDirection, SpecialNamesCheckEnv, build_special_names_tables_with_dialect,
    validate_accept_display_device, validate_special_names_division,
};
use coblang_sema::symbols::{
    ProgramEntryRole, validate_main_program_using_params, validate_procedure_section_redefinitions,
    validate_program_group_definitions,
};
use coblang_sema::typecheck::{
    SubscriptArityPolicy, validate_condition_diagnostics,
    validate_condition_diagnostics_with_folding, validate_move_numeric_size_and_sign,
    validate_pow_zero_constant, validate_set_action, validate_subscripts_and_refmod_with_policy,
};
use coblang_sema::{
    ElementaryClauses, PictureContext, ResolvedSymbol, SymbolCandidate, SymbolTable,
    compile_elementary_type, lower_compilation_group, parse_picture_string,
};
use coblang_syntax::ast::{
    AbbrevRhs, AlphabetDecl, AlphabetDomain, AlphabetKind, BinaryOp, BlankWhenZeroMode,
    CompilationUnit, Condition, CorrespondingMode, CurrencySignSpec, DataRef, DataRefModifier,
    DecimalPointKind, EnvironmentDivision, Expr, FigurativeValue, FunctionCallSyntax,
    GlobalVisibility, JustificationMode, NegationMode, ParamOptionality, PassingMode,
    QualifiedName, RefModSpec, RelOp, RepositoryParagraph, SetAction, SignCheckKind,
    SpecialNamesAtom, SpecialNamesParagraph, Stmt, SubscriptItem, SwitchClauseKind, SwitchDecl,
    UnaryOp, UsageKind, UsingParam, ValueAtom,
};
use coblang_syntax::{LiteralSign, StringPrefix, parse_preprocessed_unit};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Child test slice `stage11_typecheck_and_dialect_moves`.
mod stage11_typecheck_and_dialect_moves;

/// Returns a synthetic [`SourceSpan`] on `FileId(0)` for unit tests.
const fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(10),
        ByteLength::new(4),
        ExpansionId::ROOT,
    )
}

/// Compiles clean-room free-format COBOL `src` under `dcfg` with `-Wall` enabled.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails fatally.
fn compile_with_cfg(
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
    let unit = preprocess_source_file("cov.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, dcfg, &mut interner, &mut sink).ok();
    Ok((hir, sink))
}

/// Builds a synthetic [`HirDataItem`] for direct typecheck tests.
///
/// # Arguments
///
/// * `id_raw` - Raw [`DataItemId`] number.
/// * `name` - Optional symbol name.
/// * `ty` - Item [`HirType`].
/// * `dimensions` - Table [`HirOccursDim`] list.
const fn mk_item(
    id_raw: u32,
    name: Option<SymbolId>,
    ty: HirType,
    dimensions: Vec<HirOccursDim>,
) -> HirDataItem {
    let sz = ty.static_byte_size();
    HirDataItem {
        id: DataItemId::new(id_raw),
        scope: ScopeId::new(0),
        name,
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: sz,
        dimensions,
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: sp(),
    }
}

/// Builds a plain or modified [`DataRef`] for direct semantic tests.
///
/// # Arguments
///
/// * `base` - Leaf identifier symbol.
/// * `subscripts` - Subscript list.
/// * `refmod` - Optional reference modification slice.
/// * `modifier` - Reference modifier (`Plain`, `AddressOf`, `LengthOf`).
const fn mk_dref(
    base: SymbolId,
    subscripts: Vec<SubscriptItem>,
    refmod: Option<RefModSpec>,
    modifier: DataRefModifier,
) -> DataRef {
    DataRef {
        modifier,
        name: QualifiedName {
            base,
            qualifiers: Vec::new(),
            span: sp(),
        },
        subscripts,
        refmod,
        span: sp(),
    }
}

/// Injects true `__`-prefixed synthetic program and data symbols into `group` and validates section redefinitions.
///
/// # Arguments
///
/// * `group` - Parsed [`coblang_syntax::ast::CompilationGroup`].
/// * `s_synth_top` - Synthetic top-level program symbol (`"__SYNTH_TOP"`).
/// * `s_synth_nest` - Synthetic nested program/data symbol (`"__SYNTH_NEST"`).
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn patch_synthetic_program_ids(
    group: &mut coblang_syntax::ast::CompilationGroup,
    s_synth_top: SymbolId,
    s_synth_nest: SymbolId,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for unit in &mut group.units {
        if let CompilationUnit::Program(p) = unit {
            if interner
                .resolve_canonical(p.identification.program_id.name)
                .ok()
                == Some("SYNTH-PLACEHOLDER")
            {
                p.identification.program_id.name = s_synth_top;
                p.identification.program_id.raw_name = Some(String::from("__SYNTH_TOP"));
            } else {
                p.identification.program_id.raw_name = None;
            }
            for de in &mut p.data.working_storage {
                if let coblang_syntax::ast::DataEntryName::Named(nm) = de.name
                    && interner.resolve_canonical(nm).ok() == Some("SYNTH-NEST-DATA")
                {
                    de.name = coblang_syntax::ast::DataEntryName::Named(s_synth_nest);
                }
            }
            for np in &mut p.nested_programs {
                if interner
                    .resolve_canonical(np.identification.program_id.name)
                    .ok()
                    == Some("SYNTH-NEST-PROG")
                {
                    np.identification.program_id.name = s_synth_nest;
                    np.identification.program_id.raw_name = None;
                }
            }
            validate_procedure_section_redefinitions(&p.procedure, interner, sink);
        }
    }
}

/// Exercises `Subprogram`, `CHAINING`, empty `USING`, unresolved parameter, and out-of-bounds parameter paths.
///
/// # Arguments
///
/// * `proc_div` - Parsed [`coblang_syntax::ast::ProcedureDivision`].
/// * `sc` - Unit [`ScopeId`].
/// * `symtab` - Mutable [`SymbolTable`].
/// * `p_sym` - Parameter symbol (`"P-GRP"`).
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn exercise_main_using_roles_and_headers(
    proc_div: &coblang_syntax::ast::ProcedureDivision,
    sc: ScopeId,
    symtab: &mut SymbolTable,
    p_sym: SymbolId,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    validate_main_program_using_params(
        ProgramEntryRole::Subprogram,
        proc_div,
        sc,
        symtab,
        &[],
        interner,
        sink,
    );

    let mut chain_proc = proc_div.clone();
    chain_proc.header.chaining_params.push(p_sym);
    validate_main_program_using_params(
        ProgramEntryRole::ExecutableMain,
        &chain_proc,
        sc,
        symtab,
        &[],
        interner,
        sink,
    );

    let mut empty_using = proc_div.clone();
    empty_using.header.using_params.clear();
    validate_main_program_using_params(
        ProgramEntryRole::ExecutableMain,
        &empty_using,
        sc,
        symtab,
        &[],
        interner,
        sink,
    );

    validate_main_program_using_params(
        ProgramEntryRole::ExecutableMain,
        proc_div,
        sc,
        symtab,
        &[],
        interner,
        sink,
    );
    symtab.insert_symbol(
        sc,
        p_sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(0)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    validate_main_program_using_params(
        ProgramEntryRole::ExecutableMain,
        proc_div,
        sc,
        symtab,
        &[],
        interner,
        sink,
    );
}

/// Exercises valid, invalid, named, `FILLER`, and out-of-bounds child items in `validate_main_program_using_params`.
///
/// # Arguments
///
/// * `proc_div` - Parsed [`coblang_syntax::ast::ProcedureDivision`].
/// * `sc` - Unit [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `child_syms` - `(c0_sym, c1_sym)` child symbols.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `DigitCount` construction fails.
fn exercise_main_using_child_combinations(
    proc_div: &coblang_syntax::ast::ProcedureDivision,
    sc: ScopeId,
    symtab: &SymbolTable,
    child_syms: (SymbolId, SymbolId),
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    let (c0_sym, c1_sym) = child_syms;
    let grp_ty = HirType::Group {
        static_byte_len: 12,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let scalar_items = vec![mk_item(0, None, grp_ty.clone(), Vec::new())];
    validate_main_program_using_params(
        ProgramEntryRole::ExecutableMain,
        proc_div,
        sc,
        symtab,
        &scalar_items,
        interner,
        sink,
    );

    let mut dangling_grp = mk_item(0, None, grp_ty.clone(), Vec::new());
    dangling_grp.children = vec![DataItemId::new(50), DataItemId::new(51)];
    validate_main_program_using_params(
        ProgramEntryRole::ExecutableMain,
        proc_div,
        sc,
        symtab,
        &[dangling_grp],
        interner,
        sink,
    );

    let ok_c0 = mk_item(
        1,
        Some(c0_sym),
        HirType::BinaryInt {
            byte_width: 2,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::BigEndian,
            trunc: TruncationPolicy::TruncateToPic,
        },
        Vec::new(),
    );
    let ok_c1 = mk_item(
        2,
        Some(c1_sym),
        HirType::Alphanumeric {
            byte_len: 10,
            justified: JustifiedSpec::Left,
        },
        Vec::new(),
    );
    let mut ok_grp = mk_item(0, None, grp_ty, Vec::new());
    ok_grp.children = vec![DataItemId::new(1), DataItemId::new(2)];
    validate_main_program_using_params(
        ProgramEntryRole::ExecutableMain,
        proc_div,
        sc,
        symtab,
        &[ok_grp.clone(), ok_c0, ok_c1],
        interner,
        sink,
    );

    for (nm0, nm1) in [(Some(c0_sym), Some(c1_sym)), (None, None)] {
        let bad_c0 = mk_item(1, nm0, HirType::Pointer, Vec::new());
        let bad_c1 = mk_item(2, nm1, HirType::Pointer, Vec::new());
        validate_main_program_using_params(
            ProgramEntryRole::ExecutableMain,
            proc_div,
            sc,
            symtab,
            &[ok_grp.clone(), bad_c0, bad_c1],
            interner,
            sink,
        );
    }
    Ok(())
}

/// Exercises all four statement-location branches and the empty fallback of `first_proc_division_stmt_span`.
///
/// # Arguments
///
/// * `p_sym` - Parameter symbol ID.
/// * `sc` - Unit [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails.
fn exercise_proc_stmt_span_shapes(
    p_sym: SymbolId,
    sc: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    let snippets = [
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S1.\nPROCEDURE DIVISION.\nP1.\n    CONTINUE.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S2.\nPROCEDURE DIVISION.\nSEC1 SECTION.\n    CONTINUE.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S3.\nPROCEDURE DIVISION.\nSEC1 SECTION.\nP1.\n    CONTINUE.\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. S4.\nPROCEDURE DIVISION.\nP1.\nSEC1 SECTION.\nP2.\n",
    ];
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    for snippet in snippets {
        let mut sm = SourceMap::new();
        let mut loc_sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let pp = preprocess_source_file(
            "sp.cob",
            Path::new("."),
            snippet,
            &pp_cfg,
            &mut sm,
            &mut loc_sink,
        )?;
        let mut loc_int = SymbolInterner::new();
        let grp = parse_preprocessed_unit(&pp, &dcfg, &mut loc_int, &mut loc_sink)?;
        if let Some(CompilationUnit::Program(mut p)) = grp.units.into_iter().next() {
            p.procedure.span = None;
            p.procedure.header.using_params.push(UsingParam {
                mode: PassingMode::ByReference,
                optionality: ParamOptionality::Required,
                name: p_sym,
                span: sp(),
            });
            validate_main_program_using_params(
                ProgramEntryRole::ExecutableMain,
                &p.procedure,
                sc,
                symtab,
                &[],
                interner,
                sink,
            );
        }
    }
    Ok(())
}

/// Exercises `SET ... TO ADDRESS OF` subscript and reference-modification validation for unresolved symbols.
///
/// # Arguments
///
/// * `syms` - `(s_arr, s_fh, s_one)` symbols.
/// * `sub1` - Subscript item `1`.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn exercise_set_address_of_sub_and_refmod(
    syms: (SymbolId, SymbolId, SymbolId),
    sub1: SubscriptItem,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (s_arr, s_fh, s_one) = syms;
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let ptr_targets = vec![mk_dref(s_arr, Vec::new(), None, DataRefModifier::Plain)];
    let rm = RefModSpec {
        offset: Box::new(Expr::Literal {
            atom: ValueAtom::Integer(s_one),
            span: sp(),
        }),
        length: None,
        span: sp(),
    };
    for rhs_dref in [
        mk_dref(s_fh, vec![sub1], None, DataRefModifier::AddressOf),
        mk_dref(s_fh, Vec::new(), Some(rm), DataRefModifier::AddressOf),
    ] {
        validate_set_action(
            &SetAction::ToValue {
                targets: ptr_targets.clone(),
                value: Expr::Data(rhs_dref),
            },
            sc,
            &[],
            &symtab,
            interner,
            sink,
        );
    }
}

/// Exercises `validate_move_numeric_size_and_sign` place integer-digit overflow, unresolvable `SymbolId`,
/// negative scale, fractional-only literal, and significant-digit overflow.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `DigitCount` or `ScaleFactor` construction fails.
fn exercise_move_numeric_size_direct_edges(
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    let z2 = HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let z4 = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let src_pl = HirExpr::Place(HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: z4,
        check_mask: ExceptionCheckMask::NONE,
        span: sp(),
    });
    validate_move_numeric_size_and_sign(&src_pl, &z2, interner, sp(), sink);

    let s_five = interner.intern("5")?;
    let s_9999 = interner.intern("9999")?;
    for (txt, sc) in [
        (SymbolId::new(999_888), 0_i16),
        (s_five, -2),
        (s_five, 2),
        (s_9999, 0),
    ] {
        validate_move_numeric_size_and_sign(
            &HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: txt,
                    scale: ScaleFactor::try_new(sc)?,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: sp(),
            },
            &z2,
            interner,
            sp(),
            sink,
        );
    }
    Ok(())
}

/// Compiles COBOL and synthetic `MOVE` / `SET 88` scenarios covering `MOVE 0` typing notes, ACU figurative moves,
///
/// `move-noninteger-to-alphanumeric: ok`, `NumericEdited` figurative move, and `SET cond-88 TO TRUE` truncation.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails.
fn exercise_dialect_move_and_set_88_e2e() -> Result<()> {
    let acu_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. ACU-MV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-NUM PIC 9(4).
01 WS-X PIC X(4).
   88 X-LONG VALUE "ABCDEF".
PROCEDURE DIVISION.
    MOVE SPACE TO WS-NUM.
    MOVE QUOTE TO WS-NUM.
    MOVE 0 TO WS-X.
    SET X-LONG TO TRUE.
    STOP RUN.
"#;
    let _ignored = compile_with_cfg(acu_src, &DialectConfig::for_dialect(Dialect::Acu))?;

    let mut gnu_ok = DialectConfig::for_dialect(Dialect::Gnu);
    gnu_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MoveNonintegerToAlphanumeric,
        FeatureDisposition::Ok,
    );
    let gnu_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. GNU-MV.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X PIC X(4).
01 WS-ED PIC Z(4).
01 WS-NUM PIC 9(4).
01 WS-PTR USAGE POINTER.
01 WS-TBL.
   05 WS-EL PIC X OCCURS 2 INDEXED BY IDX-1.
PROCEDURE DIVISION.
    MOVE 1.5 TO WS-X.
    MOVE HIGH-VALUE TO WS-ED.
    MOVE QUOTE TO WS-NUM.
    MOVE ALL "A" TO WS-NUM.
    MOVE ALL "9" TO WS-NUM.
    MOVE SPACE TO WS-X.
    MOVE ZERO TO IDX-1.
    MOVE IDX-1 TO WS-NUM.
    MOVE WS-NUM TO IDX-1.
    MOVE IDX-1 TO WS-PTR.
    STOP RUN.
"#;
    let _ignored = compile_with_cfg(gnu_src, &gnu_ok)?;
    let _ignored = compile_with_cfg(gnu_src, &DialectConfig::for_dialect(Dialect::MicroFocus))?;
    let mut c23_warn = DialectConfig::for_dialect(Dialect::Cobol2023);
    c23_warn.screen_conflict_policy = ScreenConflictPolicy::RelaxedWarning;
    c23_warn.profile_name = String::from("rm-strict");
    let _ignored = compile_with_cfg(gnu_src, &c23_warn)?;
    let _ignored = compile_with_cfg(gnu_src, &DialectConfig::for_dialect(Dialect::Cobol2023))?;
    exercise_uninterned_move_zero_and_blank()
}

/// Exercises `MOVE 0` and `MOVE <blank>` onto an uninterned destination symbol in `lower_compilation_group`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing or parsing fails.
fn exercise_uninterned_move_zero_and_blank() -> Result<()> {
    let mem = InMemoryCopybookResolver::new();
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 100);
    let pp = preprocess_source_file(
        "unint.cob",
        Path::new("."),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. U1.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-X PIC X(4).\nPROCEDURE DIVISION.\n    MOVE 0 TO WS-X\n    MOVE 1 TO WS-X.\n",
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let mut grp = parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink)?;
    let s_blank = interner.intern("   ")?;
    let bogus = SymbolId::new(888_888);
    if let Some(CompilationUnit::Program(p)) = grp.units.first_mut() {
        if let Some(de) = p.data.working_storage.first_mut() {
            de.name = coblang_syntax::ast::DataEntryName::Named(bogus);
        }
        for sent in &mut p.procedure.initial_sentences {
            if let Some(Stmt::Move { targets, .. }) = sent.statements.first_mut()
                && let Some(t0) = targets.first_mut()
            {
                t0.name.base = bogus;
            }
            if let Some(Stmt::Move {
                source, targets, ..
            }) = sent.statements.get_mut(1)
            {
                *source = Expr::Literal {
                    atom: ValueAtom::Integer(s_blank),
                    span: sp(),
                };
                if let Some(t0) = targets.first_mut() {
                    t0.name.base = bogus;
                }
            }
        }
    }
    let _ignored = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink);
    Ok(())
}

/// Builds the [`HirDataItem`] fixture for static `LENGTH`/`BYTE-LENGTH` condition tests.
///
/// # Arguments
///
/// * `s_x` - Alphanumeric item symbol.
/// * `s_nat` - National item symbol.
/// * `s_odo` - Dynamic-ODO group symbol.
/// * `s_arr` - Table item symbol.
fn build_condition_test_items(
    s_x: SymbolId,
    s_nat: SymbolId,
    s_odo: SymbolId,
    s_arr: SymbolId,
) -> Vec<HirDataItem> {
    vec![
        mk_item(
            0,
            Some(s_x),
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Left,
            },
            Vec::new(),
        ),
        mk_item(
            1,
            Some(s_nat),
            HirType::National {
                char_len: 3,
                justified: JustifiedSpec::Left,
            },
            Vec::new(),
        ),
        mk_item(
            2,
            Some(s_odo),
            HirType::Group {
                static_byte_len: 8,
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
            },
            Vec::new(),
        ),
        mk_item(
            3,
            Some(s_arr),
            HirType::Alphanumeric {
                byte_len: 2,
                justified: JustifiedSpec::Left,
            },
            vec![HirOccursDim {
                min: 1,
                max: 2,
                element_byte_stride: 2,
                depending_on: None,
                keys: Vec::new(),
                indexed_by: Vec::new(),
            }],
        ),
    ]
}

/// Evaluates static `FUNCTION LENGTH`/`BYTE-LENGTH`, `BitNot`, string constants, and negated relationals.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `syms` - Array of interned test symbols.
/// * `interner` - Symbol interner.
fn run_static_fn_and_rel_conditions(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    syms: [SymbolId; 9],
    interner: &SymbolInterner,
) {
    let [_, _, _, _, _, _, s_k_int, _, s_five] = syms;
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 300);

    let int5 = Expr::Literal {
        atom: ValueAtom::Integer(s_five),
        span: sp(),
    };
    let bitnot5 = Expr::Unary {
        op: UnaryOp::BitNot,
        operand: Box::new(int5.clone()),
        span: sp(),
    };
    let bin_obj = Expr::Binary {
        op: BinaryOp::Add,
        lhs: Box::new(bitnot5),
        rhs: Box::new(Expr::Data(mk_dref(
            s_k_int,
            Vec::new(),
            None,
            DataRefModifier::Plain,
        ))),
        span: sp(),
    };
    let other_file_span = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(50),
        ByteLength::new(10),
        ExpansionId::ROOT,
    );
    let wider_span = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(80),
        ExpansionId::ROOT,
    );
    for r_sp in [other_file_span, sp(), wider_span] {
        let cond = Condition::Relation {
            subject: int5.clone(),
            op: RelOp::Eq,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Positive,
                op: None,
                object: bin_obj.clone(),
                span: sp(),
            },
            span: r_sp,
        };
        validate_condition_diagnostics(&cond, sc, symtab, items, &[], interner, &mut sink);
        validate_condition_diagnostics_with_folding(
            &cond,
            (sc, symtab),
            items,
            &[],
            ConstantFoldingMode::Disabled,
            interner,
            &mut sink,
        );
    }
    for bop in [BinaryOp::Mul, BinaryOp::Div, BinaryOp::Pow] {
        let b_e = Expr::Binary {
            op: bop,
            lhs: Box::new(int5.clone()),
            rhs: Box::new(int5.clone()),
            span: sp(),
        };
        validate_condition_diagnostics(
            &Condition::Relation {
                subject: b_e,
                op: RelOp::Eq,
                rhs: AbbrevRhs::Leaf {
                    negated: NegationMode::Positive,
                    op: None,
                    object: int5.clone(),
                    span: sp(),
                },
                span: sp(),
            },
            sc,
            symtab,
            items,
            &[],
            interner,
            &mut sink,
        );
    }

    run_static_fn_length_cases(sc, symtab, items, syms, interner, &mut sink);
}

/// Evaluates `FUNCTION LENGTH`/`BYTE-LENGTH` argument shapes, string constants, and negated relational operators.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `syms` - Array of interned test symbols.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn run_static_fn_length_cases(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    syms: [SymbolId; 9],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let [
        fn_char_len,
        fn_byte_len,
        s_x,
        s_nat,
        s_odo,
        s_arr,
        s_k_int,
        s_k_str,
        s_five,
    ] = syms;
    let int5 = Expr::Literal {
        atom: ValueAtom::Integer(s_five),
        span: sp(),
    };
    let dref_e = |s: SymbolId| {
        SubscriptItem::Expr(Expr::Data(mk_dref(
            s,
            Vec::new(),
            None,
            DataRefModifier::Plain,
        )))
    };
    let rm = RefModSpec {
        offset: Box::new(int5.clone()),
        length: None,
        span: sp(),
    };
    let fn_calls = [
        (fn_char_len, vec![dref_e(s_x)]),
        (fn_char_len, vec![dref_e(s_nat)]),
        (fn_byte_len, vec![dref_e(s_nat)]),
        (fn_char_len, vec![dref_e(s_odo)]),
        (fn_char_len, vec![dref_e(s_arr)]),
        (fn_char_len, vec![dref_e(SymbolId::new(777_777))]),
        (fn_char_len, vec![dref_e(SymbolId::new(777_778))]),
        (SymbolId::new(777_779), vec![dref_e(s_x)]),
        (s_k_int, vec![dref_e(s_x)]),
        (
            fn_char_len,
            vec![SubscriptItem::Expr(Expr::Data(mk_dref(
                s_x,
                vec![SubscriptItem::Expr(int5.clone())],
                None,
                DataRefModifier::Plain,
            )))],
        ),
        (
            fn_char_len,
            vec![SubscriptItem::Expr(Expr::Data(mk_dref(
                s_x,
                Vec::new(),
                Some(rm),
                DataRefModifier::Plain,
            )))],
        ),
        (fn_char_len, vec![SubscriptItem::Expr(int5.clone())]),
    ];
    for (fname, fargs) in fn_calls {
        let fc = Expr::FunctionCall {
            name: fname,
            syntax: FunctionCallSyntax::ExplicitKeyword,
            args: fargs,
            refmod: None,
            span: sp(),
        };
        let cond = Condition::Relation {
            subject: fc,
            op: RelOp::Eq,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Positive,
                op: None,
                object: int5.clone(),
                span: sp(),
            },
            span: sp(),
        };
        validate_condition_diagnostics(&cond, sc, symtab, items, &[], interner, sink);
        validate_condition_diagnostics_with_folding(
            &cond,
            (sc, symtab),
            items,
            &[],
            ConstantFoldingMode::Disabled,
            interner,
            sink,
        );
    }
    run_static_string_and_negated_rel_cases(
        sc,
        symtab,
        items,
        (s_arr, s_k_str, s_x),
        &int5,
        interner,
        sink,
    );
}

/// Evaluates static string-constant comparisons and negated relational operators.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `syms` - `(s_arr, s_k_str, s_x)` symbols.
/// * `int5` - Integer `5` literal expression.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn run_static_string_and_negated_rel_cases(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    syms: (SymbolId, SymbolId, SymbolId),
    int5: &Expr,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (s_arr, s_k_str, s_x) = syms;
    let sub_dref = Expr::Data(mk_dref(
        s_arr,
        vec![SubscriptItem::Expr(int5.clone())],
        None,
        DataRefModifier::Plain,
    ));
    let k_str_e = Expr::Data(mk_dref(s_k_str, Vec::new(), None, DataRefModifier::Plain));
    for (lhs_s, rhs_s, op) in [
        (k_str_e.clone(), k_str_e.clone(), RelOp::Eq),
        (k_str_e.clone(), k_str_e.clone(), RelOp::Ne),
        (k_str_e.clone(), sub_dref.clone(), RelOp::Eq),
        (int5.clone(), sub_dref, RelOp::Eq),
    ] {
        let c = Condition::Relation {
            subject: lhs_s,
            op,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Positive,
                op: None,
                object: rhs_s,
                span: sp(),
            },
            span: sp(),
        };
        validate_condition_diagnostics(&c, sc, symtab, items, &[], interner, sink);
    }
    for op in [
        RelOp::Eq,
        RelOp::Ne,
        RelOp::Lt,
        RelOp::Le,
        RelOp::Gt,
        RelOp::Ge,
    ] {
        let cond = Condition::Relation {
            subject: k_str_e.clone(),
            op,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Negated,
                op: None,
                object: Expr::Data(mk_dref(s_x, Vec::new(), None, DataRefModifier::Plain)),
                span: sp(),
            },
            span: sp(),
        };
        validate_condition_diagnostics(&cond, sc, symtab, items, &[], interner, sink);
    }
}

/// Constructs a `ZonedDecimal` [`HirDataItem`] with `(digits, scale, sign)`.
///
/// # Arguments
///
/// * `id` - Raw item ID.
/// * `sym` - Item symbol.
/// * `digits` - Total digit count.
/// * `scale` - Decimal scale.
/// * `sign` - [`NumericSignSpec`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `digits` or `scale` is out of range.
fn mk_zoned(
    id: u32,
    sym: SymbolId,
    digits: u8,
    scale: i16,
    sign: NumericSignSpec,
) -> Result<HirDataItem> {
    Ok(mk_item(
        id,
        Some(sym),
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(digits)?,
            scale: ScaleFactor::try_new(scale)?,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        Vec::new(),
    ))
}

/// Creates numeric and alphanumeric items + constants for relation diagnostic coverage.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `symtab` - Mutable [`SymbolTable`].
/// * `sc` - Active [`ScopeId`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or digit/scale creation fails.
fn setup_numeric_relation_fixture(
    interner: &mut SymbolInterner,
    symtab: &mut SymbolTable,
    sc: ScopeId,
) -> Result<(Vec<HirDataItem>, [SymbolId; 8])> {
    let s_uns = interner.intern("U-99")?;
    let s_sgn = interner.intern("S-99V9")?;
    let s_pscale = interner.intern("P-SCALED")?;
    let s_big = interner.intern("BIG-20")?;
    let s_frac10 = interner.intern("FRAC-10")?;
    let s_flt = interner.intern("FLT-UNS")?;
    let s_alpha = interner.intern("AL-4")?;
    let s_dangling = interner.intern("DANGLING-IT")?;

    let items = vec![
        mk_zoned(0, s_uns, 2, 0, NumericSignSpec::Unsigned)?,
        mk_item(
            1,
            Some(s_sgn),
            HirType::PackedDecimal {
                digits: DigitCount::try_new(3)?,
                scale: ScaleFactor::try_new(1)?,
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            Vec::new(),
        ),
        mk_zoned(2, s_pscale, 2, -2, NumericSignSpec::Unsigned)?,
        mk_zoned(3, s_big, 20, 0, NumericSignSpec::Unsigned)?,
        mk_zoned(4, s_frac10, 12, 10, NumericSignSpec::Unsigned)?,
        mk_item(
            5,
            Some(s_flt),
            HirType::BinaryInt {
                byte_width: 4,
                digits: DigitCount::try_new(9)?,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Vec::new(),
        ),
        mk_item(
            6,
            Some(s_alpha),
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Left,
            },
            Vec::new(),
        ),
    ];
    for (idx, &sym) in [s_uns, s_sgn, s_pscale, s_big, s_frac10, s_flt, s_alpha]
        .iter()
        .enumerate()
    {
        symtab.insert_symbol(
            sc,
            sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(u32::try_from(idx).unwrap_or(0))),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    symtab.insert_symbol(
        sc,
        s_dangling,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(999)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    Ok((
        items,
        [
            s_uns, s_sgn, s_pscale, s_big, s_frac10, s_flt, s_alpha, s_dangling,
        ],
    ))
}

/// Builds constant and literal [`Expr`] candidates for `eval_static_dec_const` and `parse_dec_const_str`.
///
/// # Arguments
///
/// * `local_st` - Mutable child [`SymbolTable`].
/// * `lsc` - Child [`ScopeId`].
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn build_dec_const_candidates(
    local_st: &mut SymbolTable,
    lsc: ScopeId,
    interner: &mut SymbolInterner,
) -> Result<Vec<Expr>> {
    let k_specs = [
        ("K-NEG-1", "15", 1_i16, HirDecimalSign::Negative),
        ("K-NEG-2", "-15", 0, HirDecimalSign::Negative),
        ("K-DOT", "1.25", 2, HirDecimalSign::UnsignedOrEmbedded),
        ("K-FRAC", "5", 3, HirDecimalSign::UnsignedOrEmbedded),
    ];
    let mut out = Vec::new();
    for (knm, ktxt, ksc, ksgn) in k_specs {
        let ksym = interner.intern(knm)?;
        let tsym = interner.intern(ktxt)?;
        local_st.insert_symbol(
            lsc,
            ksym,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                    text: tsym,
                    scale: ScaleFactor::try_new(ksc)?,
                    sign: ksgn,
                }),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        out.push(Expr::Data(mk_dref(
            ksym,
            Vec::new(),
            None,
            DataRefModifier::Plain,
        )));
    }
    let kz = interner.intern("K-ZERO")?;
    local_st.insert_symbol(
        lsc,
        kz,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Figurative(HirFigurative::Zero)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    out.push(Expr::Data(mk_dref(
        kz,
        Vec::new(),
        None,
        DataRefModifier::Plain,
    )));

    for raw_lit in [
        "   ",
        ".",
        ".5",
        "0.5",
        "12A",
        "12.3B",
        "12345678901234567890",
        "1.1234567891",
        "99",
        "-99.9",
        "9999",
        "-9999",
    ] {
        let lsym = interner.intern(raw_lit)?;
        out.push(Expr::Literal {
            atom: ValueAtom::Integer(lsym),
            span: sp(),
        });
    }
    append_dec_unary_and_binary_candidates(&mut out, interner)?;
    Ok(out)
}

/// Appends decimal, string, unary, and binary arithmetic constant expressions onto `out`.
///
/// # Arguments
///
/// * `out` - Output [`Expr`] vector.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn append_dec_unary_and_binary_candidates(
    out: &mut Vec<Expr>,
    interner: &mut SymbolInterner,
) -> Result<()> {
    let d_pos = interner.intern("125")?;
    let d_neg = interner.intern("-125")?;
    let d_tiny = interner.intern("5")?;
    for (dig, sc_n, lsign) in [
        (d_pos, 0_i16, LiteralSign::Positive),
        (d_pos, 2, LiteralSign::Negative),
        (d_neg, 2, LiteralSign::Negative),
        (d_tiny, 3, LiteralSign::Negative),
    ] {
        let dec_e = Expr::Literal {
            atom: ValueAtom::Decimal {
                digits: dig,
                scale: ScaleFactor::try_new(sc_n)?,
                sign: lsign,
            },
            span: sp(),
        };
        out.push(dec_e.clone());
        out.push(Expr::Unary {
            op: UnaryOp::Plus,
            operand: Box::new(dec_e.clone()),
            span: sp(),
        });
        out.push(Expr::Unary {
            op: UnaryOp::Minus,
            operand: Box::new(dec_e),
            span: sp(),
        });
    }
    let d_zero = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Zero),
        span: sp(),
    };
    let d15 = Expr::Literal {
        atom: ValueAtom::Decimal {
            digits: d_pos,
            scale: ScaleFactor::try_new(1)?,
            sign: LiteralSign::Positive,
        },
        span: sp(),
    };
    out.push(Expr::Unary {
        op: UnaryOp::Minus,
        operand: Box::new(d_zero.clone()),
        span: sp(),
    });
    out.push(Expr::Unary {
        op: UnaryOp::BitNot,
        operand: Box::new(d15.clone()),
        span: sp(),
    });
    for bytes in [b"15".to_vec(), Vec::new(), b"AB".to_vec()] {
        out.push(Expr::Literal {
            atom: ValueAtom::String {
                bytes,
                prefix: StringPrefix::Plain,
            },
            span: sp(),
        });
    }
    append_dec_binary_candidates(out, &d_zero, &d15, interner)
}

/// Appends binary arithmetic, figurative `Space`, and subscripted data candidates onto `out`.
///
/// # Arguments
///
/// * `out` - Output [`Expr`] vector.
/// * `d_zero` - Zero literal expression.
/// * `d15` - `1.5` decimal literal expression.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning fails.
fn append_dec_binary_candidates(
    out: &mut Vec<Expr>,
    d_zero: &Expr,
    d15: &Expr,
    interner: &mut SymbolInterner,
) -> Result<()> {
    for bop in [
        BinaryOp::Add,
        BinaryOp::Sub,
        BinaryOp::Mul,
        BinaryOp::Div,
        BinaryOp::Pow,
    ] {
        out.push(Expr::Binary {
            op: bop,
            lhs: Box::new(d15.clone()),
            rhs: Box::new(d15.clone()),
            span: sp(),
        });
    }
    let d_two = Expr::Literal {
        atom: ValueAtom::Decimal {
            digits: interner.intern("2")?,
            scale: ScaleFactor::ZERO,
            sign: LiteralSign::Positive,
        },
        span: sp(),
    };
    out.push(Expr::Binary {
        op: BinaryOp::Sub,
        lhs: Box::new(d_zero.clone()),
        rhs: Box::new(d_two),
        span: sp(),
    });
    out.push(Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Space),
        span: sp(),
    });
    let s_one = interner.intern("1")?;
    out.push(Expr::Data(mk_dref(
        s_one,
        vec![SubscriptItem::Expr(d_zero.clone())],
        None,
        DataRefModifier::Plain,
    )));
    out.push(Expr::Binary {
        op: BinaryOp::Sub,
        lhs: Box::new(d_zero.clone()),
        rhs: Box::new(d15.clone()),
        span: sp(),
    });
    out.push(Expr::Binary {
        op: BinaryOp::Div,
        lhs: Box::new(d15.clone()),
        rhs: Box::new(d_zero.clone()),
        span: sp(),
    });
    Ok(())
}

/// Exercises `eval_static_dec_const`, `parse_dec_const_str`, `format_scaled_9_to_dec_const`, and numeric relation bounds.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `syms` - Fixture symbol array.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn exercise_dec_const_and_numeric_bounds(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    syms: [SymbolId; 8],
    interner: &mut SymbolInterner,
) -> Result<()> {
    let [s_uns, s_sgn, s_pscale, s_big, s_frac10, _, _, s_dangling] = syms;
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 500);

    let mut local_st = SymbolTable::default();
    let psc = local_st.create_scope(None);
    for (idx, &sym) in [s_uns, s_sgn, s_pscale, s_big, s_frac10].iter().enumerate() {
        local_st.insert_symbol(
            psc,
            sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(u32::try_from(idx).unwrap_or(0))),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Global,
            },
        );
    }
    local_st.insert_symbol(
        psc,
        s_dangling,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(DataItemId::new(999)),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Global,
        },
    );
    let lsc = local_st.create_scope(Some(psc));
    _ = (sc, symtab);
    let const_exprs = build_dec_const_candidates(&mut local_st, lsc, interner)?;

    for lhs_sym in [s_uns, s_sgn, s_pscale, s_big, s_frac10, s_dangling] {
        let lhs = Expr::Data(mk_dref(lhs_sym, Vec::new(), None, DataRefModifier::Plain));
        for rhs_e in &const_exprs {
            for op in [
                RelOp::Eq,
                RelOp::Ne,
                RelOp::Lt,
                RelOp::Le,
                RelOp::Gt,
                RelOp::Ge,
            ] {
                let cond = Condition::Relation {
                    subject: lhs.clone(),
                    op,
                    rhs: AbbrevRhs::Leaf {
                        negated: NegationMode::Positive,
                        op: None,
                        object: rhs_e.clone(),
                        span: sp(),
                    },
                    span: sp(),
                };
                validate_condition_diagnostics(
                    &cond,
                    lsc,
                    &local_st,
                    items,
                    &[],
                    interner,
                    &mut sink,
                );
                validate_condition_diagnostics_with_folding(
                    &cond,
                    (lsc, &local_st),
                    items,
                    &[],
                    ConstantFoldingMode::Disabled,
                    interner,
                    &mut sink,
                );
            }
        }
    }
    let flipped = Condition::Relation {
        subject: Expr::Literal {
            atom: ValueAtom::Figurative(FigurativeValue::Zero),
            span: sp(),
        },
        op: RelOp::Gt,
        rhs: AbbrevRhs::Leaf {
            negated: NegationMode::Positive,
            op: None,
            object: Expr::Data(mk_dref(s_uns, Vec::new(), None, DataRefModifier::Plain)),
            span: sp(),
        },
        span: sp(),
    };
    validate_condition_diagnostics(&flipped, lsc, &local_st, items, &[], interner, &mut sink);
    Ok(())
}

/// Exercises `0 > unsigned` (`check_unsigned_zero_relation`), `SignCheck`, `ConditionRef`, and literal lengths.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `syms` - Fixture symbol array.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn exercise_unsigned_zero_and_alpha_lengths(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    syms: [SymbolId; 8],
    interner: &mut SymbolInterner,
) -> Result<()> {
    let [s_uns, s_sgn, _, _, _, s_flt, s_alpha, _] = syms;
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 300);

    let zero_e = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Zero),
        span: sp(),
    };
    let flt_uns = Expr::Data(mk_dref(s_flt, Vec::new(), None, DataRefModifier::Plain));
    for (l, r, op) in [
        (zero_e.clone(), flt_uns.clone(), RelOp::Gt),
        (zero_e.clone(), flt_uns.clone(), RelOp::Eq),
        (flt_uns, zero_e, RelOp::Lt),
    ] {
        let cond = Condition::Relation {
            subject: l,
            op,
            rhs: AbbrevRhs::Leaf {
                negated: NegationMode::Positive,
                op: None,
                object: r,
                span: sp(),
            },
            span: sp(),
        };
        validate_condition_diagnostics(&cond, sc, symtab, items, &[], interner, &mut sink);
    }

    exercise_alpha_cmp_literal_lengths(sc, symtab, items, s_alpha, interner, &mut sink)?;

    let s_two = interner.intern("2")?;
    for subj in [
        Expr::Literal {
            atom: ValueAtom::Integer(s_two),
            span: sp(),
        },
        Expr::Data(mk_dref(s_uns, Vec::new(), None, DataRefModifier::Plain)),
        Expr::Data(mk_dref(s_sgn, Vec::new(), None, DataRefModifier::Plain)),
    ] {
        let sign_cond = Condition::SignCheck {
            subject: subj,
            polarity: NegationMode::Positive,
            sign: SignCheckKind::Negative,
            span: sp(),
        };
        validate_condition_diagnostics(&sign_cond, sc, symtab, items, &[], interner, &mut sink);
    }

    let s_c88 = interner.intern("C88-FIG")?;
    let mut local_st = SymbolTable::default();
    let lsc = local_st.create_scope(None);
    local_st.insert_symbol(
        lsc,
        s_c88,
        SymbolCandidate {
            target: ResolvedSymbol::Condition88(0),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let conds_88 = vec![HirCondition88 {
        name: s_c88,
        parent_item: DataItemId::new(6),
        ranges: vec![(HirConstValue::Figurative(HirFigurative::Space), None)],
        false_value: None,
        span: sp(),
    }];
    validate_condition_diagnostics(
        &Condition::ConditionRef(mk_dref(s_c88, Vec::new(), None, DataRefModifier::Plain)),
        lsc,
        &local_st,
        items,
        &conds_88,
        interner,
        &mut sink,
    );
    _ = CorrespondingMode::Standard;
    Ok(())
}

/// Exercises `extract_alpha_cmp_lit_bytes` and `check_relation_literal_length` across plain and refmod items.
///
/// # Arguments
///
/// * `sc` - Active [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Fixture [`HirDataItem`] slice.
/// * `s_alpha` - Alphanumeric item symbol.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning or scale creation fails.
fn exercise_alpha_cmp_literal_lengths(
    sc: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    s_alpha: SymbolId,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    let s_zero = interner.intern("0")?;
    let s_ten = interner.intern("10")?;
    let s_two = interner.intern("2")?;
    let s_12345 = interner.intern("12345")?;
    let s_neg12345 = interner.intern("-12345")?;
    let s_five = interner.intern("5")?;
    let alpha_zero_rm = Expr::Data(mk_dref(
        s_alpha,
        Vec::new(),
        Some(RefModSpec {
            offset: Box::new(Expr::Literal {
                atom: ValueAtom::Integer(s_zero),
                span: sp(),
            }),
            length: Some(Box::new(Expr::Literal {
                atom: ValueAtom::Integer(s_two),
                span: sp(),
            })),
            span: sp(),
        }),
        DataRefModifier::Plain,
    ));
    let alpha_oob_rm = Expr::Data(mk_dref(
        s_alpha,
        Vec::new(),
        Some(RefModSpec {
            offset: Box::new(Expr::Literal {
                atom: ValueAtom::Integer(s_ten),
                span: sp(),
            }),
            length: Some(Box::new(Expr::Literal {
                atom: ValueAtom::Integer(s_two),
                span: sp(),
            })),
            span: sp(),
        }),
        DataRefModifier::Plain,
    ));
    let alpha_plain = Expr::Data(mk_dref(s_alpha, Vec::new(), None, DataRefModifier::Plain));
    let alpha_unresolved = Expr::Data(mk_dref(
        SymbolId::new(999_777),
        Vec::new(),
        None,
        DataRefModifier::Plain,
    ));

    let lit_candidates = [
        Expr::Literal {
            atom: ValueAtom::Decimal {
                digits: s_12345,
                scale: ScaleFactor::ZERO,
                sign: LiteralSign::Negative,
            },
            span: sp(),
        },
        Expr::Literal {
            atom: ValueAtom::Decimal {
                digits: s_neg12345,
                scale: ScaleFactor::try_new(2)?,
                sign: LiteralSign::Negative,
            },
            span: sp(),
        },
        Expr::Literal {
            atom: ValueAtom::Decimal {
                digits: s_five,
                scale: ScaleFactor::try_new(5)?,
                sign: LiteralSign::Positive,
            },
            span: sp(),
        },
    ];
    for lhs in [alpha_plain, alpha_zero_rm, alpha_oob_rm, alpha_unresolved] {
        for lit in &lit_candidates {
            for op in [RelOp::Eq, RelOp::Ne, RelOp::Lt] {
                let cond = Condition::Relation {
                    subject: lhs.clone(),
                    op,
                    rhs: AbbrevRhs::Leaf {
                        negated: NegationMode::Positive,
                        op: None,
                        object: lit.clone(),
                        span: sp(),
                    },
                    span: sp(),
                };
                validate_condition_diagnostics(&cond, sc, symtab, items, &[], interner, sink);
            }
        }
    }
    Ok(())
}

/// Covers remaining gaps in `intrinsics.rs`: `program-prototypes` warning spans, `__ISO2023__` marker,
/// `SYSTEM-OFFSET` conflict vs `OMITTED`, and `BYTE-LENGTH` on an ODO subgroup.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning, CLI policy setup, or compilation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn intrinsics_remaining_branches_and_closures() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let unit_sym = interner.intern("MAIN-P")?;
    let prog_sym = interner.intern("EXT-P")?;
    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ProgramPrototypes,
        FeatureDisposition::Warning,
    );
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 100);
    let sn = SpecialNamesParagraph::default();
    let udfs = BTreeMap::new();
    let mut pkeys = BTreeSet::new();
    pkeys.insert(String::from("EXT-P"));

    let repo_with_term = RepositoryParagraph {
        programs: vec![(prog_sym, None, sp())],
        terminator_span: Some(sp()),
        ..RepositoryParagraph::default()
    };
    let repo_env = RepositoryBuildEnv {
        current_unit_name: unit_sym,
        is_function_unit: false,
        special_names: &sn,
        udf_sigs: &udfs,
        prog_keys: &pkeys,
        dialect: &dcfg,
    };
    let _ignored =
        build_unit_repository_scope(&repo_with_term, repo_env, &mut interner, &mut sink)?;

    let repo_no_term = RepositoryParagraph {
        programs: vec![(prog_sym, None, sp())],
        terminator_span: None,
        ..RepositoryParagraph::default()
    };
    let _ignored = build_unit_repository_scope(&repo_no_term, repo_env, &mut interner, &mut sink)?;
    assert!(sink.warning_count() >= 2);

    let iso_src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. INTR-ISO.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-STR VALUE "  HI  ".
01 WS-N PIC 9(8)V9(4) VALUE 4.
01 WS-STR PIC X(40).
01 WS-LEN PIC 9(4).
01 MIX-GRP.
   05 CNT PIC 9(2) VALUE 2.
   05 SUB-NAT-PREF.
      10 PREF-SCALAR PIC X(2).
      10 PREF-FIXED PIC X(2) OCCURS 2.
      10 CH-N PIC N(2) OCCURS 1 TO 3 DEPENDING ON CNT.
   05 SUB-MIX.
      10 CH-X PIC X(2) OCCURS 1 TO 3 DEPENDING ON CNT.
      10 CH-N2 PIC N(2) OCCURS 1 TO 3 DEPENDING ON CNT.
PROCEDURE DIVISION.
    COMPUTE WS-N = FUNCTION SQRT(WS-N).
    MOVE FUNCTION HEX-OF(K-STR) TO WS-STR.
    MOVE FUNCTION TRIM(K-STR) TO WS-STR.
    MOVE FUNCTION LENGTH(SUB-NAT-PREF) TO WS-LEN.
    MOVE FUNCTION LENGTH(SUB-MIX) TO WS-LEN.
    MOVE FUNCTION FORMATTED-TIME("hhmmss+hhmm" 3600 OMITTED SYSTEM-OFFSET) TO WS-STR.
    MOVE FUNCTION FORMATTED-TIME("hhmmss+hhmm" 3600 60 SYSTEM-OFFSET) TO WS-STR.
    STOP RUN.
"#;
    let (_, iso_sink) = compile_with_cfg(iso_src, &DialectConfig::for_dialect(Dialect::Cobol2023))?;
    assert!(iso_sink.has_errors());

    let gnu_odo_bl = r"IDENTIFICATION DIVISION.
PROGRAM-ID. INTR-BL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OUTER-G.
   05 CNT PIC 9(2) VALUE 2.
   05 SUB-G OCCURS 1 TO 3 DEPENDING ON CNT.
      10 LEAF-X PIC X(4).
01 WS-LEN PIC 9(4).
PROCEDURE DIVISION.
    MOVE FUNCTION BYTE-LENGTH(SUB-G) TO WS-LEN.
    STOP RUN.
";
    let (_, gnu_sink) = compile_with_cfg(gnu_odo_bl, &DialectConfig::for_dialect(Dialect::Gnu))?;
    assert!(!gnu_sink.has_errors());
    Ok(())
}
