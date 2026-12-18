//! Exhaustive function, line, and branch coverage suite for `intrinsics.rs`, `special_names_hir.rs`, `picture.rs`, `symbols.rs`, and `typecheck.rs`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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

/// Covers remaining gaps in `special_names_hir.rs`: non-ACU letter switch index, `rsplit_once('-')` switch index,
///
/// `NATIONAL COLLATING SEQUENCE`, `AlphabetDecl` mismatched literal domains, duplicate `ON`/`OFF` switch clauses,
/// and repeated unknown device deduplication.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or warning policy setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn special_names_hir_remaining_lines_and_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_sw_b = interner.intern("SWITCH-B")?;
    let s_cust_5 = interner.intern("CUSTOM-5")?;
    let s_cust_bad = interner.intern("CUSTOM-XYZ")?;
    let s_a1 = interner.intern("ALPHA-1")?;
    let s_a2 = interner.intern("ALPHA-2")?;
    let s_a3 = interner.intern("ALPHA-3")?;
    let s_sw0 = interner.intern("SWITCH-0")?;
    let s_not_res = interner.intern("NOT-RES-DEV")?;
    let s_unk_dev = interner.intern("TOTALLY-UNKNOWN-DEV")?;

    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.explicit_reserved_words
        .insert(String::from("SWITCH-B"));
    dcfg.explicit_reserved_words
        .insert(String::from("CUSTOM-5"));
    dcfg.explicit_reserved_words
        .insert(String::from("CUSTOM-XYZ"));
    dcfg.explicit_not_reserved_words
        .insert(String::from("NOT-RES-DEV"));

    let mut env = EnvironmentDivision::default();
    env.configuration.national_collating_spans.push(sp());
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
    let lowered = build_special_names_tables_with_dialect(&env, &dcfg, &interner);
    assert_eq!(lowered.switches.len(), 3);

    env.configuration.special_names.alphabets = vec![
        AlphabetDecl {
            name: s_a1,
            domain: AlphabetDomain::Alphanumeric,
            mismatched_literal_span: Some(sp()),
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
        AlphabetDecl {
            name: s_a2,
            domain: AlphabetDomain::National,
            mismatched_literal_span: Some(sp()),
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
        AlphabetDecl {
            name: s_a3,
            domain: AlphabetDomain::National,
            mismatched_literal_span: None,
            kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
            span: sp(),
        },
    ];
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
    let scope = symtab.create_scope(None);
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 100);
    let sn_env = SpecialNamesCheckEnv {
        scope,
        symtab: &symtab,
        dialect: &dcfg,
        interner: &interner,
    };
    validate_special_names_division(&env, &[], &[], sn_env, &mut sink);
    assert!(sink.warning_count() >= 1);
    assert!(sink.error_count() >= 4);

    for dev in [s_not_res, s_unk_dev] {
        validate_accept_display_device(
            dev,
            DeviceIoDirection::AcceptInput,
            sp(),
            sn_env,
            &mut sink,
        );
        validate_accept_display_device(
            dev,
            DeviceIoDirection::AcceptInput,
            sp(),
            sn_env,
            &mut sink,
        );
    }
    Ok(())
}

