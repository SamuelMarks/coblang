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
const fn mk_span(fid: FileId) -> SourceSpan {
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
        arithmetic_mode: coblang_hir::HirArithmeticMode::Native,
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
        comm_cds: Vec::new(),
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
const fn mk_item(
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
        strong_typedef: None,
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
const fn mk_pl(id_num: u32, off: u32, ty: HirType, sp: SourceSpan) -> HirPlace {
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
        lock_batch_hint: coblang_common::FileLockBatchHint::None,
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
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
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

/// Covers `ops.rs` symbol names, C-alias float `BY VALUE` parameters in `lower_to_llvm.rs`,
/// and `RestoreCategory(DataCategory::Numeric)` in `storage_init.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn gap11_ops_c_float_alias_and_storage_init() -> Result<()> {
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
        String::from("init_cat.cob"),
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
        mk_item(1, Some(psym), 8, 4, i32_ty, sp),
    ];
    let a8_pl = mk_pl(0, 0, a8, sp);
    let base_prog = mk_prog(psym, HirProgramFormatting::default(), items, sp);
    let _ignored = build_serialized_init_plan(
        &a8_pl,
        HirInitFiller::IncludeFiller,
        HirInitValueMode::RestoreCategory(DataCategory::Numeric),
        &base_prog,
        &interner,
    )?;
    Ok(())
}

/// Builds an `AssignArith` statement assigning an intrinsic `M12Call` result to `i32_pl`.
///
/// # Arguments
///
/// * `i32_pl` - Target 32-bit binary integer [`HirPlace`].
/// * `abi_code` - Intrinsic ABI code.
/// * `args` - Intrinsic [`HirM12Arg`] list.
/// * `psym` - Location [`SymbolId`].
/// * `sp` - Source span.
fn mk_m12_i32_assign(
    i32_pl: &HirPlace,
    abi_code: u16,
    args: Vec<HirM12Arg>,
    psym: SymbolId,
    sp: SourceSpan,
) -> HirStmt {
    HirStmt::AssignArith {
        targets: vec![(i32_pl.clone(), HirRounding::Truncate)],
        expr: HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: HirM12Callee::Intrinsic { abi_code },
            args,
            refmod: None,
            return_ty: i32_pl.effective_ty.clone(),
            location_sym: psym,
            span: sp,
        })),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span: sp,
    }
}

/// Builds the entry statements for `gap11_m14_profiles_and_m20_intrinsic_decimal_arms`.
///
/// # Arguments
///
/// * `psym` - Location [`SymbolId`].
/// * `a8_pl` - 8-byte alphanumeric [`HirPlace`].
/// * `i32_pl` - 32-bit binary integer [`HirPlace`].
/// * `sp` - Source span.
fn build_gap11_m14_m20_entry_stmts(
    psym: SymbolId,
    a8_pl: &HirPlace,
    i32_pl: &HirPlace,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let len_code = IntrinsicId::Length.to_abi_code();
    vec![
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
        mk_m12_i32_assign(i32_pl, 9999, Vec::new(), psym, sp),
        mk_m12_i32_assign(
            i32_pl,
            len_code,
            vec![HirM12Arg::Expr(HirExpr::Const {
                value: HirConstValue::Bytes(b"ABC".to_vec()),
                span: sp,
            })],
            psym,
            sp,
        ),
        mk_m12_i32_assign(i32_pl, len_code, vec![HirM12Arg::Omitted], psym, sp),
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
    ]
}

