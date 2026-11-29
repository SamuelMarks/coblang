//! Targeted HIR-to-MLIR and LLVM lowering integration suite closing all remaining function,
//! line, and branch coverage gaps across `coblang-mlir`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileConnectorId, FileId,
    LevelNumber, OptimizationLevel, ProcedureId, ProgramUnitId, Result, ScaleFactor, ScopeId,
    SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, DynamicOdoPresence,
    ExceptionCheckMask, FloatBinaryWidth, HirAdvancing, HirAltEntrySpec, HirAssignSpec, HirBinOp,
    HirCallArg, HirCallReturning, HirCallSpec, HirCondition, HirConnectorKind, HirConnectorSharing,
    HirConstValue, HirDataItem, HirDebugCompileMode, HirDebugContents, HirDebugTraceStmt,
    HirDecimalSign, HirDeclRef, HirDisplayDevice, HirDisplayStyle, HirExpr, HirFigurative,
    HirFileAccessMode, HirFileConnector, HirFileDeclSet, HirFileFormatOverride, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileStartStmt, HirFunction, HirInitFiller,
    HirInitValueMode, HirInitialState, HirInlineClausePresence, HirInternalCharset,
    HirKeyCollationOverride, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirM13UnitSpec,
    HirM20Expr, HirModule, HirOccursDim, HirOdoSlideMode, HirParagraph, HirParamLengthMode,
    HirParamOptionality, HirParamSource, HirPassingMode, HirPerformStyle, HirPlace,
    HirPrintAdvancingMode, HirProcKind, HirProgram, HirProgramFormatting, HirRecordFormat,
    HirRecursivity, HirRefMod, HirRelOp, HirReturnMode, HirRounding, HirScreenSpecialRegs,
    HirSetTurnStmt, HirSignConvention, HirStartMode, HirStmt, HirStorageSection, HirTurnMode,
    HirTurnTarget, HirType, HirUsingParam, JustifiedSpec, NumericSignSpec, ResolvedHirModule,
    Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_mlir::ops::RtDispatchTarget;