/// Covers remaining gaps in `picture.rs`: empty `sign_str`, `PictureContext::from_special_names` fallbacks and
///
/// 9-currency overflow, multi-currency conflict, `"B@99"` multi-byte fixed currency after insertion, and `ibmcomp`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn picture_currency_and_ibmcomp_branches() -> Result<()> {
    let empty_cur = CurrencySymbolEntry::from_symbol_and_str('@', "");
    assert_eq!(empty_cur.active_bytes(), b"@");

    let mut interner = SymbolInterner::new();
    let s_eur = interner.intern("EUR")?;
    let mut sn_fallback = SpecialNamesParagraph::default();
    sn_fallback.currency_signs.push(CurrencySignSpec {
        sign_literal: SymbolId::new(999_999),
        picture_symbol: None,
        picture_symbol_span: None,
        span: sp(),
    });
    sn_fallback.currency_signs.push(CurrencySignSpec {
        sign_literal: s_eur,
        picture_symbol: None,
        picture_symbol_span: None,
        span: sp(),
    });
    let mut sn_only_multi = SpecialNamesParagraph::default();
    sn_only_multi.currency_signs.push(CurrencySignSpec {
        sign_literal: s_eur,
        picture_symbol: None,
        picture_symbol_span: None,
        span: sp(),
    });
    let ctx_fallback = PictureContext::from_special_names(&sn_fallback, &interner);
    assert_eq!(ctx_fallback.currency_count, 0);
    let ctx_multi_only = PictureContext::from_special_names(&sn_only_multi, &interner);
    assert_eq!(ctx_multi_only.currency_symbol, 'E');

    let mut sn_nine = SpecialNamesParagraph::default();
    for ch in ["$", "@", "#", "%", "&", "!", "?", "~", "^"] {
        let sym = interner.intern(ch)?;
        sn_nine.currency_signs.push(CurrencySignSpec {
            sign_literal: sym,
            picture_symbol: Some(sym),
            picture_symbol_span: None,
            span: sp(),
        });
    }
    let s_at = interner.intern("@")?;
    sn_nine.currency_signs.insert(
        0,
        CurrencySignSpec {
            sign_literal: s_eur,
            picture_symbol: Some(s_at),
            picture_symbol_span: None,
            span: sp(),
        },
    );
    let ctx_eight = PictureContext::from_special_names(&sn_nine, &interner);
    assert_eq!(ctx_eight.currency_count, 8);

    let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Ibmcomp,
        FeatureDisposition::Ok,
    );
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let _ignored = parse_picture_string("$@99", sp(), ctx_eight, &dcfg, &mut sink);
    let _ignored = parse_picture_string("B@99", sp(), ctx_eight, &dcfg, &mut sink);
    let _ignored = parse_picture_string("@@9", sp(), ctx_eight, &dcfg, &mut sink);
    let _ignored = parse_picture_string("$$9", sp(), PictureContext::default(), &dcfg, &mut sink);
    assert!(sink.error_count() >= 2);

    let clauses = ElementaryClauses {
        raw_pic: Some(("9(4)", sp())),
        entry_span: sp(),
        pic_ctx: PictureContext::default(),
        usage: Some(&UsageKind::Binary),
        sign_clause: None,
        justified: JustificationMode::StandardLeft,
        blank_zero: BlankWhenZeroMode::Normal,
    };
    let mut s_bin = DiagnosticSink::new(WarningPolicy::new(), 20);
    let ty_bin = compile_elementary_type(&clauses, &dcfg, &mut s_bin);
    assert!(matches!(ty_bin, HirType::BinaryInt { byte_width: 2, .. }));
    Ok(())
}

/// Covers remaining `PICTURE L` validation branches in `picture.rs` (`Warning`, `Error`, `Ok`, misplaced `L`,
/// digit-slot `L9`, non-DISPLAY `LX`, and `'L'` as currency symbol).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn picture_variable_length_l_all_branches() {
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");

    for disp_opt in [
        None,
        Some(FeatureDisposition::Warning),
        Some(FeatureDisposition::Error),
    ] {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        if let Some(d) = disp_opt {
            dcfg.feature_rules
                .insert(coblang_diag::FeatureRuleKey::PictureL, d);
        }
        for (pic, usage_opt) in [
            ("LX(4)", None),
            ("LX(4)", Some(&UsageKind::Display)),
            ("LX(4)", Some(&UsageKind::CompX)),
            ("XL", None),
            ("9L", None),
            ("L9", None),
        ] {
            let clauses = ElementaryClauses {
                raw_pic: Some((pic, sp())),
                entry_span: sp(),
                pic_ctx: PictureContext::default(),
                usage: usage_opt,
                sign_clause: None,
                justified: JustificationMode::StandardLeft,
                blank_zero: BlankWhenZeroMode::Normal,
            };
            let mut sink = DiagnosticSink::new(pol.clone(), 50);
            let _ignored = compile_elementary_type(&clauses, &dcfg, &mut sink);
        }
    }

    let cur_l_ctx = PictureContext {
        decimal_point: DecimalPointKind::Period,
        currency_symbol: 'L',
        currencies: [CurrencySymbolEntry::from_symbol_and_str('L', "L"); 8],
        currency_count: 1,
    };
    let mut sink_cur = DiagnosticSink::new(pol, 20);
    let parsed_cur = parse_picture_string(
        "L99",
        sp(),
        cur_l_ctx,
        &DialectConfig::for_dialect(Dialect::Cobol2023),
        &mut sink_cur,
    );
    assert!(!sink_cur.has_errors());
    assert_eq!(parsed_cur.display_len, 3);
}