/// Covers `lower_m11.rs` alphanumeric `ByValue` calls, `lower_m14.rs` dialect file profiles,
/// and `lower_m20.rs` intrinsic decimal arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gap11_m14_profiles_and_m20_intrinsic_decimal_arms() -> Result<()> {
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
    let i32_pl = mk_pl(1, 8, i32_ty, sp);
    let entry_stmts = build_gap11_m14_m20_entry_stmts(psym, &a8_pl, &i32_pl, sp);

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
        p.entry_statements.clone_from(&entry_stmts);
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![p],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Builds the 6 float, zoned, linkage `ANY LENGTH`, and `BASED` data items for C-ABI and `-fdump` coverage.
///
/// # Arguments
///
/// * `p_sym` - Program and item [`SymbolId`].
/// * `sp1` - Primary file [`SourceSpan`].
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` construction fails.
fn build_c_abi_and_dump_items(p_sym: SymbolId, sp1: SourceSpan) -> Result<Vec<HirDataItem>> {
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

    Ok(vec![
        mk_item(0, Some(p_sym), 0, 4, f32_ty, sp1),
        mk_item(1, Some(p_sym), 8, 8, f64_ty, sp1),
        mk_item(2, Some(p_sym), 16, 4, z_sgn, sp1),
        lk_any,
        based_it,
        mk_item(5, Some(p_sym), 24, 4, a4, sp1),
    ])
}

/// Builds the 4 `USING` parameter descriptors (`BY VALUE` float/zoned and `ANY LENGTH` reference).
///
/// # Arguments
///
/// * `sp1` - Source span.
fn build_c_abi_using_params(sp1: SourceSpan) -> Vec<HirUsingParam> {
    vec![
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
    ]
}

/// Builds entry statements covering `ANY LENGTH` place loads, `-fdump` `BASED` variables, and cross-file `IF` refmod filtering.
///
/// # Arguments
///
/// * `one_sym` - Decimal `"1"` [`SymbolId`].
/// * `a4` - 4-byte alphanumeric [`HirType`].
/// * `sp1` - Primary source span.
/// * `sp2` - Secondary copybook source span.
fn build_c_abi_entry_stmts(
    one_sym: SymbolId,
    a4: &HirType,
    sp1: SourceSpan,
    sp2: SourceSpan,
) -> Vec<HirStmt> {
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

    vec![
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
    ]
}

/// Builds procedures covering `SectionHeader`, reserved C-alias `AltEntry("exit")`, and out-of-bounds `ProcedureId(99)`.
///
/// # Arguments
///
/// * `p_sym` - Paragraph [`SymbolId`].
/// * `exit_sym` - Reserved `"exit"` [`SymbolId`].
/// * `sp1` - Source span.
fn build_c_abi_procedures(
    p_sym: SymbolId,
    exit_sym: SymbolId,
    sp1: SourceSpan,
) -> Vec<HirParagraph> {
    vec![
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
    ]
}

/// Covers `lower_from_hir.rs` symbol aliases, C-ABI parameter marshaling, `-fdump`, and debug prologues.
///
/// Exercises reserved C aliases (`AltEntry`/`UDF`), `fallthrough_limit_pid`, C-ABI float/zoned params,
/// `ANY LENGTH` place loads, `-fdump` `BASED` & missing items, `IF` refmod span filter, and `WithDebuggingMode`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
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
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };

    let items = build_c_abi_and_dump_items(p_sym, sp1)?;
    let mut prog = mk_prog(p_sym, HirProgramFormatting::default(), items, sp1);
    prog.fallthrough_limit_pid = Some(ProcedureId::new(1));
    prog.using_params = build_c_abi_using_params(sp1);
    prog.entry_statements = build_c_abi_entry_stmts(one_sym, &a4, sp1, sp2);
    prog.procedures = build_c_abi_procedures(p_sym, exit_sym, sp1);

    let mut udf_free = mk_prog(free_sym, HirProgramFormatting::default(), Vec::new(), sp1);
    udf_free.id = ProgramUnitId::new(1);

    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog.clone()],
        functions: vec![HirFunction {
            name: free_sym,
            external_name: free_sym,
            body: udf_free,
        }],
        m13_units: vec![HirM13UnitSpec {
            unit_id: ProgramUnitId::new(0),
            debugging_mode: HirDebugCompileMode::WithDebuggingMode,
            debug_item: None,
            ec_declaratives: Vec::new(),
            file_debug_hooks: Vec::new(),
        }],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;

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

/// Builds the 9 data items and `[pk_pl, pic_l_pl]` places (`Hierarchy(1)` ODO child, table init target,
/// `Index`, `PackedDecimal`, `pic_l_depending`, `Linkage` `ANY LENGTH`, and `__COBLANG_NO_FAST_COMPARE` marker).
///
/// # Arguments
///
/// * `psym` - Program and item [`SymbolId`].
/// * `no_fast_sym` - `__COBLANG_NO_FAST_COMPARE` marker [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` construction fails.
fn build_arith_gap_data_items(
    psym: SymbolId,
    no_fast_sym: SymbolId,
    sp: SourceSpan,
) -> Result<(Vec<HirDataItem>, [HirPlace; 2])> {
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

    let mut g_odo = mk_item(0, Some(psym), 0, 12, odo_g_ty, sp);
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
    let marker_no_fast = mk_item(8, Some(no_fast_sym), 40, 2, i16_ty, sp);
    let places = [mk_pl(5, 32, pk_even, sp), mk_pl(6, 36, a4, sp)];

    Ok((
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
        places,
    ))
}

/// Builds the 3 `HirUsingParam` entries covering `Index` and duplicate `Fixed`/`AnyLength` linkage items.
///
/// # Arguments
///
/// * `sp` - Source span.
fn build_arith_gap_using_params(sp: SourceSpan) -> Vec<HirUsingParam> {
    vec![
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
    ]
}