use coblang_mlir::storage_init::build_serialized_init_plan;
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Builds a synthetic [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
fn mk_span(fid: FileId) -> SourceSpan {
    SourceSpan::new(fid, ByteOffset::ZERO, ByteLength::new(4), ExpansionId::ROOT)
}

/// Builds a minimal [`HirProgram`] shell.
///
/// # Arguments
///
/// * `name` - Program [`SymbolId`].
/// * `formatting` - [`HirProgramFormatting`] settings.
/// * `data_items` - [`HirDataItem`] table.
/// * `sp` - Source span.
fn mk_prog(
    name: SymbolId,
    formatting: HirProgramFormatting,
    data_items: Vec<HirDataItem>,
    sp: SourceSpan,
) -> HirProgram {
    HirProgram {
        id: ProgramUnitId::new(0),
        scope: ScopeId::new(0),
        name,
        formatting,
        perform_style: HirPerformStyle::IsoStack,
        segment_limit: 50,
        odo_slide: HirOdoSlideMode::FixedOffsets,
        recursivity: HirRecursivity::NonRecursive,
        initial_state: HirInitialState::RetainStorage,
        alphabets: Vec::new(),
        collating_sequence: None,
        custom_classes: Vec::new(),
        switches: Vec::new(),
        files: Vec::new(),
        data_items,
        table_init_values: BTreeMap::new(),
        pic_l_depending: BTreeMap::new(),
        conditions_88: Vec::new(),
        reports: Vec::new(),
        report_plans: Vec::new(),
        screen_plans: Vec::new(),
        screen_special_regs: HirScreenSpecialRegs::default(),
        using_params: Vec::new(),
        returning_item: None,
        entry_statements: Vec::new(),
        procedures: Vec::new(),
        fallthrough_limit_pid: None,
        declaratives: Vec::new(),
        nested: Vec::new(),
        span: sp,
    }
}

/// Builds a `WorkingStorage` [`HirDataItem`].
///
/// # Arguments
///
/// * `id_num` - Numeric item ID.
/// * `name` - Optional symbol.
/// * `off` - Byte offset.
/// * `sz` - Byte size.
/// * `ty` - [`HirType`].
/// * `sp` - Source span.
fn mk_item(
    id_num: u32,
    name: Option<SymbolId>,
    off: u32,
    sz: u32,
    ty: HirType,
    sp: SourceSpan,
) -> HirDataItem {
    HirDataItem {
        id: DataItemId::new(id_num),
        scope: ScopeId::new(0),
        name,
        level: LevelNumber::Hierarchy(1),
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty,
        byte_offset: ByteOffset::new(off),
        total_byte_size: sz,
        dimensions: Vec::new(),
        redefines: None,
        initial_value: None,
        span: sp,
    }
}

/// Builds an unsubscripted [`HirPlace`].
///
/// # Arguments
///
/// * `id_num` - Target item ID.
/// * `off` - Static byte offset.
/// * `ty` - Effective [`HirType`].
/// * `sp` - Source span.
fn mk_pl(id_num: u32, off: u32, ty: HirType, sp: SourceSpan) -> HirPlace {
    HirPlace {
        item: DataItemId::new(id_num),
        static_offset: ByteOffset::new(off),
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    }
}

/// Builds a minimal [`HirFileConnector`] with custom format and collation settings.
///
/// # Arguments
///
/// * `id_num` - Numeric file connector ID.
/// * `name` - File symbol.
/// * `collating_alphabet` - Optional alphabet index (`Some(usize::MAX - 1)` for EBCDIC).
/// * `file_format_override` - Dialect format override.
/// * `sp` - Source span.
fn mk_file_connector(
    id_num: u32,
    name: SymbolId,
    collating_alphabet: Option<usize>,
    file_format_override: HirFileFormatOverride,
    sp: SourceSpan,
) -> HirFileConnector {
    HirFileConnector {
        id: FileConnectorId::new(id_num),
        name,
        kind: HirConnectorKind::Fd,
        sharing: HirConnectorSharing::UnitOwned {
            owner_unit: ProgramUnitId::new(0),
            owner_fc: FileConnectorId::new(id_num),
        },
        record_area_group: FileConnectorId::new(id_num),
        organization: HirFileOrganization::Indexed,
        access_mode: HirFileAccessMode::Dynamic,
        optionality: HirFileOptionality::Required,
        assign: HirAssignSpec::Literal(String::from("gap11.dat")),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        depending_on_item: None,
        records: vec![DataItemId::new(0)],
        status_item: None,
        secondary_status_item: None,
        relative_key_item: None,
        primary_split_name: None,
        primary_key_items: vec![DataItemId::new(0)],
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
        lock_mode: HirFileLockMode::Default,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        linage: None,
        collating_alphabet,
        primary_collating_override: HirKeyCollationOverride::InheritFile,
        file_format_override,
        span: sp,
    }
}

/// Builds a [`HirStmt::DebugTrace`] hook statement.
///
/// # Arguments
///
/// * `line_text` - Command or line text.
/// * `name_text` - Name payload.
/// * `contents` - [`HirDebugContents`].
/// * `span` - Source span.
fn mk_dbg(
    line_text: &str,
    name_text: &str,
    contents: HirDebugContents,
    span: SourceSpan,
) -> HirStmt {
    HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: HirDeclRef {
            owner_unit: ProgramUnitId::new(0),
            proc_start: ProcedureId::new(0),
            proc_end: ProcedureId::new(0),
        },
        line_text: String::from(line_text),
        name_text: String::from(name_text),
        subscripts: Vec::new(),
        contents,
        span,
    }))
}

/// Compiles inline free-format COBOL source through `coblang-sema` and lowers to LLVM MLIR text.
///
/// # Arguments
///
/// * `file_name` - Logical filename.
/// * `src` - Inline COBOL source text.
/// * `dcfg` - [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, sema, or MLIR lowering fails.
fn compile_and_lower_llvm(file_name: &str, src: &str, dcfg: &DialectConfig) -> Result<String> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit = preprocess_source_file(file_name, Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink)?;
    assert_eq!(sink.error_count(), 0);
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::EmitMain)?;
    Ok(llvm.to_mlir_text())
}