/// Covers `symbols.rs` gaps in `in_ignored_branch`, `evict_synthesized_debug_item_group`, `__MISSING_IDENT`,
/// reserved-in-other-dialect undefined message, and duplicate `resolve_procedure` suppression.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or special-register injection fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn symbols_scope_eviction_and_ignored_branch_coverage() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_undef = interner.intern("UNDEF-IG")?;
    let s_missing = interner.intern("__MISSING_IDENT")?;
    let s_other_res = interner.intern("EXAMINE")?;
    let s_proc_miss = interner.intern("NO-SUCH-PARA")?;

    let mut symtab = SymbolTable::default();
    let parent = symtab.create_scope(None);
    let child = symtab.create_scope(Some(parent));
    let mut items = Vec::new();
    symtab.inject_special_registers(parent, &mut items, &mut interner)?;
    symtab.inject_special_registers(child, &mut items, &mut interner)?;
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

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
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
    assert!(sink.has_errors());
    Ok(())
}

/// Covers `symbols.rs` gaps in `validate_program_group_definitions` and `validate_procedure_section_redefinitions`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or symbol interning fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn symbols_program_and_section_redefinition_branches() -> Result<()> {
    let src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. TOP-COM IS COMMON.
END PROGRAM TOP-COM.
IDENTIFICATION DIVISION.
PROGRAM-ID. TOP-COM.
END PROGRAM TOP-COM.
IDENTIFICATION DIVISION.
PROGRAM-ID. SYNTH-PLACEHOLDER.
END PROGRAM SYNTH-PLACEHOLDER.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-P.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FILLER PIC X.
01 OUTER-P PIC X.
01 NEST-COL PIC X.
01 SYNTH-NEST-DATA PIC X.
PROCEDURE DIVISION.
OUTER-P.
    CONTINUE.
TOP-DUP.
    CONTINUE.
OUTER-P SECTION.
OUTER-P.
    CONTINUE.
SEC-A SECTION.
    CONTINUE.
SEC-A SECTION.
SEC-A.
    CONTINUE.