/// Builds ODO `Move`, 1-arg `TRIM`, `PackedDecimal` `on_size_error`, `OoSelf`, and `NUMVAL` decimal statements.
///
/// # Arguments
///
/// * `syms` - `[trim_sym, numval_sym]`.
/// * `one_e` - Unscaled decimal `"1"` [`HirExpr`].
/// * `pk_pl` - Even-digit `PackedDecimal` [`HirPlace`].
/// * `pic_l_pl` - Dynamic `PIC L` [`HirPlace`].
/// * `sp` - Source span.
fn build_arith_gap_odo_and_decimal_stmts(
    syms: [SymbolId; 2],
    one_e: &HirExpr,
    pk_pl: &HirPlace,
    pic_l_pl: &HirPlace,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [trim_sym, numval_sym] = syms;
    let odo_g_ty = HirType::Group {
        static_byte_len: 12,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
    vec![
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
    ]
}

/// Builds `Return` (`muli`/scaled `i64`), subscripted `table_init_values` `Initialize`, `Display`, `Cancel`, and `NO_FAST_COMPARE` `If`.
///
/// # Arguments
///
/// * `one_e` - Unscaled decimal `"1"` [`HirExpr`].
/// * `sc_e` - Scaled decimal [`HirExpr`].
/// * `idx_pl` - `USAGE INDEX` [`HirPlace`].
/// * `pic_l_pl` - Dynamic `PIC L` [`HirPlace`].
/// * `sp` - Source span.
fn build_arith_gap_return_init_and_display_stmts(
    one_e: &HirExpr,
    sc_e: HirExpr,
    idx_pl: &HirPlace,
    pic_l_pl: HirPlace,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let a4 = pic_l_pl.effective_ty.clone();
    let mut sub_init_pl = mk_pl(3, 16, a4.clone(), sp);
    sub_init_pl.subscripts = vec![(one_e.clone(), 4)];
    let any_pl = mk_pl(7, 0, a4, sp);

    vec![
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
                lhs: HirExpr::Place(idx_pl.clone()),
                rhs: one_e.clone(),
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    ]
}

/// Builds a secondary [`HirProgram`] (`ProgramUnitId(1)`) exercising `__COBLANG_ARITH_OSVS` division without EC tracking.
///
/// # Arguments
///
/// * `psym` - Program [`SymbolId`].
/// * `osvs_sym` - `__COBLANG_ARITH_OSVS` marker [`SymbolId`].
/// * `one_e` - Divisor [`HirExpr`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` construction fails.
fn build_osvs_div_no_ec_prog(
    psym: SymbolId,
    osvs_sym: SymbolId,
    one_e: HirExpr,
    sp: SourceSpan,
) -> Result<HirProgram> {
    let i16_ty = HirType::BinaryInt {
        byte_width: 2,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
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
    Ok(osvs_prog)
}

/// Covers `lower_from_hir.rs` arithmetic, ODO, `INITIALIZE`, and `DISPLAY` lowering edges.
///
/// Exercises ODO `Hierarchy(1)` child scan, 1-arg `TRIM`, OS/VS div without EC, `PackedDecimal` `has_se`,
/// `OoSelf` span/display, `NUMVAL` decimal, `muli`/scaled `i64` eval, subscripted `table_init_values`,
/// `GnuHardwareWidth` `LengthOf` display, `Cancel`, and `NO_FAST_COMPARE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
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

    let (items, [pk_pl, pic_l_pl]) = build_arith_gap_data_items(psym, no_fast_sym, sp)?;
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
    let idx_pl = mk_pl(4, 24, HirType::Index, sp);

    let fmt = HirProgramFormatting {
        display_style: HirDisplayStyle::GnuHardwareWidth,
        ..HirProgramFormatting::default()
    };
    let mut prog = mk_prog(psym, fmt, items, sp);
    prog.pic_l_depending
        .insert(DataItemId::new(6), (DataItemId::new(1), 1));
    prog.table_init_values.insert(
        DataItemId::new(3),
        vec![
            HirConstValue::Bytes(b"AAAA".to_vec()),
            HirConstValue::Bytes(b"BBBB".to_vec()),
        ],
    );
    prog.using_params = build_arith_gap_using_params(sp);
    let mut entry_stmts = build_arith_gap_odo_and_decimal_stmts(
        [trim_sym, numval_sym],
        &one_e,
        &pk_pl,
        &pic_l_pl,
        sp,
    );
    entry_stmts.extend(build_arith_gap_return_init_and_display_stmts(
        &one_e, sc_e, &idx_pl, pic_l_pl, sp,
    ));
    prog.entry_statements = entry_stmts;

    let osvs_prog = build_osvs_div_no_ec_prog(psym, osvs_sym, one_e, sp)?;
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog, osvs_prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Builds `BY CONTENT` `HirCallArg`s invoking `IntrinsicId::Trim` across all `try_eval_fast_ascii_trim` arms.
///
/// # Arguments
///
/// * `syms` - `[lead_sym, trail_sym, both_sym, loc_sym]`.
/// * `alpha_pl` - Alphanumeric [`HirPlace`].
/// * `nat_pl` - National [`HirPlace`].
/// * `sp` - Source span.
fn build_gap11_m12_trim_call_args(
    syms: [SymbolId; 4],
    alpha_pl: &HirPlace,
    nat_pl: HirPlace,
    sp: SourceSpan,
) -> Vec<HirCallArg> {
    let [lead_sym, trail_sym, both_sym, loc_sym] = syms;
    let trim_callee = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Trim.to_abi_code(),
    };
    let rm_open = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });

    let mut trim_args = Vec::new();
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
        trim_args.push(HirCallArg::ByContent(HirExpr::M12Call(Box::new(
            HirM12FunctionCall {
                callee: trim_callee.clone(),
                args,
                refmod: rm,
                return_ty: alpha_pl.effective_ty.clone(),
                location_sym: loc_sym,
                span: sp,
            },
        ))));
    }
    trim_args
}

/// Appends figurative and nested `IntrinsicId::Reverse` `Move` statements to `stmts`.
///
/// # Arguments
///
/// * `stmts` - Destination [`HirStmt`] buffer.
/// * `alpha_pl` - Alphanumeric [`HirPlace`].
/// * `loc_sym` - Location [`SymbolId`].
/// * `sp` - Source span.
fn append_gap11_m12_reverse_moves(
    stmts: &mut Vec<HirStmt>,
    alpha_pl: HirPlace,
    loc_sym: SymbolId,
    sp: SourceSpan,
) {
    let rev_callee = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Reverse.to_abi_code(),
    };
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
}