/// Covers remaining `ops.rs`, `storage_init.rs`, `lower_to_llvm.rs`, `lower_m11.rs`, `lower_m14.rs`, and `lower_m20.rs` lines/branches.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Exercises remaining ops, storage_init, C-alias float params, M14 dialect profiles, and M20 intrinsic decimal arms."
)]
fn gap11_ops_llvm_m14_m20_and_storage_init() -> Result<()> {
    assert_eq!(
        RtDispatchTarget::StrSetDstSpec.symbol_name(),
        "coblang_rt_str_set_dst_spec"
    );
    assert_eq!(
        RtDispatchTarget::M20DecPushNumval.symbol_name(),
        "coblang_rt_m20_dec_push_numval"
    );

    let cob_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. c-flt-alias.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-ALPHA PIC X(4) VALUE "ABCD".
LINKAGE SECTION.
01 LK-F32 COMP-1.
01 LK-F64 COMP-2.
PROCEDURE DIVISION USING BY VALUE LK-F32 LK-F64.
    CALL "ext_by_val_alpha" USING BY VALUE WS-ALPHA.
    GOBACK.
END PROGRAM c-flt-alias.
"#;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let llvm_ir = compile_and_lower_llvm("c_flt_alias.cob", cob_src, &dcfg)?;
    assert!(llvm_ir.contains("c_flt_alias"));

    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("m14m20.cob"),
        String::from("IDENTIFICATION DIVISION.\nPROGRAM-ID. \"   \".\n"),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M14M20")?;

    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let i32_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let items = vec![
        mk_item(0, Some(psym), 0, 8, a8.clone(), sp),
        mk_item(1, Some(psym), 8, 4, i32_ty.clone(), sp),
    ];
    let a8_pl = mk_pl(0, 0, a8, sp);
    let i32_pl = mk_pl(1, 8, i32_ty.clone(), sp);

    let base_prog = mk_prog(psym, HirProgramFormatting::default(), items.clone(), sp);
    let _ = build_serialized_init_plan(
        &a8_pl,
        HirInitFiller::IncludeFiller,
        HirInitValueMode::RestoreCategory(DataCategory::Numeric),
        &base_prog,
        &interner,
    )?;

    for (fmt, coll, ovr) in [
        (
            HirProgramFormatting::default(),
            Some(usize::MAX - 1),
            HirFileFormatOverride::GcIsam,
        ),
        (
            HirProgramFormatting {
                sign_convention: HirSignConvention::MicroFocus,
                ..HirProgramFormatting::default()
            },
            None,
            HirFileFormatOverride::DefaultDialect,
        ),
        (
            HirProgramFormatting {
                display_style: HirDisplayStyle::IsoPicWidth,
                ..HirProgramFormatting::default()
            },
            None,
            HirFileFormatOverride::DefaultDialect,
        ),
    ] {
        let mut p = mk_prog(psym, fmt, items.clone(), sp);
        p.files.push(mk_file_connector(0, psym, coll, ovr, sp));
        p.entry_statements = vec![
            HirStmt::SetTurn(HirSetTurnStmt {
                target: HirTurnTarget::All,
                mode: HirTurnMode::On,
                span: sp,
            }),
            HirStmt::FileStart(Box::new(HirFileStartStmt {
                file: FileConnectorId::new(0),
                mode: HirStartMode::First,
                inline_presence: HirInlineClausePresence::Absent,
                on_invalid_key: Vec::new(),
                not_on_invalid_key: Vec::new(),
                decls: HirFileDeclSet::default(),
                span: sp,
            })),
            HirStmt::FileStart(Box::new(HirFileStartStmt {
                file: FileConnectorId::new(999),
                mode: HirStartMode::First,
                inline_presence: HirInlineClausePresence::Absent,
                on_invalid_key: Vec::new(),
                not_on_invalid_key: Vec::new(),
                decls: HirFileDeclSet::default(),
                span: sp,
            })),
            HirStmt::AssignArith {
                targets: vec![(i32_pl.clone(), HirRounding::Truncate)],
                expr: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                    callee: HirM12Callee::Intrinsic { abi_code: 9999 },
                    args: Vec::new(),
                    refmod: None,
                    return_ty: i32_ty.clone(),
                    location_sym: psym,
                    span: sp,
                })),
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span: sp,
            },
            HirStmt::AssignArith {
                targets: vec![(i32_pl.clone(), HirRounding::Truncate)],
                expr: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                    callee: HirM12Callee::Intrinsic {
                        abi_code: IntrinsicId::Length.to_abi_code(),
                    },
                    args: vec![HirM12Arg::Expr(HirExpr::Const {
                        value: HirConstValue::Bytes(b"ABC".to_vec()),
                        span: sp,
                    })],
                    refmod: None,
                    return_ty: i32_ty.clone(),
                    location_sym: psym,
                    span: sp,
                })),
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span: sp,
            },
            HirStmt::AssignArith {
                targets: vec![(i32_pl.clone(), HirRounding::Truncate)],
                expr: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                    callee: HirM12Callee::Intrinsic {
                        abi_code: IntrinsicId::Length.to_abi_code(),
                    },
                    args: vec![HirM12Arg::Omitted],
                    refmod: None,
                    return_ty: i32_ty.clone(),
                    location_sym: psym,
                    span: sp,
                })),
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span: sp,
            },
            HirStmt::Call(Box::new(HirCallSpec {
                callee: HirExpr::Const {
                    value: HirConstValue::Bytes(b"EXTV".to_vec()),
                    span: sp,
                },
                args: vec![HirCallArg::ByValue(HirExpr::Place(a8_pl.clone()))],
                returning: HirCallReturning::Omitted,
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: sp,
            })),
        ];
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![p],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Covers `lower_from_hir.rs` reserved C aliases (`AltEntry`/`UDF`), `fallthrough_limit_pid`, C-ABI float/zoned params,
/// `ANY LENGTH` place loads, `-fdump` `BASED` & missing items, `IF` refmod span filter, and `WithDebuggingMode` prologues.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Constructs synthetic HIR module exercising symbol deduplication, C-ABI params, -fdump, IF refmod, and debug prologues."
)]
fn gap11_lower_from_hir_symbols_c_abi_dump_and_debug() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid1 = sm.add_file(String::from("main1.cob"), String::from("ID DIVISION.\n"))?;
    let fid2 = sm.add_file(String::from("copy2.cpy"), String::from("ID DIVISION.\n"))?;
    let sp1 = mk_span(fid1);
    let sp2 = mk_span(fid2);
    let mut interner = SymbolInterner::new();
    let p_sym = interner.intern("GAP11P")?;
    let exit_sym = interner.intern("exit")?;
    let free_sym = interner.intern("free")?;
    let one_sym = interner.intern("1")?;

    let f32_ty = HirType::FloatBinary {
        width: FloatBinaryWidth::Bits32,
    };
    let f64_ty = HirType::FloatBinary {
        width: FloatBinaryWidth::Bits64,
    };
    let z_sgn = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let mut lk_any = mk_item(3, Some(p_sym), 0, 4, a4.clone(), sp1);
    lk_any.section = HirStorageSection::Linkage;
    let mut based_it = mk_item(4, Some(p_sym), 0, 4, a4.clone(), sp1);
    based_it.section = HirStorageSection::BasedStorage;

    let items = vec![
        mk_item(0, Some(p_sym), 0, 4, f32_ty, sp1),
        mk_item(1, Some(p_sym), 8, 8, f64_ty, sp1),
        mk_item(2, Some(p_sym), 16, 4, z_sgn, sp1),
        lk_any,
        based_it,
        mk_item(5, Some(p_sym), 24, 4, a4.clone(), sp1),
    ];

    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp1,
    };
    let mut rm_same_file = mk_pl(5, 24, a4.clone(), sp1);
    rm_same_file.check_mask = ExceptionCheckMask::BOUND_REF_MOD;
    rm_same_file.refmod = Some(HirRefMod {
        offset: Box::new(one_e.clone()),
        length: Some(Box::new(one_e.clone())),
    });
    let mut rm_other_file = rm_same_file.clone();
    rm_other_file.span = sp2;

    let any_pl = mk_pl(3, 0, a4.clone(), sp1);
    let based_pl = mk_pl(4, 0, a4.clone(), sp1);

    let mut prog = mk_prog(p_sym, HirProgramFormatting::default(), items, sp1);
    prog.fallthrough_limit_pid = Some(ProcedureId::new(1));
    prog.using_params = vec![
        HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByValue,
            optionality: HirParamOptionality::Required,
            length_mode: HirParamLengthMode::Fixed,
            item: DataItemId::new(0),
            span: sp1,
        },
        HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByValue,
            optionality: HirParamOptionality::Required,
            length_mode: HirParamLengthMode::Fixed,
            item: DataItemId::new(1),
            span: sp1,
        },
        HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByValue,
            optionality: HirParamOptionality::Required,
            length_mode: HirParamLengthMode::Fixed,
            item: DataItemId::new(2),
            span: sp1,
        },
        HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByReference,
            optionality: HirParamOptionality::Required,
            length_mode: HirParamLengthMode::AnyLength,
            item: DataItemId::new(3),
            span: sp1,
        },
    ];
    prog.entry_statements = vec![
        HirStmt::Display {
            operands: vec![HirExpr::Place(any_pl)],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp1,
        },
        mk_dbg(
            "__M13_RT__:DUMP:VAR:1:1:0",
            "BASED-V",
            HirDebugContents::PlaceValue(based_pl),
            sp1,
        ),
        HirStmt::If {
            cond: HirCondition::And(
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: HirExpr::Place(rm_same_file),
                    rhs: HirExpr::Place(rm_other_file),
                }),
                Box::new(HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: one_e.clone(),
                    rhs: one_e,
                }),
            ),
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp1,
        },
    ];
    prog.procedures = vec![
        HirParagraph {
            id: ProcedureId::new(0),
            name: p_sym,
            kind: HirProcKind::SectionHeader,
            segment_priority: 0,
            section_end: ProcedureId::new(1),
            statements: Vec::new(),
            span: sp1,
        },
        HirParagraph {
            id: ProcedureId::new(1),
            name: p_sym,
            kind: HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: ProcedureId::new(1),
            statements: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                entry_name: exit_sym,
                using_params: Vec::new(),
                span: sp1,
            }))],
            span: sp1,
        },
        HirParagraph {
            id: ProcedureId::new(99),
            name: p_sym,
            kind: HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: ProcedureId::new(99),
            statements: Vec::new(),
            span: sp1,
        },
    ];

    let mut udf_free = mk_prog(free_sym, HirProgramFormatting::default(), Vec::new(), sp1);
    udf_free.id = ProgramUnitId::new(1);

    let m13 = vec![HirM13UnitSpec {
        unit_id: ProgramUnitId::new(0),
        debugging_mode: HirDebugCompileMode::WithDebuggingMode,
        debug_item: None,
        ec_declaratives: Vec::new(),
        file_debug_hooks: Vec::new(),
    }];
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog.clone()],
        functions: vec![HirFunction {
            name: free_sym,
            external_name: free_sym,
            body: udf_free,
        }],
        m13_units: m13,
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;

    let mut bad_dump_prog = prog;
    bad_dump_prog.entry_statements = vec![mk_dbg(
        "__M13_RT__:DUMP:VAR:1:1:0",
        "BAD-V",
        HirDebugContents::PlaceValue(mk_pl(999, 0, a4, sp1)),
        sp1,
    )];
    let bad_mod = ResolvedHirModule(HirModule {
        programs: vec![bad_dump_prog],
        ..HirModule::default()
    });
    assert!(lower_hir_to_cobol_mlir(&ctx, &bad_mod, &sm, &interner).is_err());
    Ok(())
}