TOP-DUP SECTION.
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. NEST-COL.
END PROGRAM NEST-COL.
IDENTIFICATION DIVISION.
PROGRAM-ID. NEST-COL.
END PROGRAM NEST-COL.
IDENTIFICATION DIVISION.
PROGRAM-ID. SYNTH-NEST-PROG.
END PROGRAM SYNTH-NEST-PROG.
END PROGRAM OUTER-P.
";
    let mem = InMemoryCopybookResolver::new();
    let d_check = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut d_ignore = DialectConfig::for_dialect(Dialect::Cobol2023);
    d_ignore.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ProgramNameRedefinition,
        FeatureDisposition::Ignore,
    );
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d_check,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 200);
    let pp = preprocess_source_file("sym.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let mut group = parse_preprocessed_unit(&pp, &d_check, &mut interner, &mut sink)?;
    let s_synth_top = interner.intern("__SYNTH_TOP")?;
    let s_synth_nest = interner.intern("__SYNTH_NEST")?;
    patch_synthetic_program_ids(&mut group, s_synth_top, s_synth_nest, &interner, &mut sink);
    validate_program_group_definitions(&group, &d_check, &interner, &mut sink);
    validate_program_group_definitions(&group, &d_ignore, &interner, &mut sink);
    assert!(sink.error_count() >= 4);
    Ok(())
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

/// Covers `symbols.rs` gaps in `validate_main_program_using_params` and `first_proc_division_stmt_span`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or symbol interning fails.
#[test]
fn symbols_main_program_using_params_and_stmt_spans() -> Result<()> {
    let base_src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. MAIN-U.
DATA DIVISION.
LINKAGE SECTION.
01 P-GRP.
   05 C-LEN PIC S9(4) COMP.
   05 C-TXT PIC X(10).
PROCEDURE DIVISION USING P-GRP.
    STOP RUN.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let mem = InMemoryCopybookResolver::new();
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
    let mut sink = DiagnosticSink::new(pol, 200);
    let pp = preprocess_source_file(
        "mu.cob",
        Path::new("."),
        base_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink)?;
    let Some(CompilationUnit::Program(prog)) = group.units.first().cloned() else {
        return Ok(());
    };

    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let p_sym = interner.intern("P-GRP")?;
    let c0_sym = interner.intern("C-LEN")?;
    let c1_sym = interner.intern("C-TXT")?;

    exercise_main_using_roles_and_headers(
        &prog.procedure,
        sc,
        &mut symtab,
        p_sym,
        &interner,
        &mut sink,
    );
    exercise_main_using_child_combinations(
        &prog.procedure,
        sc,
        &symtab,
        (c0_sym, c1_sym),
        &interner,
        &mut sink,
    )?;
    exercise_proc_stmt_span_shapes(p_sym, sc, &symtab, &interner, &mut sink)?;
    Ok(())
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

/// Covers `typecheck.rs` gaps in `AllowPartialTableSlice` and `SET ... TO ADDRESS OF` subscript/refmod.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
#[test]
fn typecheck_partial_slice_and_set_address_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_arr = interner.intern("TBL")?;
    let s_one = interner.intern("1")?;
    let s_fh = interner.intern("FH--FCD")?;

    let dim = HirOccursDim {
        min: 1,
        max: 4,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let tbl2 = mk_item(
        0,
        Some(s_arr),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        vec![dim.clone(), dim.clone()],
    );
    let sub1 = SubscriptItem::Expr(Expr::Literal {
        atom: ValueAtom::Integer(s_one),
        span: sp(),
    });
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let _ignored = validate_subscripts_and_refmod_with_policy(
        &mk_dref(s_arr, vec![sub1.clone()], None, DataRefModifier::Plain),
        &tbl2,
        SubscriptArityPolicy::AllowPartialTableSlice,
        RelaxedSyntaxMode::Strict,
        &interner,
        &mut sink,
    );
    let _ignored = validate_subscripts_and_refmod_with_policy(
        &mk_dref(
            s_arr,
            vec![sub1.clone(), sub1.clone(), sub1.clone()],
            None,
            DataRefModifier::Plain,
        ),
        &tbl2,
        SubscriptArityPolicy::AllowPartialTableSlice,
        RelaxedSyntaxMode::Strict,
        &interner,
        &mut sink,
    );

    let s_z0 = interner.intern("0")?;
    let tbl1 = mk_item(
        1,
        Some(s_arr),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        vec![dim],
    );
    let sub0 = SubscriptItem::Expr(Expr::Literal {
        atom: ValueAtom::Integer(s_z0),
        span: sp(),
    });
    for mode in [RelaxedSyntaxMode::Relaxed, RelaxedSyntaxMode::Strict] {
        let _ignored = validate_subscripts_and_refmod_with_policy(
            &mk_dref(s_arr, Vec::new(), None, DataRefModifier::Plain),
            &tbl1,
            SubscriptArityPolicy::RequireAllSubscripts,
            mode,
            &interner,
            &mut sink,
        );
        let _ignored = validate_subscripts_and_refmod_with_policy(
            &mk_dref(s_arr, vec![sub0.clone()], None, DataRefModifier::Plain),
            &tbl1,
            SubscriptArityPolicy::RequireAllSubscripts,
            mode,
            &interner,
            &mut sink,
        );
    }

    exercise_set_address_of_sub_and_refmod((s_arr, s_fh, s_one), sub1, &interner, &mut sink);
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

/// Covers `typecheck.rs` gaps in `validate_pow_zero_constant`, space-padded `validate_move_numeric_size_and_sign`,
/// `MOVE 0` / figurative / non-integer dialect rules, and `validate_set_88_truncation`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or helper setup fails.
#[test]
fn typecheck_move_pow_and_set88_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let s_arr = interner.intern("TBL")?;
    let s_neg2 = interner.intern("-2")?;
    let s_two = interner.intern("2")?;
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);

    let z_expr = Expr::Literal {
        atom: ValueAtom::Figurative(FigurativeValue::Zero),
        span: sp(),
    };
    for exp in [
        z_expr.clone(),
        Expr::Literal {
            atom: ValueAtom::Integer(s_neg2),
            span: sp(),
        },
        Expr::Literal {
            atom: ValueAtom::Integer(s_two),
            span: sp(),
        },
        Expr::Data(mk_dref(s_arr, Vec::new(), None, DataRefModifier::Plain)),
    ] {
        validate_pow_zero_constant(&z_expr, &exp, sc, &symtab, sp(), &interner, &mut sink);
    }
    let str_abc = Expr::Literal {
        atom: ValueAtom::String {
            bytes: b"ABC".to_vec(),
            prefix: StringPrefix::Plain,
        },
        span: sp(),
    };
    validate_pow_zero_constant(&str_abc, &z_expr, sc, &symtab, sp(), &interner, &mut sink);

    for bytes in [b"AB   ".to_vec(), b"ABCDEF".to_vec()] {
        validate_move_numeric_size_and_sign(
            &HirExpr::Const {
                value: HirConstValue::Bytes(bytes),
                span: sp(),
            },
            &HirType::Alphanumeric {
                byte_len: 2,
                justified: JustifiedSpec::Left,
            },
            &interner,
            sp(),
            &mut sink,
        );
    }
    exercise_move_numeric_size_direct_edges(&mut interner, &mut sink)?;

    exercise_dialect_move_and_set_88_e2e()?;
    Ok(())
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

/// Covers `typecheck.rs` constant folding, `FUNCTION LENGTH`/`BYTE-LENGTH` in conditions, negated relational ops,
/// string constant comparisons, and `BitNot` static evaluation.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
#[test]
fn typecheck_condition_static_int_and_string_const_branches() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let fn_char_len = interner.intern("LENGTH")?;
    let fn_byte_len = interner.intern("BYTE-LENGTH")?;
    let s_x = interner.intern("WS-X")?;
    let s_nat = interner.intern("WS-NAT")?;
    let s_odo = interner.intern("WS-ODO")?;
    let s_arr = interner.intern("WS-ARR")?;
    let s_k_int = interner.intern("K-INT")?;
    let s_k_str = interner.intern("K-STR")?;
    let s_five = interner.intern("5")?;

    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);
    symtab.insert_symbol(
        sc,
        s_k_int,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                text: s_five,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    symtab.insert_symbol(
        sc,
        s_k_str,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Bytes(b"HI".to_vec())),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    for (id, sym) in [
        (0_u32, s_x),
        (1, s_nat),
        (2, s_odo),
        (3, s_arr),
        (4, SymbolId::new(777_777)),
    ] {
        symtab.insert_symbol(
            sc,
            sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(id)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    let items = build_condition_test_items(s_x, s_nat, s_odo, s_arr);
    run_static_fn_and_rel_conditions(
        sc,
        &symtab,
        &items,
        [
            fn_char_len,
            fn_byte_len,
            s_x,
            s_nat,
            s_odo,
            s_arr,
            s_k_int,
            s_k_str,
            s_five,
        ],
        &interner,
    );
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

/// Covers `typecheck.rs` numeric relation diagnostics (`StaticDecConst`, `eval_static_dec_const`,
///
/// `format_scaled_9_to_dec_const`, `parse_dec_const_str`, unsigned `< 0`, precision/digit overflow,
/// min/max bounds, `0 > unsigned`, and literal length checks).
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if fixture construction or symbol interning fails.
#[test]
fn typecheck_numeric_and_alpha_relation_diagnostics_matrix() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let sc = symtab.create_scope(None);

    let (items, syms) = setup_numeric_relation_fixture(&mut interner, &mut symtab, sc)?;
    exercise_dec_const_and_numeric_bounds(sc, &symtab, &items, syms, &mut interner)?;
    exercise_unsigned_zero_and_alpha_lengths(sc, &symtab, &items, syms, &mut interner)?;
    Ok(())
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