/// Builds `M12Call` `Call` and `Move` statements exercising `try_eval_fast_ascii_trim`,
/// figurative byte staging (`Ascii` & `Ebcdic`), `has_ec_tracking` context, and alphanumeric `expr_bytes_cat_code`.
///
/// # Arguments
///
/// * `syms` - `[lead_sym, trail_sym, both_sym, loc_sym]`.
/// * `places` - `[alpha_pl, nat_pl]`.
/// * `sp` - Source span.
fn build_gap11_m12_stmts(
    syms: [SymbolId; 4],
    places: [HirPlace; 2],
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [.., loc_sym] = syms;
    let [alpha_pl, nat_pl] = places;
    let trim_args = build_gap11_m12_trim_call_args(syms, &alpha_pl, nat_pl, sp);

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
            args: trim_args,
            returning: HirCallReturning::Omitted,
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
    ];
    append_gap11_m12_reverse_moves(&mut stmts, alpha_pl, loc_sym, sp);
    stmts
}

/// Synthetic COBOL text fixture exercising M13 `ENTRY`, `SEARCH ... AT END`, and `END DECLARATIVES` source scanning.
const GAP11_M13_DECL_SRC: &str = concat!(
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

/// Locates `needle` inside `text` and builds a [`SourceSpan`] of `len` bytes in `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
/// * `text` - Full source text registered for `fid`.
/// * `needle` - Substring locating the start offset.
/// * `len` - Span byte length.
fn span_in_text(fid: FileId, text: &str, needle: &str, len: u32) -> SourceSpan {
    let off = u32::try_from(text.find(needle).unwrap_or(0)).unwrap_or(0);
    SourceSpan::new(
        fid,
        ByteOffset::new(off),
        ByteLength::new(len),
        ExpansionId::ROOT,
    )
}

/// Builds the 5 `PROF` quoted-`ENTRY` hooks and 2 `MOD_ENTRY_DECL` hooks for `lower_m13.rs`, returning `(sp_cont, stmts)`.
///
/// # Arguments
///
/// * `fid1` - [`FileId`] of [`GAP11_M13_DECL_SRC`].
/// * `fid2` - [`FileId`] of `src_no_decl`.
/// * `src_no_decl` - Source text without `END DECLARATIVES`.
fn build_gap11_m13_prof_and_decl_stmts(
    fid1: FileId,
    fid2: FileId,
    src_no_decl: &str,
) -> (SourceSpan, Vec<HirStmt>) {
    let sp_cont = span_in_text(fid1, GAP11_M13_DECL_SRC, "CONTINUE", 8);
    let sp_edbl = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY \"MyQuoted\"", 16);
    let sp_esgl = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY 'MySingle'", 16);
    let sp_eunc = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY \"unclosed", 15);
    let sp_ebar = span_in_text(fid1, GAP11_M13_DECL_SRC, "ENTRY BARE", 10);
    let sp_nodecl = span_in_text(fid2, src_no_decl, "END OTHER", 9);

    let stmts = vec![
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
    ];
    (sp_cont, stmts)
}

/// Builds the 2 `EV_CUR` and 5 `EV:3` (`AT END` resolution and duplicate suppression) trace hooks.
///
/// # Arguments
///
/// * `fid1` - [`FileId`] of [`GAP11_M13_DECL_SRC`].
/// * `sp_cont` - Span pointing at `"CONTINUE"`.
fn build_gap11_m13_ev_trace_stmts(fid1: FileId, sp_cont: SourceSpan) -> Vec<HirStmt> {
    let sp_at_end = span_in_text(fid1, GAP11_M13_DECL_SRC, "SEARCH T AT END", 16);
    let sp_bare_end = span_in_text(fid1, GAP11_M13_DECL_SRC, "SEARCH U END", 13);
    let sp_no_end = span_in_text(fid1, GAP11_M13_DECL_SRC, "MOVE 9 TO Z", 11);

    vec![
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
    ]
}