/// Covers `lower_from_hir.rs` ODO `Hierarchy(1)` child scan, 1-arg `TRIM`, OS/VS div without EC,
/// `PackedDecimal` `has_se`, `OoSelf` span/display, `NUMVAL` decimal, `muli`/scaled `i64` eval,
/// subscripted `table_init_values` `INITIALIZE`, `GnuHardwareWidth` `LengthOf` display, `Cancel`, and `NO_FAST_COMPARE`.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Constructs synthetic HIR statements closing all remaining arithmetic, ODO, INITIALIZE, DISPLAY, and compare branches."
)]
fn gap11_lower_from_hir_arith_odo_init_and_display() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("arith_gap.cob"),
        String::from("ID DIVISION.\n"),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("AGAP")?;
    let trim_sym = interner.intern("TRIM")?;
    let numval_sym = interner.intern("NUMVAL")?;
    let osvs_sym = interner.intern("__COBLANG_ARITH_OSVS")?;
    let no_fast_sym = interner.intern("__COBLANG_NO_FAST_COMPARE")?;
    let one_sym = interner.intern("1")?;
    let two_sym = interner.intern("2")?;

    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let i16_ty = HirType::BinaryInt {
        byte_width: 2,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let pk_even = HirType::PackedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let odo_g_ty = HirType::Group {
        static_byte_len: 12,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };

    let mut g_odo = mk_item(0, Some(psym), 0, 12, odo_g_ty.clone(), sp);
    g_odo.children = vec![DataItemId::new(1), DataItemId::new(2)];
    let mut odd_lv1_child = mk_item(1, Some(psym), 0, 2, i16_ty.clone(), sp);
    odd_lv1_child.level = LevelNumber::Hierarchy(1);
    odd_lv1_child.parent = Some(DataItemId::new(0));
    let mut odo_tbl_child = mk_item(2, Some(psym), 2, 8, a4.clone(), sp);
    odo_tbl_child.level = LevelNumber::Hierarchy(5);
    odo_tbl_child.parent = Some(DataItemId::new(0));
    odo_tbl_child.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: Some(DataItemId::new(1)),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];

    let mut init_tbl = mk_item(3, Some(psym), 16, 8, a4.clone(), sp);
    init_tbl.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let idx_it = mk_item(4, Some(psym), 24, 8, HirType::Index, sp);
    let pk_it = mk_item(5, Some(psym), 32, 3, pk_even.clone(), sp);
    let pic_l_it = mk_item(6, Some(psym), 36, 4, a4.clone(), sp);
    let mut any_len_it = mk_item(7, Some(psym), 0, 4, a4.clone(), sp);
    any_len_it.section = HirStorageSection::Linkage;
    let marker_no_fast = mk_item(8, Some(no_fast_sym), 40, 2, i16_ty.clone(), sp);

    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let sc_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: two_sym,
            scale: ScaleFactor::try_new(1)?,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };

    let mut sub_init_pl = mk_pl(3, 16, a4.clone(), sp);
    sub_init_pl.subscripts = vec![(one_e.clone(), 4)];
    let idx_pl = mk_pl(4, 24, HirType::Index, sp);
    let pk_pl = mk_pl(5, 32, pk_even, sp);
    let pic_l_pl = mk_pl(6, 36, a4.clone(), sp);
    let any_pl = mk_pl(7, 0, a4, sp);

    let fmt = HirProgramFormatting {
        display_style: HirDisplayStyle::GnuHardwareWidth,
        ..HirProgramFormatting::default()
    };
    let mut prog = mk_prog(
        psym,
        fmt,
        vec![
            g_odo,
            odd_lv1_child,
            odo_tbl_child,
            init_tbl,
            idx_it,
            pk_it,
            pic_l_it,
            any_len_it,
            marker_no_fast,
        ],
        sp,
    );
    prog.pic_l_depending
        .insert(DataItemId::new(6), (DataItemId::new(1), 1));
    prog.table_init_values.insert(
        DataItemId::new(3),
        vec![
            HirConstValue::Bytes(b"AAAA".to_vec()),
            HirConstValue::Bytes(b"BBBB".to_vec()),
        ],
    );
    prog.using_params = vec![
        HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByReference,
            optionality: HirParamOptionality::Required,
            length_mode: HirParamLengthMode::Fixed,
            item: DataItemId::new(4),
            span: sp,
        },
        HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByReference,
            optionality: HirParamOptionality::Required,
            length_mode: HirParamLengthMode::Fixed,
            item: DataItemId::new(7),
            span: sp,
        },
        HirUsingParam {
            source: HirParamSource::Using,
            mode: HirPassingMode::ByReference,
            optionality: HirParamOptionality::Required,
            length_mode: HirParamLengthMode::AnyLength,
            item: DataItemId::new(7),
            span: sp,
        },
    ];
    prog.entry_statements = vec![
        HirStmt::SetTurn(HirSetTurnStmt {
            target: HirTurnTarget::All,
            mode: HirTurnMode::On,
            span: sp,
        }),
        HirStmt::Move {
            src: HirExpr::Const {
                value: HirConstValue::Bytes(b"XY".to_vec()),
                span: sp,
            },
            dst: mk_pl(0, 0, odo_g_ty, sp),
            span: sp,
        },
        HirStmt::Move {
            src: HirExpr::CallFunction {
                name: trim_sym,
                args: vec![HirExpr::Place(pic_l_pl.clone())],
                span: sp,
            },
            dst: pic_l_pl.clone(),
            span: sp,
        },
        HirStmt::AssignArith {
            targets: vec![(pk_pl.clone(), HirRounding::Truncate)],
            expr: HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(HirExpr::Place(pk_pl.clone())),
                rhs: Box::new(one_e.clone()),
                span: sp,
            },
            on_size_error: vec![HirStmt::Return {
                mode: HirReturnMode::Goback,
                code: None,
                span: sp,
            }],
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::AssignArith {
            targets: vec![(pk_pl.clone(), HirRounding::Truncate)],
            expr: HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: sp })),
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::AssignArith {
            targets: vec![(pk_pl.clone(), HirRounding::Truncate)],
            expr: HirExpr::CallFunction {
                name: numval_sym,
                args: vec![HirExpr::Place(pic_l_pl.clone())],
                span: sp,
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Binary {
                op: HirBinOp::Mul,
                lhs: Box::new(HirExpr::Place(idx_pl.clone())),
                rhs: Box::new(HirExpr::Place(idx_pl.clone())),
                span: sp,
            }),
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: Some(HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(HirExpr::Binary {
                    op: HirBinOp::Add,
                    lhs: Box::new(sc_e),
                    rhs: Box::new(HirExpr::Place(idx_pl.clone())),
                    span: sp,
                }),
                rhs: Box::new(HirExpr::Place(idx_pl.clone())),
                span: sp,
            }),
            span: sp,
        },
        HirStmt::Initialize {
            targets: vec![sub_init_pl],
            filler: HirInitFiller::IncludeFiller,
            value_mode: HirInitValueMode::RestoreValue,
            replacements: Vec::new(),
            span: sp,
        },
        HirStmt::Display {
            operands: vec![
                HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: sp })),
                HirExpr::LengthOf(pic_l_pl),
                HirExpr::LengthOf(any_pl),
            ],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::Cancel {
            targets: vec![
                HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Space),
                    span: sp,
                },
                HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::LowValue),
                    span: sp,
                },
            ],
            span: sp,
        },
        HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Lt,
                lhs: HirExpr::Place(idx_pl),
                rhs: one_e.clone(),
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    ];

    // Second program in module: `__COBLANG_ARITH_OSVS` with `Div` and NO `SetTurn` (`has_ec_tracking == false`).
    let mut osvs_prog = mk_prog(
        psym,
        HirProgramFormatting::default(),
        vec![
            mk_item(0, Some(osvs_sym), 0, 2, i16_ty.clone(), sp),
            mk_item(1, Some(psym), 4, 2, i16_ty.clone(), sp),
        ],
        sp,
    );
    osvs_prog.id = ProgramUnitId::new(1);
    let osvs_pl = mk_pl(1, 4, i16_ty, sp);
    osvs_prog.entry_statements = vec![HirStmt::AssignArith {
        targets: vec![(osvs_pl.clone(), HirRounding::Truncate)],
        expr: HirExpr::Binary {
            op: HirBinOp::Div,
            lhs: Box::new(HirExpr::Place(osvs_pl)),
            rhs: Box::new(one_e),
            span: sp,
        },
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span: sp,
    }];

    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog, osvs_prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Builds `M12Call` `DisplayEnv` and `Move` statements exercising `try_eval_fast_ascii_trim`,