/// Covers all remaining `lower_m12.rs` and `lower_m13.rs` functions, lines, and branches (`PROF` quoted `ENTRY`,
/// `MOD_ENTRY_DECL`, `EV_CUR`, `AT END` line resolution, and duplicate `EV:3` suppression).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gap11_lower_m12_and_m13_remaining_paths() -> Result<()> {
    let src_no_decl = "       END OTHER.\n";
    let mut sm = SourceMap::new();
    let fid1 = sm.add_file(
        String::from("m13_full.cob"),
        String::from(GAP11_M13_DECL_SRC),
    )?;
    let fid2 = sm.add_file(String::from("m13_nodecl.cob"), String::from(src_no_decl))?;
    let (sp_cont, prof_decl_stmts) = build_gap11_m13_prof_and_decl_stmts(fid1, fid2, src_no_decl);
    let ev_trace_stmts = build_gap11_m13_ev_trace_stmts(fid1, sp_cont);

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
    stmts.extend(prof_decl_stmts);
    stmts.extend(ev_trace_stmts);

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
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Verifies 32-bit `ILP32` (`PointerByteWidth::Bytes4`) lowering of `CALL ... USING file-name` (`CobField` + `CobFile` + `CobX91FileBridge`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g7_ilp32_fd_bridge_and_cob_field_lowering() -> Result<()> {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. FD32TEST.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT MY-FILE ASSIGN TO "fd32.dat"
        ORGANIZATION IS LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD MY-FILE.
01 MY-REC PIC X(16).
PROCEDURE DIVISION.
    CALL "c_inspect_file" USING MY-FILE.
    GOBACK.
"#;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit =
        preprocess_source_file("fd32.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(sink.error_count(), 0);
    hir.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;

    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &cob,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    let cob_txt = cob.to_mlir_text();
    let ir_txt = llvm.to_mlir_text();
    assert!(ir_txt.contains("coblang_rt_call_invoke"));
    assert!(
        cob_txt.contains("arith.trunci") && ir_txt.contains("llvm.trunc"),
        "expected ILP32 CobFile+CobX91FileBridge alloca and i32 truncations"
    );
    Ok(())
}

/// Verifies Phase G8 `FastDecimalLoweringPolicy` threshold predicates across `-O2`, `-O3`, and `-Oz`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g8_fast_decimal_lowering_policy_thresholds() -> Result<()> {
    use coblang_common::DecimalOutlineDigitThreshold;
    use coblang_mlir::FastDecimalLoweringPolicy;

    let pol_o2 = FastDecimalLoweringPolicy::default();
    assert_eq!(pol_o2.opt_level, OptimizationLevel::O2);
    assert!(pol_o2.should_outline_digits(19));
    assert!(!pol_o2.should_outline_digits(18));
    assert!(pol_o2.should_outline_codec_digits(8));
    assert!(!pol_o2.should_outline_codec_digits(7));
    assert!(pol_o2.mark_helpers_noinline());

    let pol_o3 = FastDecimalLoweringPolicy::for_opt_level(OptimizationLevel::O3);
    assert!(!pol_o3.should_outline_digits(37));
    assert!(!pol_o3.should_outline_codec_digits(37));
    assert!(!pol_o3.mark_helpers_noinline());

    let pol_custom = FastDecimalLoweringPolicy::with_threshold(
        OptimizationLevel::Oz,
        DecimalOutlineDigitThreshold::try_new(5)?,
    );
    assert!(pol_custom.should_outline_codec_digits(5));
    assert!(!pol_custom.should_outline_codec_digits(4));
    Ok(())
}

/// Shared COBOL fixture exercising Phase G8 wide decimal outlining, `PERFORM ... THRU`, and SIMD `PIC` editing.
const PHASE_G8_COBOL_SRC: &str = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. G8TEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-BCD-S   PIC S9(23)V9(8) COMP-3 VALUE -123456789012345.12500000.
01 WS-BCD-U   PIC 9(23)V9(8) COMP-3 VALUE 3.00000000.
01 WS-BCD-C6  PIC 9(24) COMP-6 VALUE 42.
01 WS-UZ      PIC 9(22) VALUE 100.
01 WS-ZL      PIC S9(20)V99 SIGN LEADING VALUE +50.25.
01 WS-ZT      PIC S9(20)V99 SIGN TRAILING VALUE -10.50.
01 WS-ZSL     PIC S9(20)V99 SIGN LEADING SEPARATE VALUE +12.75.
01 WS-ZST     PIC S9(20)V99 SIGN TRAILING SEPARATE VALUE -4.25.
01 WS-AMT     PIC S9(7)V99 COMP-3 VALUE -12345.67.
01 WS-AMT-U   PIC 9(5) COMP-3 VALUE 123.
01 WS-ED-CUR  PIC $$$,$$$,$$9.99CR.
01 WS-ED-Z    PIC ZZZ,ZZZ,ZZ9.99-.
01 WS-ED-AST  PIC ***,**9.99DB.
01 WS-ED-FP   PIC +++,++9.99.
01 WS-ED-FM   PIC ---,--9.99.
01 WS-ED-INS  PIC $99B99/990.99+.
01 WS-ED-IMP  PIC $$$$V99.
PROCEDURE DIVISION.
MAIN-ENTRY.
    PERFORM STEP-A THRU STEP-B.
    DIVIDE WS-BCD-S BY WS-BCD-U GIVING WS-BCD-S ROUNDED MODE IS NEAREST-EVEN.
    COMPUTE WS-BCD-U ROUNDED MODE IS TOWARD-GREATER = WS-BCD-U * 0.125.
    COMPUTE WS-ZL ROUNDED MODE IS TOWARD-LESSER = WS-ZT * 0.25.
    COMPUTE WS-ZSL ROUNDED MODE IS NEAREST-TOWARD-ZERO = WS-ZST * 0.5.
    COMPUTE WS-ZST ROUNDED MODE IS AWAY-FROM-ZERO = WS-ZL * 0.5.
    COMPUTE WS-ZT ROUNDED MODE IS PROHIBITED = WS-ZSL * 0.5.
    MOVE WS-BCD-C6 TO WS-UZ.
    MOVE WS-UZ TO WS-BCD-C6.
    MOVE WS-AMT TO WS-ED-CUR.
    MOVE WS-AMT TO WS-ED-Z.
    MOVE WS-AMT TO WS-ED-AST.
    MOVE WS-AMT TO WS-ED-FP.
    MOVE WS-AMT TO WS-ED-FM.
    MOVE WS-AMT-U TO WS-ED-INS.
    MOVE 12345.6789 TO WS-ED-IMP.
    MOVE 12 TO WS-ED-CUR.
    GOBACK.
STEP-A.
    ADD 1 TO WS-AMT-U.
STEP-B.
    ADD 2 TO WS-AMT-U.
";

/// Verifies Phase G8 `-O2` module-outlined wide-decimal helpers vs `-O3` inline WASM `simd128` lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g8_decimal_outlining_promoted_perform_thru_and_simd_edit() -> Result<()> {
    use coblang_common::PointerByteWidth;
    use coblang_mlir::{FastDecimalLoweringPolicy, lower_hir_to_cobol_mlir_with_policy};

    let pol_o2 = FastDecimalLoweringPolicy::default();
    let pol_o3 = FastDecimalLoweringPolicy::for_opt_level(OptimizationLevel::O3);
    let src = PHASE_G8_COBOL_SRC;

    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit = preprocess_source_file("g8.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(sink.error_count(), 0);

    for sign_conv in [
        HirSignConvention::AsciiGnu,
        HirSignConvention::EbcdicOverpunch,
        HirSignConvention::MicroFocus,
        HirSignConvention::EbcdicNative,
    ] {
        if let Some(p0) = hir.0.programs.first_mut() {
            p0.formatting.sign_convention = sign_conv;
        }
        hir.0.pointer_width = PointerByteWidth::Bytes8;
        let ctx = CobolMlirContext::new();
        let cob_o2 = lower_hir_to_cobol_mlir_with_policy(&ctx, &hir, &sm, &interner, pol_o2)?;
        let cob_o2_txt = cob_o2.to_mlir_text();
        assert!(cob_o2_txt.contains("__cobol_dec_unpack_bcd_"));
        assert!(cob_o2_txt.contains("__cobol_dec_pack_bcd_"));
        assert!(cob_o2_txt.contains("__cobol_dec_unpack_zoned_"));
        assert!(cob_o2_txt.contains("__cobol_dec_pack_zoned_"));
        assert!(cob_o2_txt.contains("__cobol_dec_topdiv_i256_"));
        let llvm_o2 = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
            &ctx,
            &cob_o2,
            OptimizationLevel::O2,
            MainEntryMode::EmitMain,
            None,
        )?;
        assert!(llvm_o2.to_mlir_text().contains("__cobol_dec_"));
    }

    if let Some(p0) = hir.0.programs.first_mut() {
        p0.formatting.sign_convention = HirSignConvention::AsciiGnu;
    }
    hir.0.pointer_width = PointerByteWidth::Bytes4;
    let ctx = CobolMlirContext::new();
    let cob_o3 = lower_hir_to_cobol_mlir_with_policy(&ctx, &hir, &sm, &interner, pol_o3)?;
    assert!(!cob_o3.to_mlir_text().contains("__cobol_dec_"));
    let llvm_wasi = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &cob_o3,
        OptimizationLevel::O3,
        MainEntryMode::EmitMain,
        Some("wasm32-wasip1"),
    )?;
    assert!(llvm_wasi.to_mlir_text().contains("vector<16xi8>"));
    Ok(())
}