/// figurative byte staging (`Ascii` & `Ebcdic`), `has_ec_tracking` context, and alphanumeric `expr_bytes_cat_code`.
///
/// # Arguments
///
/// * `syms` - `[lead_sym, trail_sym, both_sym, loc_sym]`.
/// * `places` - `[alpha_pl, nat_pl]`.
/// * `sp` - Source span.
#[expect(
    clippy::too_many_lines,
    reason = "Builds exhaustive synthetic `DisplayEnv` and `Move` statements for `lower_m12.rs`."
)]
fn build_gap11_m12_stmts(
    syms: [SymbolId; 4],
    places: [HirPlace; 2],
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [lead_sym, trail_sym, both_sym, loc_sym] = syms;
    let [alpha_pl, nat_pl] = places;
    let trim_callee = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Trim.to_abi_code(),
    };
    let rev_callee = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Reverse.to_abi_code(),
    };
    let rm_open = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });

    let mut trim_env_ops = Vec::new();
    for (args, rm) in [
        (vec![HirM12Arg::RawStoragePlace(nat_pl)], None),
        (vec![HirM12Arg::RawStoragePlace(alpha_pl.clone())], None),
        (
            vec![
                HirM12Arg::RawStoragePlace(alpha_pl.clone()),
                HirM12Arg::Omitted,
            ],
            None,
        ),
        (
            vec![
                HirM12Arg::RawStoragePlace(alpha_pl.clone()),
                HirM12Arg::Keyword(lead_sym),
            ],
            None,
        ),
        (
            vec![
                HirM12Arg::RawStoragePlace(alpha_pl.clone()),
                HirM12Arg::Keyword(trail_sym),
            ],
            None,
        ),
        (
            vec![
                HirM12Arg::RawStoragePlace(alpha_pl.clone()),
                HirM12Arg::Keyword(both_sym),
            ],
            rm_open,
        ),
        (
            vec![
                HirM12Arg::RawStoragePlace(alpha_pl.clone()),
                HirM12Arg::Expr(HirExpr::Const {
                    value: HirConstValue::Bytes(b"X".to_vec()),
                    span: sp,
                }),
            ],
            None,
        ),
    ] {
        trim_env_ops.push(HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: trim_callee.clone(),
            args,
            refmod: rm,
            return_ty: alpha_pl.effective_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        })));
    }

    let mut stmts = vec![
        HirStmt::SetTurn(HirSetTurnStmt {
            target: HirTurnTarget::All,
            mode: HirTurnMode::On,
            span: sp,
        }),
        HirStmt::Call(Box::new(HirCallSpec {
            callee: HirExpr::Const {
                value: HirConstValue::Bytes(b"EXT_M12_TRIM".to_vec()),
                span: sp,
            },
            args: trim_env_ops
                .into_iter()
                .map(HirCallArg::ByContent)
                .collect(),
            returning: HirCallReturning::Omitted,
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
    ];

    for fig in [
        HirFigurative::Space,
        HirFigurative::Quote,
        HirFigurative::HighValue,
        HirFigurative::LowValue,
        HirFigurative::All(vec![b'Q']),
    ] {
        stmts.push(HirStmt::Move {
            src: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: rev_callee.clone(),
                args: vec![HirM12Arg::Expr(HirExpr::Const {
                    value: HirConstValue::Figurative(fig),
                    span: sp,
                })],
                refmod: None,
                return_ty: alpha_pl.effective_ty.clone(),
                location_sym: loc_sym,
                span: sp,
            })),
            dst: alpha_pl.clone(),
            span: sp,
        });
    }

    let inner_alpha = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: rev_callee.clone(),
        args: vec![HirM12Arg::RawStoragePlace(alpha_pl.clone())],
        refmod: None,
        return_ty: alpha_pl.effective_ty.clone(),
        location_sym: loc_sym,
        span: sp,
    }));
    stmts.push(HirStmt::Move {
        src: HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: rev_callee,
            args: vec![HirM12Arg::Expr(inner_alpha)],
            refmod: None,
            return_ty: alpha_pl.effective_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        })),
        dst: alpha_pl,
        span: sp,
    });
    stmts
}

/// Covers all remaining `lower_m12.rs` and `lower_m13.rs` functions, lines, and branches (`PROF` quoted `ENTRY`,
/// `MOD_ENTRY_DECL`, `EV_CUR`, `AT END` line resolution, and duplicate `EV:3` suppression).
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Exercises all remaining M12 intrinsic fast-trim/figurative arms and M13 profiler/trace source-scanning helpers."
)]
fn gap11_lower_m12_and_m13_remaining_paths() -> Result<()> {
    let src_decl = concat!(
        "       CONTINUE.\n",
        "       ENTRY \"MyQuoted\".\n",
        "       ENTRY 'MySingle'.\n",
        "       ENTRY \"unclosed\n",
        "       ENTRY BARE.\n",
        "       SEARCH T AT END MOVE 1 TO X.\n",
        "       SEARCH U END MOVE 1 TO X.\n",
        "       MOVE 9 TO Z.\n",
        "       END OTHER.\n",
        "       ENDDECLARATIVES.\n",
        "       END DECLARATIVES.\n",
    );
    let src_no_decl = "       END OTHER.\n";
    let mut sm = SourceMap::new();
    let fid1 = sm.add_file(String::from("m13_full.cob"), String::from(src_decl))?;
    let fid2 = sm.add_file(String::from("m13_nodecl.cob"), String::from(src_no_decl))?;

    let span_in = |fid: FileId, text: &str, needle: &str, len: u32| {
        let off = u32::try_from(text.find(needle).unwrap_or(0)).unwrap_or(0);
        SourceSpan::new(
            fid,
            ByteOffset::new(off),
            ByteLength::new(len),
            ExpansionId::ROOT,
        )
    };
    let sp_cont = span_in(fid1, src_decl, "CONTINUE", 8);
    let sp_edbl = span_in(fid1, src_decl, "ENTRY \"MyQuoted\"", 16);
    let sp_esgl = span_in(fid1, src_decl, "ENTRY 'MySingle'", 16);
    let sp_eunc = span_in(fid1, src_decl, "ENTRY \"unclosed", 15);
    let sp_ebar = span_in(fid1, src_decl, "ENTRY BARE", 10);
    let sp_at_end = span_in(fid1, src_decl, "SEARCH T AT END", 16);
    let sp_bare_end = span_in(fid1, src_decl, "SEARCH U END", 13);
    let sp_no_end = span_in(fid1, src_decl, "MOVE 9 TO Z", 11);
    let sp_nodecl = span_in(fid2, src_no_decl, "END OTHER", 9);

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M12M13")?;
    let lead_sym = interner.intern("LEADING")?;
    let trail_sym = interner.intern("TRAILING")?;
    let both_sym = interner.intern("BOTH")?;
    let loc_sym = interner.intern("M12M13; ")?;

    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let nat4 = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_item(0, Some(psym), 0, 8, a8.clone(), sp_cont),
        mk_item(1, Some(psym), 8, 8, nat4.clone(), sp_cont),
    ];

    let mut stmts = build_gap11_m12_stmts(
        [lead_sym, trail_sym, both_sym, loc_sym],
        [mk_pl(0, 0, a8, sp_cont), mk_pl(1, 8, nat4, sp_cont)],
        sp_cont,
    );
    stmts.extend([
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tCONT",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tMYQUOTED",
            HirDebugContents::Spaces,
            sp_edbl,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:1",
            "S\tP\tMYSINGLE",
            HirDebugContents::Spaces,
            sp_esgl,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tUNCLOSED",
            HirDebugContents::Spaces,
            sp_eunc,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:1",
            "S\tP\tBARE",
            HirDebugContents::Spaces,
            sp_ebar,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:MOD_ENTRY_DECL",
            "M12M13",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:MOD_ENTRY_DECL",
            "M12M13",
            HirDebugContents::Spaces,
            sp_nodecl,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV_CUR:1",
            "SEC-1",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV_CUR:bad",
            "SEC-1",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "AT END",
            HirDebugContents::Spaces,
            sp_at_end,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "AT END",
            HirDebugContents::Spaces,
            sp_bare_end,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "AT END",
            HirDebugContents::Spaces,
            sp_no_end,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "STOP",
            HirDebugContents::Spaces,
            sp_cont,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:3",
            "STOP",
            HirDebugContents::Spaces,
            sp_cont,
        ),
    ]);

    for charset in [HirInternalCharset::Ascii, HirInternalCharset::Ebcdic] {
        let fmt = HirProgramFormatting {
            internal_charset: charset,
            ..HirProgramFormatting::default()
        };
        let mut prog = mk_prog(psym, fmt, items.clone(), sp_cont);
        prog.entry_statements.clone_from(&stmts);
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}