/// Compiles free-format COBOL `src` under `dialect` into `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dialect` - Target [`Dialect`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or semantic lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_free_hir(
    src: &str,
    dialect: Dialect,
) -> Result<(SourceMap, SymbolInterner, ResolvedHirModule)> {
    let mut dcfg = DialectConfig::for_dialect(dialect);
    dcfg.max_pic_digits = 38;
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit = preprocess_source_file("gap.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink)?;
    assert_eq!(
        sink.error_count(),
        0,
        "diagnostics: {:?}",
        sink.diagnostics()
    );
    Ok((sm, interner, hir))
}

/// Verifies 64-bit `LP64` `CALL ... USING file-name` across `Sequential`, `Relative` (`Random`),
/// `Indexed` (`Dynamic`), and out-of-range synthetic `__COBLANG_FD_ARG__` descriptors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g7_lp64_fd_bridge_orgs_and_missing_fc_coverage() -> Result<()> {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. FD64TEST.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SEQ ASSIGN TO "seq.dat"
        ORGANIZATION IS SEQUENTIAL.
    SELECT F-REL ASSIGN TO "rel.dat"
        ORGANIZATION IS RELATIVE
        ACCESS MODE IS RANDOM
        RELATIVE KEY IS WS-RK.
    SELECT F-IDX ASSIGN TO "idx.dat"
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS IR-K.
DATA DIVISION.
FILE SECTION.
FD F-SEQ.
01 SEQ-REC PIC X(8).
FD F-REL.
01 REL-REC PIC X(8).
FD F-IDX.
01 IDX-REC.
   05 IR-K PIC X(4).
   05 IR-V PIC X(4).
WORKING-STORAGE SECTION.
01 WS-RK PIC 9(4) VALUE 1.
PROCEDURE DIVISION.
    CALL "c_inspect_files" USING F-SEQ F-REL F-IDX
        BY CONTENT X"5F5F434F424C414E475F46445F4152475F5F00FF030000".
    GOBACK.
"#;
    let (sm, interner, mut hir) = compile_free_hir(src, Dialect::Gnu)?;
    hir.0.pointer_width = coblang_common::PointerByteWidth::Bytes8;
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::EmitMain)?;
    assert!(llvm.to_mlir_text().contains("coblang_rt_call_invoke"));
    Ok(())
}

/// Free-format COBOL fixture exercising variable-length UDF `RETURNING`, `ANY LENGTH`, and group `ref-mod`.
const UDF_ODO_AND_REFMOD_COBOL: &str = r#"
IDENTIFICATION DIVISION.
FUNCTION-ID. ODO-UDF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CNT PIC 99 VALUE 3.
LINKAGE SECTION.
01 LNK-ANY PIC X ANY LENGTH.
01 LNK-RET.
   05 R-HDR PIC XX.
   05 R-CHR PIC X OCCURS 1 TO 6 DEPENDING ON WS-CNT.
PROCEDURE DIVISION USING LNK-ANY RETURNING LNK-RET.
    MOVE "OK" TO R-HDR.
    GOBACK.
END FUNCTION ODO-UDF.

IDENTIFICATION DIVISION.
FUNCTION-ID. ZERO-UDF.
DATA DIVISION.
LINKAGE SECTION.
01 Z-IN  PIC X.
01 Z-RET PIC X.
PROCEDURE DIVISION USING Z-IN RETURNING Z-RET.
    MOVE Z-IN TO Z-RET.
    GOBACK.
END FUNCTION ZERO-UDF.

IDENTIFICATION DIVISION.
PROGRAM-ID. UDF-HOST.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    FUNCTION ODO-UDF
    FUNCTION ZERO-UDF
    FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-IDX PIC 9 VALUE 2.
01 WS-OUTER.
   05 WS-MID.
      10 WS-SUB PIC X(4) VALUE "ABCD".
   05 WS-TAIL PIC X(8) VALUE "EFGHIJKL".
PROCEDURE DIVISION.
    DISPLAY FUNCTION UPPER-CASE("abc").
    DISPLAY FUNCTION CURRENT-DATE.
    DISPLAY ODO-UDF("hello").
    DISPLAY ZERO-UDF("x").
    DISPLAY WS-SUB(WS-IDX:WS-IDX).
    GOBACK.
END PROGRAM UDF-HOST.
"#;

/// Covers variable-length UDF `RETURNING` (`HasDynamicOdo` and `0`-byte), `ANY LENGTH` UDF parameters,
/// EBCDIC `DISPLAY FUNCTION`, and `__COBLANG_REFMOD_GROUP_BOUNDS` root-group extent calculation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gap11_udf_dynamic_odo_any_length_and_ebcdic_display_coverage() -> Result<()> {
    let (sm, mut interner, mut hir) = compile_free_hir(UDF_ODO_AND_REFMOD_COBOL, Dialect::Gnu)?;
    let marker_sym = interner.intern("__COBLANG_REFMOD_GROUP_BOUNDS")?;
    let zero_ty = HirType::Alphanumeric {
        byte_len: 0,
        justified: JustifiedSpec::Left,
    };
    if let Some(z_udf) = hir.0.functions.get_mut(1)
        && let Some(ret_id) = z_udf.body.returning_item
        && let Some(di) = z_udf.body.data_items.get_mut(ret_id.as_u32() as usize)
    {
        di.ty = zero_ty.clone();
    }
    if let Some(host) = hir.0.programs.first_mut() {
        if let Some(mut marker_it) = host.data_items.first().cloned() {
            marker_it.id = DataItemId::new(77_777);
            marker_it.name = Some(marker_sym);
            marker_it.parent = None;
            host.data_items.push(marker_it);
        }
        for st in &mut host.entry_statements {
            if let HirStmt::Display { operands, .. } = st {
                for op in operands {
                    if let HirExpr::Place(pl) = op
                        && pl.refmod.is_some()
                    {
                        pl.check_mask = ExceptionCheckMask::BOUND_REF_MOD;
                    }
                    if let HirExpr::M12Call(fc) = op
                        && let HirM12Callee::UserDefined { external_name } = fc.callee
                        && interner
                            .resolve_original(external_name)
                            .is_ok_and(|s| s.eq_ignore_ascii_case("ZERO-UDF"))
                    {
                        fc.return_ty = zero_ty.clone();
                    }
                }
            }
        }
    }
    for charset in [HirInternalCharset::Ascii, HirInternalCharset::Ebcdic] {
        for p in &mut hir.0.programs {
            p.formatting.internal_charset = charset;
        }
        let ctx = CobolMlirContext::new();
        let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
        let _ignored =
            lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::EmitMain)?;
    }
    if let Some(z_udf) = hir.0.functions.get_mut(1) {
        z_udf.body.returning_item = Some(DataItemId::new(99_999));
    }
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    Ok(())
}

/// Free-format COBOL fixture exercising big-endian `ALTER`, 15-byte alpha comparison, EBCDIC zoned outlining, and SIMD `PIC` edit edges.
const BESIMD_COBOL_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. BESIMD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X15     PIC X(15) VALUE "ABCDEFGHIJKLMNO".
01 U-EBC      PIC 9(10) VALUE 123.
01 SRC-S      PIC S9(5) COMP-3 VALUE -12.
01 SRC-P      PIC VPPP9(16) COMP-3 VALUE 0.
01 ED-Z       PIC Z9.
01 ED-GT18    PIC Z(19)9.99.
01 ED-BWZ     PIC ZZZ9.99 BLANK WHEN ZERO.
01 ED-NOHARD  PIC ZZZZ.ZZ.
01 ED-PRESIGN PIC +$$$9.99.
01 ED-PREBAD  PIC B$$$9.99.
01 ED-PH1     PIC $$$99.
01 ED-PH2     PIC $$$.99.
01 ED-BUF     PIC X(7).
01 ED-ALIAS REDEFINES ED-BUF PIC $$$9.99.
01 ED-FRAC    PIC .999.
01 ED-INT     PIC ZZZ9.
LINKAGE SECTION.
01 LK-C5      PIC S9(4) COMP-5.
01 LK-PTR     USAGE POINTER.
PROCEDURE DIVISION USING BY VALUE LK-C5 BY VALUE LK-PTR.
P-1.
    GO TO P-2.
P-2.
    ADD 1 TO U-EBC.
    MOVE SRC-S TO ED-Z ED-GT18 ED-BWZ ED-NOHARD ED-PRESIGN ED-PREBAD.
    MOVE SRC-S TO ED-PH1 ED-PH2 ED-ALIAS ED-FRAC.
    MOVE SRC-P TO ED-INT.
P-3.
    IF WS-X15 = "ABCDEFGHIJKLMNO"
        ALTER P-1 TO PROCEED TO P-3
    END-IF.
    GOBACK.
"#;

/// Covers big-endian `ALTER` globals & 15-byte fast alpha comparison (`8/4/2/1`-byte chunks),
/// EBCDIC unsigned zoned `-O2` outlining, and `-O3` SIMD `PIC` edit eligibility & rescale edge branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn gap11_big_endian_alter_alpha_cmp_and_simd_edit_edge_coverage() -> Result<()> {
    use coblang_common::TargetEndianness;
    use coblang_mlir::{FastDecimalLoweringPolicy, lower_hir_to_cobol_mlir_with_policy};

    let (sm, interner, mut hir) = compile_free_hir(BESIMD_COBOL_SRC, Dialect::Gnu)?;
    inject_phase1_and_phase2_float_suppress_ops(&mut hir, &interner);

    hir.0.target_endianness = TargetEndianness::Big;
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir_with_policy(
        &ctx,
        &hir,
        &sm,
        &interner,
        FastDecimalLoweringPolicy::for_opt_level(OptimizationLevel::O3),
    )?;

    hir.0.target_endianness = TargetEndianness::Little;
    hir.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;
    if let Some(p0) = hir.0.programs.first_mut() {
        p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
        p0.formatting.sign_convention = HirSignConvention::EbcdicNative;
    }
    let cob_ebc = lower_hir_to_cobol_mlir_with_policy(
        &ctx,
        &hir,
        &sm,
        &interner,
        FastDecimalLoweringPolicy::default(),
    )?;
    assert!(
        cob_ebc
            .to_mlir_text()
            .contains("__cobol_dec_unpack_zoned_10d_u_ebc")
    );
    Ok(())
}

/// Replaces one post-float `DigitSlot` in `ED-PH1` and `ED-PH2` with `ZeroSuppress` cloned from `ED-Z`
/// so `is_inline_simd_scatter_eligible` exercises both phase-1 and phase-2 rejection branches.
///
/// # Arguments
///
/// * `hir` - Mutable [`ResolvedHirModule`] containing `BESIMD`.
/// * `interner` - [`SymbolInterner`] resolving item names.
fn inject_phase1_and_phase2_float_suppress_ops(
    hir: &mut ResolvedHirModule,
    interner: &SymbolInterner,
) {
    let Some(p0) = hir.0.programs.first_mut() else {
        return;
    };
    let z_op_opt = p0.data_items.iter().find_map(|it| {
        let nm = it.name.and_then(|s| interner.resolve_original(s).ok())?;
        if nm == "ED-Z"
            && let HirType::NumericEdited { edit_ops, .. } = &it.ty
        {
            return edit_ops.first().copied();
        }
        None
    });
    let Some(z_op) = z_op_opt else {
        return;
    };
    let mut patched_tys = BTreeMap::new();
    for it in &mut p0.data_items {
        let Some(nm) = it.name.and_then(|s| interner.resolve_original(s).ok()) else {
            continue;
        };
        if (nm == "ED-PH1" || nm == "ED-PH2")
            && let HirType::NumericEdited { edit_ops, .. } = &mut it.ty
        {
            let target_idx = if nm == "ED-PH1" { 3 } else { 4 };
            if let Some(slot) = edit_ops.get_mut(target_idx) {
                *slot = z_op;
            }
            let _ignored = patched_tys.insert(it.id, it.ty.clone());
        }
    }
    for proc_def in &mut p0.procedures {
        for st in &mut proc_def.statements {
            if let HirStmt::Move { dst, .. } = st
                && let Some(new_ty) = patched_tys.get(&dst.item)
            {
                dst.effective_ty = new_ty.clone();
            }
        }
    }
}
