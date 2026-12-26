//! Modularized integration tests for `milestone_cov_suite`.

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileConnectorId, FileId,
    LevelNumber, OptimizationLevel, ProcedureId, ProgramUnitId, Result, ScaleFactor, ScopeId,
    SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, FeatureDisposition, RefModZeroLengthPolicy,
    SourceMap, SubscriptCheckScope, SymbolInterner, WarningPolicy,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, DynamicOdoPresence, ExceptionCheckMask, HirAdvancing,
    HirAlphabetTable, HirAltKeySpec, HirAssignSpec, HirBinOp, HirConnectorKind,
    HirConnectorSharing, HirConstValue, HirDataItem, HirDebugContents, HirDebugTraceStmt,
    HirDecimalSign, HirDeclRef, HirDisplayDevice, HirDuplicateKeyPolicy, HirExpr, HirFigurative,
    HirFileAccessMode, HirFileConnector, HirFileDeclSet, HirFileFormatOverride, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileStartStmt, HirInitFiller, HirInitValueMode,
    HirInitialState, HirInlineClausePresence, HirInternalCharset, HirKeyCollationOverride,
    HirM12Arg, HirM12Callee, HirM12FunctionCall, HirModule, HirOccursDim, HirOdoSlideMode,
    HirParagraph, HirPerformStyle, HirPlace, HirPointerTarget, HirPointerValue,
    HirPrintAdvancingMode, HirProcKind, HirProgram, HirProgramFormatting, HirRecordFormat,
    HirRecursivity, HirRefMod, HirReturnMode, HirRounding, HirScreenSpecialRegs, HirSetPointerSpec,
    HirStartMode, HirStartRelation, HirStmt, HirStorageSection, HirType, JustifiedSpec,
    NumericSignSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_mlir::fast_decimal::{
    FastDecimalStoreKind, FastNumericWidth, PackedSignRule, ScaleAlignPlan,
    classify_fast_decimal_expr, classify_fast_decimal_load, classify_fast_decimal_store,
    try_classify_fast_decimal_arith, try_classify_fast_decimal_cmp,
};
use coblang_mlir::ops::{RtDispatchTarget, RtReturnKind};
use coblang_mlir::opt_fastpath::{
    FastIntWidth, ModuloSemantics, select_fast_cmp_width, try_classify_fast_int_cmp,
    try_classify_fast_int_move, try_classify_fast_move,
};
use coblang_mlir::storage_init::{build_program_storage_plan, build_serialized_init_plan};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;
use std::collections::BTreeMap;
use std::path::Path;

/// Shared helper slice `helpers_ext`.
mod helpers_ext;
use self::helpers_ext::*;
/// Child test slice `milestone_fast_decimal_acceptances`.
mod milestone_fast_decimal_acceptances;
/// Child test slice `milestone_fast_decimal_codecs_and_caches`.
mod milestone_fast_decimal_codecs_and_caches;
/// Child test slice `milestone_opt_fastpath`.
mod milestone_opt_fastpath;

/// Builds a synthetic [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
const fn mk_span(fid: FileId) -> SourceSpan {
    SourceSpan::new(fid, ByteOffset::ZERO, ByteLength::new(4), ExpansionId::ROOT)
}

/// Builds a minimal [`HirProgram`] shell with `data_items`.
///
/// # Arguments
///
/// * `name` - Program [`SymbolId`].
/// * `formatting` - [`HirProgramFormatting`] settings.
/// * `perform_style` - [`HirPerformStyle`] mode.
/// * `data_items` - Program [`HirDataItem`] table.
/// * `sp` - Source span.
fn empty_prog(
    name: SymbolId,
    formatting: HirProgramFormatting,
    perform_style: HirPerformStyle,
    data_items: Vec<HirDataItem>,
    sp: SourceSpan,
) -> HirProgram {
    HirProgram {
        id: ProgramUnitId::new(0),
        scope: ScopeId::new(0),
        name,
        formatting,
        arithmetic_mode: coblang_hir::HirArithmeticMode::Native,
        perform_style,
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
/// * `id_num` - Item numeric ID.
/// * `name` - Optional symbol.
/// * `off` - Byte offset.
/// * `sz` - Total byte size.
/// * `ty` - [`HirType`].
/// * `sp` - Source span.
const fn mk_ws_item(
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
const fn mk_place(id_num: u32, off: u32, ty: HirType, sp: SourceSpan) -> HirPlace {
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

/// Compiles `src` in `format` with `dcfg` through `coblang-sema` and lowers to COBOL + LLVM MLIR.
///
/// # Arguments
///
/// * `file_name` - Logical filename.
/// * `format` - [`SourceFormat`].
/// * `src` - Inline COBOL source.
/// * `dcfg` - [`DialectConfig`].
///
/// # Errors
///
/// Returns `CoblangError` if `parse_preprocessed_unit`, `lower_compilation_group` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_and_lower_llvm(
    file_name: &str,
    format: SourceFormat,
    src: &str,
    dcfg: &DialectConfig,
) -> Result<String> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: format,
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
    assert_eq!(
        sink.error_count(),
        0,
        "sema errors: {:?}",
        sink.diagnostics()
    );
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::EmitMain)?;
    Ok(llvm.to_mlir_text())
}

/// Builds a decimal [`HirExpr::Const`] expression.
///
/// # Arguments
///
/// * `text` - Interned digit text [`SymbolId`].
/// * `scale` - Decimal [`ScaleFactor`].
/// * `sign` - [`HirDecimalSign`] mode.
/// * `sp` - Source span.
const fn mk_dec_const(
    text: SymbolId,
    scale: ScaleFactor,
    sign: HirDecimalSign,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::Const {
        value: HirConstValue::Decimal { text, scale, sign },
        span: sp,
    }
}

/// Builds an unscaled unsigned/embedded decimal [`HirExpr::Const`].
///
/// # Arguments
///
/// * `text` - Interned digit text [`SymbolId`].
/// * `sp` - Source span.
const fn mk_uint_const(text: SymbolId, sp: SourceSpan) -> HirExpr {
    mk_dec_const(
        text,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    )
}

/// Preprocesses, parses, and lowers free-format COBOL `src` to `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `src` - Inline free-format COBOL source.
/// * `cfg` - [`DialectConfig`] settings.
///
/// # Errors
///
/// Returns `CoblangError` if preprocessing, parsing, or semantic HIR lowering fails.
fn compile_free_cobol_hir(
    file_name: &str,
    src: &str,
    cfg: &DialectConfig,
) -> Result<(SourceMap, SymbolInterner, ResolvedHirModule)> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(file_name, Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let grp = parse_preprocessed_unit(&unit, cfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, cfg, &mut interner, &mut sink)?;
    Ok((sm, interner, hir))
}

/// Builds alternate key specifications covering all [`HirKeyCollationOverride`] arms.
fn build_synthetic_m14_alt_keys() -> Vec<HirAltKeySpec> {
    let mk_ak = |id_num: u32, ovr: HirKeyCollationOverride| HirAltKeySpec {
        split_name: None,
        key_items: vec![DataItemId::new(id_num)],
        segments: Vec::new(),
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: None,
        collating_override: ovr,
    };
    vec![
        mk_ak(999, HirKeyCollationOverride::InheritFile),
        mk_ak(1, HirKeyCollationOverride::InheritFile),
        mk_ak(2, HirKeyCollationOverride::InheritFile),
        mk_ak(3, HirKeyCollationOverride::InheritFile),
        mk_ak(0, HirKeyCollationOverride::NativeAscii),
        mk_ak(0, HirKeyCollationOverride::Ebcdic),
        mk_ak(0, HirKeyCollationOverride::Alphabet(0)),
        mk_ak(0, HirKeyCollationOverride::Alphabet(99)),
    ]
}

/// Builds a synthetic [`HirFileConnector`] exercising all `lower_key_collation_override` and `MicroFocus` arms.
///
/// # Arguments
///
/// * `name` - File symbol.
/// * `sp` - Source span.
fn build_synthetic_m14_file(name: SymbolId, sp: SourceSpan) -> HirFileConnector {
    HirFileConnector {
        id: FileConnectorId::new(0),
        name,
        kind: HirConnectorKind::Fd,
        sharing: HirConnectorSharing::UnitOwned {
            owner_unit: ProgramUnitId::new(0),
            owner_fc: FileConnectorId::new(0),
        },
        record_area_group: FileConnectorId::new(0),
        organization: HirFileOrganization::Indexed,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign: HirAssignSpec::Literal(String::from("idx.dat")),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 16,
        max_record_bytes: 16,
        depending_on_item: None,
        records: vec![DataItemId::new(0)],
        status_item: None,
        secondary_status_item: None,
        relative_key_item: None,
        primary_split_name: None,
        primary_key_items: vec![DataItemId::new(0)],
        primary_key_segments: Vec::new(),
        alternate_keys: build_synthetic_m14_alt_keys(),
        lock_mode: HirFileLockMode::Default,
        lock_batch_hint: coblang_common::FileLockBatchHint::None,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        linage: None,
        collating_alphabet: None,
        primary_collating_override: HirKeyCollationOverride::InheritFile,
        file_format_override: HirFileFormatOverride::MicroFocus,
        span: sp,
    }
}

/// Builds synthetic `BinaryInt`, `Pointer`, and ODO group [`HirDataItem`]s for M11/M14/M20 tests.
///
/// # Arguments
///
/// * `psym` - Shared item [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` fails.
fn build_synthetic_m11_m14_items(
    psym: SymbolId,
    sp: SourceSpan,
) -> Result<(HirType, Vec<HirDataItem>)> {
    let mk_bin = |sign: Signedness, endian: BinaryEndianness| -> Result<HirType> {
        Ok(HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::try_new(9)?,
            scale: ScaleFactor::ZERO,
            sign,
            endian,
            trunc: TruncationPolicy::FullBinaryRange,
        })
    };
    let unsigned_native = mk_bin(Signedness::Unsigned, BinaryEndianness::Native)?;
    let signed_native = mk_bin(Signedness::Signed, BinaryEndianness::Native)?;
    let signed_big = mk_bin(Signedness::Signed, BinaryEndianness::BigEndian)?;
    let unsigned_big = mk_bin(Signedness::Unsigned, BinaryEndianness::BigEndian)?;

    let mut grp = mk_ws_item(
        5,
        Some(psym),
        20,
        8,
        HirType::Group {
            static_byte_len: 8,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
        sp,
    );
    grp.children = vec![DataItemId::new(6), DataItemId::new(7)];
    let mut ch_scalar = mk_ws_item(6, Some(psym), 20, 4, unsigned_native.clone(), sp);
    ch_scalar.level = LevelNumber::Hierarchy(5);
    ch_scalar.parent = Some(DataItemId::new(5));
    let mut ch_odo = mk_ws_item(7, Some(psym), 24, 4, unsigned_native.clone(), sp);
    ch_odo.level = LevelNumber::Hierarchy(5);
    ch_odo.parent = Some(DataItemId::new(5));
    ch_odo.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 2,
        depending_on: Some(DataItemId::new(0)),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];

    let items = vec![
        mk_ws_item(0, Some(psym), 0, 4, unsigned_native.clone(), sp),
        mk_ws_item(1, Some(psym), 4, 4, signed_native, sp),
        mk_ws_item(2, Some(psym), 8, 4, signed_big, sp),
        mk_ws_item(3, Some(psym), 12, 4, unsigned_big, sp),
        mk_ws_item(4, Some(psym), 16, 8, HirType::Pointer, sp),
        grp,
        ch_scalar,
        ch_odo,
    ];
    Ok((unsigned_native, items))
}

/// Builds synthetic `FileStart`, `SetPointer`, `Display`, and `OdoLengthProbe` statements.
///
/// # Arguments
///
/// * `psym` - Program location [`SymbolId`].
/// * `unsigned_native` - Unsigned native 4-byte [`HirType`].
/// * `sp` - Source span.
fn build_synthetic_m11_m14_m20_stmts(
    psym: SymbolId,
    unsigned_native: &HirType,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let ptr_pl = mk_place(4, 16, HirType::Pointer, sp);
    let odo_pl = mk_place(0, 0, unsigned_native.clone(), sp);
    let grp_pl = mk_place(
        5,
        20,
        HirType::Group {
            static_byte_len: 8,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
        sp,
    );
    vec![
        HirStmt::FileStart(Box::new(HirFileStartStmt {
            file: FileConnectorId::new(0),
            mode: HirStartMode::Relation {
                relation: HirStartRelation::Equal,
                key_index: 0,
                key_place: None,
                key_length: None,
            },
            inline_presence: HirInlineClausePresence::Absent,
            on_invalid_key: Vec::new(),
            not_on_invalid_key: Vec::new(),
            decls: HirFileDeclSet::default(),
            span: sp,
        })),
        HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: vec![HirPointerTarget::PointerPlace(ptr_pl.clone())],
            value: HirPointerValue::FileFhFcd(FileConnectorId::new(0)),
            span: sp,
        })),
        HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: vec![HirPointerTarget::PointerPlace(ptr_pl.clone())],
            value: HirPointerValue::FileFhKeydef(FileConnectorId::new(0)),
            span: sp,
        })),
        HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: vec![HirPointerTarget::PointerPlace(ptr_pl)],
            value: HirPointerValue::FileFhFcd(FileConnectorId::new(999)),
            span: sp,
        })),
        HirStmt::Display {
            operands: vec![HirExpr::LengthOf(grp_pl)],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::AssignArith {
            targets: vec![(odo_pl.clone(), HirRounding::NearestEven)],
            expr: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: HirM12Callee::Intrinsic {
                    abi_code: IntrinsicId::ByteLength.to_abi_code(),
                },
                args: vec![HirM12Arg::OdoLengthProbe {
                    base_bytes: 4,
                    odo_place: odo_pl,
                    elem_stride: 3,
                }],
                refmod: None,
                return_ty: unsigned_native.clone(),
                location_sym: psym,
                span: sp,
            })),
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
    ]
}

/// Builds `TRIM` `MOVE` statements over raw storage places (`National`, keywords, refmod, and byte literal).
///
/// # Arguments
///
/// * `syms` - `[lead_sym, trail_sym, both_sym, loc_sym]`.
/// * `dst_pl` - Alphanumeric target and source [`HirPlace`].
/// * `nat_pl` - National source [`HirPlace`].
/// * `sp` - Source span.
fn build_m12_trim_place_move_stmts(
    syms: [SymbolId; 4],
    dst_pl: &HirPlace,
    nat_pl: &HirPlace,
    sp: SourceSpan,
) -> Vec<HirStmt> {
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
    let mut stmts = Vec::with_capacity(5);
    for (arg0, arg1, rm) in [
        (HirM12Arg::RawStoragePlace(nat_pl.clone()), None, None),
        (
            HirM12Arg::RawStoragePlace(dst_pl.clone()),
            Some(HirM12Arg::Keyword(lead_sym)),
            None,
        ),
        (
            HirM12Arg::RawStoragePlace(dst_pl.clone()),
            Some(HirM12Arg::Keyword(trail_sym)),
            None,
        ),
        (
            HirM12Arg::RawStoragePlace(dst_pl.clone()),
            Some(HirM12Arg::Keyword(both_sym)),
            rm_open,
        ),
        (
            HirM12Arg::RawStoragePlace(dst_pl.clone()),
            Some(HirM12Arg::Expr(HirExpr::Const {
                value: HirConstValue::Bytes(vec![b'A']),
                span: sp,
            })),
            None,
        ),
    ] {
        let mut args = vec![arg0];
        if let Some(a1) = arg1 {
            args.push(a1);
        }
        stmts.push(HirStmt::Move {
            src: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: trim_callee.clone(),
                args,
                refmod: rm,
                return_ty: dst_pl.effective_ty.clone(),
                location_sym: loc_sym,
                span: sp,
            })),
            dst: dst_pl.clone(),
            span: sp,
        });
    }
    stmts
}

/// Builds `TRIM` `MOVE` statements over all [`HirFigurative`] variants (`try_eval_fast_ascii_trim`).
///
/// # Arguments
///
/// * `loc_sym` - Location [`SymbolId`].
/// * `dst_pl` - Alphanumeric target [`HirPlace`].
/// * `sp` - Source span.
fn build_m12_trim_figurative_move_stmts(
    loc_sym: SymbolId,
    dst_pl: &HirPlace,
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let trim_callee = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Trim.to_abi_code(),
    };
    [
        HirFigurative::Space,
        HirFigurative::Zero,
        HirFigurative::Quote,
        HirFigurative::HighValue,
        HirFigurative::LowValue,
        HirFigurative::All(vec![b'X']),
    ]
    .into_iter()
    .map(|fig| HirStmt::Move {
        src: HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: trim_callee.clone(),
            args: vec![HirM12Arg::Expr(HirExpr::Const {
                value: HirConstValue::Figurative(fig),
                span: sp,
            })],
            refmod: None,
            return_ty: dst_pl.effective_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        })),
        dst: dst_pl.clone(),
        span: sp,
    })
    .collect()
}

/// Builds `DISPLAY` operands covering `lower_m12` UDF, `National` refmod, `OdoLengthProbe`, ISO keyword, and UTF-8 arms.
///
/// # Arguments
///
/// * `syms` - `[udf_sym, iso_sym, loc_sym]`.
/// * `places` - `&[odo_pl, dst_pl, utf8_pl]`.
/// * `sp` - Source span.
fn build_m12_display_operands(
    syms: [SymbolId; 3],
    places: &[HirPlace; 3],
    sp: SourceSpan,
) -> Vec<HirExpr> {
    let [udf_sym, iso_sym, loc_sym] = syms;
    let [odo_pl, _dst_pl, utf8_pl] = places;
    let bin_ty = odo_pl.effective_ty.clone();
    let nat_ty = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let udf_callee = HirM12Callee::UserDefined {
        external_name: udf_sym,
    };
    let rm_zero = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    vec![
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: udf_callee.clone(),
            args: Vec::new(),
            refmod: None,
            return_ty: bin_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        })),
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: udf_callee,
            args: Vec::new(),
            refmod: rm_zero,
            return_ty: nat_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        })),
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: HirM12Callee::Intrinsic { abi_code: 63 },
            args: vec![
                HirM12Arg::OdoLengthProbe {
                    base_bytes: 5,
                    odo_place: odo_pl.clone(),
                    elem_stride: 0,
                },
                HirM12Arg::OdoLengthProbe {
                    base_bytes: 5,
                    odo_place: odo_pl.clone(),
                    elem_stride: 4,
                },
                HirM12Arg::Keyword(iso_sym),
            ],
            refmod: None,
            return_ty: bin_ty,
            location_sym: loc_sym,
            span: sp,
        })),
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: HirM12Callee::Intrinsic { abi_code: 94 },
            args: vec![HirM12Arg::Expr(HirExpr::Place(utf8_pl.clone()))],
            refmod: None,
            return_ty: nat_ty,
            location_sym: loc_sym,
            span: sp,
        })),
    ]
}

/// Builds synthetic `DISPLAY` and `MOVE` statements for `lower_m12` UTF-8, UDF, `OdoLengthProbe`, and ISO arms.
///
/// # Arguments
///
/// * `syms` - `[udf_sym, iso_sym, loc_sym]`.
/// * `places` - `&[odo_pl, dst_pl, utf8_pl]`.
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` fails.
fn build_m12_display_and_udf_stmts(
    syms: [SymbolId; 3],
    places: &[HirPlace; 3],
    sp: SourceSpan,
) -> Result<Vec<HirStmt>> {
    let [udf_sym, _iso_sym, loc_sym] = syms;
    let dst_pl = &places[1];
    let zoned_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let inner_utf8 = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic { abi_code: 70 },
        args: Vec::new(),
        refmod: None,
        return_ty: HirType::Utf8 { byte_len: 8 },
        location_sym: loc_sym,
        span: sp,
    }));
    let extra_trim = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic { abi_code: 70 },
        args: vec![HirM12Arg::Expr(inner_utf8)],
        refmod: None,
        return_ty: dst_pl.effective_ty.clone(),
        location_sym: loc_sym,
        span: sp,
    }));
    let disp_ops = build_m12_display_operands(syms, places, sp);
    Ok(vec![
        HirStmt::Move {
            src: extra_trim,
            dst: dst_pl.clone(),
            span: sp,
        },
        HirStmt::Display {
            operands: disp_ops,
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::Move {
            src: HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: HirM12Callee::UserDefined {
                    external_name: udf_sym,
                },
                args: Vec::new(),
                refmod: None,
                return_ty: zoned_ty,
                location_sym: loc_sym,
                span: sp,
            })),
            dst: dst_pl.clone(),
            span: sp,
        },
    ])
}

/// Builds data items and entry statements exercising all remaining `lower_m12.rs` paths.
///
/// # Arguments
///
/// * `syms` - `[prog_sym, udf_sym, iso_sym, loc_sym, lead_sym, trail_sym, both_sym]`.
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` fails.
fn build_m12_test_items_and_stmts(
    syms: [SymbolId; 7],
    sp: SourceSpan,
) -> Result<(Vec<HirDataItem>, Vec<HirStmt>)> {
    let [
        prog_sym,
        udf_sym,
        iso_sym,
        loc_sym,
        lead_sym,
        trail_sym,
        both_sym,
    ] = syms;
    let bin_ty = HirType::BinaryInt {
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        byte_width: 4,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let utf8_ty = HirType::Utf8 { byte_len: 8 };
    let nat_ty = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let items = vec![
        mk_ws_item(0, Some(prog_sym), 0, 4, bin_ty.clone(), sp),
        mk_ws_item(1, Some(prog_sym), 4, 8, alpha_ty.clone(), sp),
        mk_ws_item(2, Some(prog_sym), 12, 8, utf8_ty.clone(), sp),
        mk_ws_item(3, Some(prog_sym), 20, 8, nat_ty.clone(), sp),
    ];
    let dst_pl = mk_place(1, 4, alpha_ty, sp);
    let nat_pl = mk_place(3, 20, nat_ty, sp);
    let mut stmts = build_m12_trim_place_move_stmts(
        [lead_sym, trail_sym, both_sym, loc_sym],
        &dst_pl,
        &nat_pl,
        sp,
    );
    stmts.extend(build_m12_trim_figurative_move_stmts(loc_sym, &dst_pl, sp));
    let places = [
        mk_place(0, 0, bin_ty, sp),
        dst_pl,
        mk_place(2, 12, utf8_ty, sp),
    ];
    stmts.extend(build_m12_display_and_udf_stmts(
        [udf_sym, iso_sym, loc_sym],
        &places,
        sp,
    )?);
    Ok((items, stmts))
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

/// Builds `__M13_RT__:*` hooks covering `G:0`, line `"10"`, `IMP_GOBACK`, `SEC_EXIT`, and `UNKNOWN_CMD`.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `sp_rdy` - Early-line span.
/// * `sp_last` - Last-line span (`line_num == total_lines`).
fn build_m13_flow_and_sec_exit_hooks(
    pl: &HirPlace,
    sp_rdy: SourceSpan,
    sp_last: SourceSpan,
) -> Vec<HirStmt> {
    vec![
        mk_dbg(
            "G:0",
            "M13H",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg("10", "M13H", HirDebugContents::Spaces, sp_rdy),
        mk_dbg(
            "__M13_RT__:IMP_GOBACK",
            "PROCEDURE DIVISION",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:IMP_GOBACK",
            "PROCEDURE DIVISION",
            HirDebugContents::Spaces,
            sp_last,
        ),
        mk_dbg(
            "__M13_RT__:SEC_EXIT:0",
            "SEC-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SEC_EXIT:99",
            "SEC-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SEC_EXIT:bad",
            "SEC-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:UNKNOWN_CMD",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
    ]
}

/// Builds `__M13_RT__:*` hooks covering `SYNC_IO` and `NOTE_EC`.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `sp_rdy` - Source span.
fn build_m13_sync_io_and_ec_hooks(pl: &HirPlace, sp_rdy: SourceSpan) -> Vec<HirStmt> {
    vec![
        mk_dbg(
            "__M13_RT__:SYNC_IO:OPEN",
            "PAR-A\tF1",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SYNC_IO:READ",
            "F1",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SYNC_IO:CLOSE",
            "F1",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:NOTE_EC:15:DIVIDE",
            "PAR-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:NOTE_EC:15",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:NOTE_EC:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
    ]
}

/// Builds `__M13_RT__:PROF:*` hooks covering `FLUSH`, `ALT_FT`, `REG`, `ENTER`, `LEAVE`, and `OTHER`.
///
/// # Arguments
///
/// * `sp_rdy` - Source span.
fn build_m13_prof_hooks(sp_rdy: SourceSpan) -> Vec<HirStmt> {
    vec![
        mk_dbg(
            "__M13_RT__:PROF:FLUSH",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ALT_FT",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:0",
            "\t\t",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:0",
            "\t\t",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:4:ALT",
            "\tCALLEE\t",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:LEAVE:0:1",
            "\t\t",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:LEAVE:4",
            "\tCALLEE\t",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:LEAVE:bad:0",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:OTHER",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
    ]
}

/// Builds `__M13_RT__:TRACE:*` hooks covering `TOGGLE`, `EV`, `OTHER`, and `SET_EV`.
///
/// # Arguments
///
/// * `sp_rdy` - Active-trace source span.
/// * `sp_ntr` - `$SET NOTRACE` suppressed source span.
fn build_m13_trace_event_hooks(sp_rdy: SourceSpan, sp_ntr: SourceSpan) -> Vec<HirStmt> {
    vec![
        mk_dbg(
            "__M13_RT__:TRACE:TOGGLE:2",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:TOGGLE:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:2",
            "PAR-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:bad",
            "PAR-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:OTHER",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:2",
            "SUPPRESSED",
            HirDebugContents::Spaces,
            sp_ntr,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:SET_EV:2",
            "PAR-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
    ]
}

/// Inline COBOL fixture exercising Phase 4 `fast_decimal` codecs, ISO 2023 roundings, widths, `SIZE ERROR`, and `bb_cache`.
const PHASE4_FAST_DECIMAL_MLIR_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P4MLIR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-P1-S      PIC S9 COMP-3 VALUE -5.
01 WS-GLOB      PIC S9(5)V99 COMP-3 IS GLOBAL VALUE 1.00.
01 WS-P1-U      PIC 9 COMP-3 VALUE 5.
01 WS-P4-S      PIC S9(2)V99 COMP-3 VALUE -12.34.
01 WS-P4-U      PIC 9(2)V99 COMP-3 VALUE 12.34.
01 WS-P25-S     PIC S9(17)V9(8) COMP-3 VALUE -12345678901234567.12345678.
01 WS-C6-1      PIC 9 COMP-6 VALUE 7.
01 WS-C6-2      PIC 99 COMP-6 VALUE 42.
01 WS-C6-3      PIC 999 COMP-6 VALUE 314.
01 WS-C6-4      PIC 9(4) COMP-6 VALUE 2718.
01 WS-Z1        PIC 9 VALUE 8.
01 WS-Z4        PIC 99V99 VALUE 12.50.
01 WS-Z20       PIC 9(20) VALUE 12345678901234567890.
01 WS-B4-S      PIC S9(9) COMP-5 VALUE -100.
01 WS-B8-S      PIC S9(18) COMP-5 VALUE -1000.
01 WS-B8-U      PIC 9(18) COMP-5 VALUE 1000.
01 WS-BD-S      USAGE BINARY-DOUBLE VALUE -1000.
01 WS-BD-U      USAGE BINARY-DOUBLE UNSIGNED VALUE 1000.
01 WS-BL-S      USAGE BINARY-LONG VALUE -10.
01 WS-EXT       PIC S9(5)V99 COMP-3 EXTERNAL.
01 WS-BPIC      PIC S9(4) COMP VALUE 10.
01 WS-W31-A     PIC S9(23)V9(8) COMP-3 VALUE 12345678901234567890123.12345678.
01 WS-W31-B     PIC S9(23)V9(8) COMP-3 VALUE 3.00000000.
01 WS-W31-Q     PIC S9(23)V9(8) COMP-3 VALUE 0.
01 WS-W37-H     PIC S9(37) COMP-3 VALUE 9999999999999999999999999999999999999.
01 WS-W37-F     PIC S9V9(36) COMP-3 VALUE 1.500000000000000000000000000000000000.
01 WS-SE-CNT    PIC 9(4) COMP-5 VALUE 0.
01 WS-REDEF-A   PIC S9(5)V99 COMP-3 VALUE 10.00.
01 WS-REDEF-B   REDEFINES WS-REDEF-A PIC X(4).
01 WS-BASED     PIC S9(5)V99 COMP-3 BASED.
01 WS-GRP.
   05 WS-G-EL   PIC X VALUE 'A'.
   05 WS-G-C3   PIC S9(5)V99 COMP-3 OCCURS 2 TIMES.
66 WS-REN       RENAMES WS-G-EL.
LOCAL-STORAGE SECTION.
01 LS-P5        PIC S9(3)V99 COMP-3 VALUE 1.25.
LINKAGE SECTION.
01 LK-P5        PIC S9(3)V99 COMP-3.
PROCEDURE DIVISION.
    *> 1-byte & multi-byte COMP-3 / COMP-6 / Zoned loads & stores + bb_cache forwarding.
    COMPUTE WS-P4-S = WS-P1-S + WS-P4-S.
    COMPUTE WS-P4-S = WS-P1-S + WS-P1-U - WS-C6-1 + WS-C6-2 - WS-C6-3 + WS-C6-4.
    COMPUTE WS-P4-U = WS-P4-S + WS-Z1 + WS-Z4.
    COMPUTE WS-C6-1 = WS-P1-U.
    COMPUTE WS-C6-2 = WS-P4-U.
    COMPUTE WS-C6-3 = WS-P4-U.
    COMPUTE WS-C6-4 = WS-P4-U.
    COMPUTE WS-P1-S = - WS-P1-S.
    COMPUTE WS-P1-U = WS-Z1.
    COMPUTE WS-Z1 = WS-P1-U.
    COMPUTE WS-P25-S = WS-Z20 * 1.25 + LS-P5.
    COMPUTE WS-Z20 = WS-P25-S + 1.
    COMPUTE WS-REDEF-A = WS-P1-S + 1.
    *> BinaryNative (4/8 signed/unsigned + FullBinaryRange + Bits128 -> Bits64 coerce_signed_width Greater).
    COMPUTE WS-B8-S = WS-P4-S + WS-B8-S.
    COMPUTE WS-B8-U = WS-P4-U + WS-B8-U.
    COMPUTE WS-BD-S = WS-P4-S + WS-BD-S.
    COMPUTE WS-BD-U = WS-P4-U + WS-BD-U.
    COMPUTE WS-BL-S = WS-P25-S + 1.
    COMPUTE WS-B4-S = WS-P25-S + 1.
    COMPUTE WS-BPIC = WS-P4-S + 1.
    *> MOD and REM inside scaled COMP-3 expressions.
    COMPUTE WS-P4-S = WS-P4-S + FUNCTION MOD(WS-B4-S, 7) + FUNCTION REM(WS-B4-S, 5).
    *> All 8 ISO 2023 ROUNDED modes on Expr (diff < 0) and TopDiv (scale_shift < 0, == 0, > 0, Bits256).
    COMPUTE WS-P4-S ROUNDED MODE IS TRUNCATION = WS-P4-S * 1.111.
    COMPUTE WS-P4-S ROUNDED MODE IS PROHIBITED = WS-P4-S * 1.111
        ON SIZE ERROR ADD 1 TO WS-SE-CNT
    END-COMPUTE.
    COMPUTE WS-P4-S ROUNDED MODE IS AWAY-FROM-ZERO = WS-P4-S * 1.111.
    COMPUTE WS-P4-S ROUNDED MODE IS TOWARD-GREATER = WS-P4-S * 1.111.
    COMPUTE WS-P4-S ROUNDED MODE IS TOWARD-LESSER = WS-P4-S * 1.111.
    COMPUTE WS-P4-S ROUNDED MODE IS NEAREST-AWAY-FROM-ZERO = WS-P4-S * 1.111.
    COMPUTE WS-P4-S ROUNDED MODE IS NEAREST-TOWARD-ZERO = WS-P4-S * 1.111.
    COMPUTE WS-P4-S ROUNDED MODE IS NEAREST-EVEN = WS-P4-S * 1.111.
    *> TopDiv unguarded, cached ON SIZE ERROR, uncached NOT ON SIZE ERROR, and Bits256 multi-limb pow10.
    DIVIDE WS-P4-S BY 3 GIVING WS-P1-S.
    DIVIDE WS-P1-S BY 3 GIVING WS-P4-S.
    DIVIDE WS-W31-A BY WS-W31-B GIVING WS-W31-Q ROUNDED.
    DIVIDE WS-W37-H BY WS-W37-F GIVING WS-W31-Q ROUNDED
        ON SIZE ERROR ADD 1 TO WS-SE-CNT
    END-DIVIDE.
    DIVIDE WS-P4-S BY WS-P1-S GIVING WS-P4-S
        ON SIZE ERROR ADD 1 TO WS-SE-CNT
        NOT ON SIZE ERROR ADD 2 TO WS-SE-CNT
    END-DIVIDE.
    COMPUTE WS-G-C3(1) = WS-P4-S + 1.50.
    DIVIDE WS-P4-S BY 3 GIVING WS-G-C3(1).
    COMPUTE WS-G-C3(2) = WS-G-C3(1) * 2
        ON SIZE ERROR ADD 1 TO WS-SE-CNT
    END-COMPUTE.
    MOVE -999999999999999999999.99 TO WS-P25-S.
    *> All 6 relational operators in IF and PERFORM UNTIL with lhs_scale_up and rhs_scale_up.
    IF WS-P4-S = WS-P1-S ADD 1 TO WS-SE-CNT END-IF.
    IF WS-P4-S NOT = WS-P1-S ADD 1 TO WS-SE-CNT END-IF.
    IF WS-P1-S < WS-P4-S ADD 1 TO WS-SE-CNT END-IF.
    IF WS-P4-S <= WS-P25-S ADD 1 TO WS-SE-CNT END-IF.
    IF WS-P25-S > WS-P4-S ADD 1 TO WS-SE-CNT END-IF.
    IF WS-P4-S >= WS-P1-S ADD 1 TO WS-SE-CNT END-IF.
    PERFORM UNTIL WS-P4-S > 100.00
        ADD 50.25 TO WS-P4-S
    END-PERFORM.
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. P4NEST.
PROCEDURE DIVISION.
    COMPUTE WS-GLOB = WS-GLOB + 1.00.
    GOBACK.
END PROGRAM P4NEST.
END PROGRAM P4MLIR.
";

/// Inline COBOL fixture exercising Phase 5 fast numeric-edited `MOVE`, constant `RefMod`, and alphanumeric comparisons.
const PHASE5_FAST_EDITED_AND_ALPHA_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P5MLIR.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    DECIMAL-POINT IS COMMA.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-AMT-64    PIC S9(7)V99 COMP-3 VALUE -12345,67.
01 WS-INT-64    PIC 9(4) COMP-5 VALUE 42.
01 WS-AMT-128   PIC S9(21)V99 COMP-3 VALUE -123456789012345678901,23.
01 WS-SRC-38    PIC S9(36)V99 COMP-3 VALUE 1,00.
01 WS-ARR-GRP.
   05 WS-ARR-C3 PIC S9(5)V99 COMP-3 OCCURS 2 TIMES.
01 WS-ED-A      PIC $$$.$$$.$$9,99CR.
01 WS-ED-B      PIC ZZZ.ZZZ.ZZ9,99-.
01 WS-ED-RED    REDEFINES WS-ED-B PIC ZZZ.ZZZ.ZZ9,99-.
01 WS-ED-WIDE   PIC Z(21)9,99-.
01 WS-ED-38     PIC 9(38).
01 WS-C1        PIC X VALUE 'A'.
01 WS-C2        PIC X(2) VALUE 'AB'.
01 WS-C3        PIC X(3) VALUE 'ABC'.
01 WS-C4        PIC X(4) VALUE 'ABCD'.
01 WS-C5        PIC X(5) VALUE 'ABCDE'.
01 WS-C6        PIC X(6) VALUE 'ABCDEF'.
01 WS-C8        PIC X(8) VALUE 'ABCDEFGH'.
01 WS-C10       PIC X(10) VALUE 'REG_WEST  '.
01 WS-C20       PIC X(20) VALUE SPACES.
01 WS-NAT       PIC N(4) USAGE NATIONAL.
01 WS-CNT       PIC 9(4) COMP-5 VALUE 0.
01 WS-ODO-N     PIC 9(2) COMP-5 VALUE 2.
01 WS-ODO-GRP.
   05 WS-ODO-EL PIC X(2) OCCURS 1 TO 4 TIMES DEPENDING ON WS-ODO-N.
LINKAGE SECTION.
01 LK-ANY       PIC X ANY LENGTH.
PROCEDURE DIVISION USING LK-ANY.
    *> Fast edited MOVE (Bits64 cached load reuse across ED-A/ED-B + aliased REDEFINES + subscripted COMP-3 + Bits128 + 38-digit fallback).
    MOVE WS-AMT-64 TO WS-ED-A.
    MOVE WS-AMT-64 TO WS-ED-B.
    MOVE WS-AMT-64 TO WS-ED-RED.
    MOVE WS-ARR-C3(1) TO WS-ED-A.
    MOVE WS-ARR-C3(FUNCTION MOD(WS-CNT; 2) + 1) TO WS-ED-A.
    MOVE WS-AMT-128 TO WS-ED-WIDE.
    MOVE WS-SRC-38 TO WS-ED-WIDE.
    MOVE WS-AMT-128 TO WS-ED-38.
    ADD 1 TO WS-AMT-64 WS-AMT-128.
    COMPUTE WS-AMT-64 WS-AMT-128 = 1.
    MOVE SPACES TO WS-ED-A(1:2).
    MOVE WS-INT-64 TO WS-C8.
    MOVE FUNCTION LENGTH(WS-C8) TO WS-ED-WIDE.
    *> Constant RefMod off==1, off>1, omitted length, ANY LENGTH, and dynamic ODO group/element fallback.
    IF WS-ED-A(1:1) = '$' ADD 1 TO WS-CNT END-IF.
    IF WS-ED-A(15:2) = 'CR' ADD 1 TO WS-CNT END-IF.
    IF WS-ED-B(15:) NOT = '-' ADD 1 TO WS-CNT END-IF.
    IF LK-ANY(1:1) = 'A' ADD 1 TO WS-CNT END-IF.
    MOVE 'XY' TO WS-ODO-GRP(1:2).
    MOVE 'XY' TO WS-ODO-EL(1).
    MOVE N'A' TO WS-NAT(1:1).
    *> Fast alpha Eq / Ne across 1, 2, 4, 6-vs-8, 10-vs-8, SPACE, ZERO, BinaryInt, Const-vs-Const, and >16 fallback.
    IF WS-C1 = SPACE ADD 1 TO WS-CNT END-IF.
    IF WS-C2 NOT = 'XY' ADD 1 TO WS-CNT END-IF.
    IF WS-C4 = 'ABCD' ADD 1 TO WS-CNT END-IF.
    IF WS-C6 = 'ABCDEFGH' ADD 1 TO WS-CNT END-IF.
    IF 'ABCDEFGH' = WS-C6 ADD 1 TO WS-CNT END-IF.
    IF WS-C10 = 'REG_WEST' ADD 1 TO WS-CNT END-IF.
    IF 'AB' = 'AB' ADD 1 TO WS-CNT END-IF.
    IF WS-C20 = '12345678901234567890' ADD 1 TO WS-CNT END-IF.
    IF '12345678901234567890' = WS-C8 ADD 1 TO WS-CNT END-IF.
    IF WS-C8 = ZERO ADD 1 TO WS-CNT END-IF.
    IF WS-INT-64 = '0042' ADD 1 TO WS-CNT END-IF.
    *> Fast alpha Lt / Le / Gt / Ge across 1, 2, 3 (padded to 4), 4, 5 (padded to 8), 8, and >8 fallback.
    IF WS-C1 < 'Z' ADD 1 TO WS-CNT END-IF.
    IF WS-C2 <= 'ZZ' ADD 1 TO WS-CNT END-IF.
    IF WS-C3 > 'AAA' ADD 1 TO WS-CNT END-IF.
    IF WS-C4 >= 'AAAA' ADD 1 TO WS-CNT END-IF.
    IF WS-C5 < 'ZZZZZZZZ' ADD 1 TO WS-CNT END-IF.
    IF WS-C8 > '00000000' ADD 1 TO WS-CNT END-IF.
    IF WS-C10 < 'ZZZZZZZZZZ' ADD 1 TO WS-CNT END-IF.
    IF WS-CNT = 9999 STOP RUN RETURNING FUNCTION REM(WS-AMT-64; 1) END-IF.
    IF WS-CNT = 9998 STOP RUN RETURNING FUNCTION REM(1; WS-AMT-64) END-IF.
    GOBACK.
";

/// Inline COBOL fixture exercising Phase 6 inline `STRING`, `INSPECT TALLYING`/`REPLACING`, and `UNSTRING` fast paths and fallbacks.
const PHASE6_FAST_STRING_INSPECT_UNSTRING_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P6MLIR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-P1        PIC X(4) VALUE 'ACCT'.
01 WS-PA        PIC A(4) VALUE 'ABCD'.
01 WS-PAE       PIC XX/XX VALUE 'AB/CD'.
01 WS-PNE       PIC Z9.99 VALUE 12.34.
01 WS-PGRP.
   05 WS-PG1    PIC X(2) VALUE 'GR'.
01 WS-ZU        PIC 9(4) VALUE 1234.
01 WS-ZSL       PIC S9(3) SIGN LEADING SEPARATE VALUE -12.
01 WS-ZST       PIC S9(3) SIGN TRAILING SEPARATE VALUE +34.
01 WS-SZ        PIC S9(4) VALUE -123.
01 WS-REC       PIC X(16) VALUE SPACES.
01 WS-TINY      PIC X(3) VALUE SPACES.
01 WS-RJ        PIC X(8) JUSTIFIED RIGHT.
01 WS-T1        PIC X(6) VALUE SPACES.
01 WS-T2        PIC X(6) VALUE SPACES.
01 WS-D1        PIC X(2) VALUE SPACES.
01 WS-C1        PIC X VALUE '-'.
01 WS-PTR       PIC 9(4) COMP-5 VALUE 1.
01 WS-SCNT      PIC S9(9) COMP-5 VALUE 0.
01 WS-UCNT      USAGE BINARY-LONG UNSIGNED VALUE 0.
01 WS-ICNT      USAGE INDEX.
01 WS-WCNT      PIC S9(18) COMP-5 VALUE 0.
01 WS-TCNT      PIC S9(4) BINARY VALUE 0.
01 WS-ZCNT      PIC 9(4) VALUE 0.
01 WS-FCNT      PIC S9(4)V99 COMP-5 VALUE 0.
01 WS-NAT       PIC N(4) USAGE NATIONAL.
01 WS-NAT2      PIC N(4) USAGE NATIONAL.
LINKAGE SECTION.
01 LK-ANY       PIC X ANY LENGTH.
PROCEDURE DIVISION USING LK-ANY.
    *> 6.1 Fast STRING DELIMITED BY SIZE (1-byte, multi-byte, SPACE, static places, overflow clamping, ON/NOT ON OVERFLOW) + fallbacks.
    STRING WS-P1 DELIMITED BY SIZE
           '|' DELIMITED BY SIZE
           'XY' DELIMITED BY SIZE
           SPACE DELIMITED BY SIZE
           WS-PA DELIMITED BY SIZE
           WS-PAE DELIMITED BY SIZE
           WS-PNE DELIMITED BY SIZE
           WS-PGRP DELIMITED BY SIZE
           WS-ZU DELIMITED BY SIZE
           WS-ZSL DELIMITED BY SIZE
           WS-ZST DELIMITED BY SIZE
           INTO WS-REC
           NOT ON OVERFLOW ADD 1 TO WS-SCNT
    END-STRING.
    STRING 'ABC' DELIMITED BY SIZE
           'DEF' DELIMITED BY SIZE
           INTO WS-TINY
           ON OVERFLOW ADD 1 TO WS-SCNT
    END-STRING.
    STRING WS-P1 DELIMITED BY SIZE INTO WS-REC WITH POINTER WS-PTR.
    STRING WS-P1 DELIMITED BY SIZE INTO WS-REC(1:4).
    STRING WS-P1 DELIMITED BY SIZE INTO WS-RJ.
    STRING WS-P1 DELIMITED BY SIZE INTO LK-ANY.
    STRING WS-P1 DELIMITED BY ' ' INTO WS-REC
           NOT ON OVERFLOW ADD 1 TO WS-SCNT
    END-STRING.
    STRING ALL 'AB' DELIMITED BY SIZE INTO WS-REC.
    STRING WS-P1(1:2) DELIMITED BY SIZE INTO WS-REC.
    STRING WS-REC DELIMITED BY SIZE INTO WS-REC.
    STRING WS-SZ DELIMITED BY SIZE INTO WS-REC.
    STRING LK-ANY DELIMITED BY SIZE INTO WS-REC.
    STRING FUNCTION TRIM(WS-P1) DELIMITED BY SIZE INTO WS-REC.

    *> 6.2 Fast INSPECT TALLYING / REPLACING + fallbacks.
    INSPECT WS-REC TALLYING WS-SCNT FOR ALL '-'.
    INSPECT WS-REC TALLYING WS-UCNT FOR ALL SPACE.
    INSPECT WS-REC TALLYING WS-ICNT FOR ALL 'A'.
    INSPECT WS-REC REPLACING ALL '-' BY '_'.
    INSPECT WS-REC REPLACING ALL SPACE BY ZERO.
    INSPECT BACKWARD WS-REC TALLYING WS-SCNT FOR ALL '-'.
    INSPECT WS-SZ REPLACING ALL '1' BY '2'.
    INSPECT WS-NAT REPLACING ALL N'A' BY N'B'.
    INSPECT WS-REC CONVERTING 'a' TO 'A'.
    INSPECT BACKWARD WS-REC CONVERTING 'a' TO 'A'.
    IF WS-P1 = WS-T1
        ADD 1 TO WS-SCNT
    END-IF.
    MOVE WS-P1 TO RETURN-CODE.
    INSPECT WS-REC TALLYING WS-SCNT FOR ALL '-' REPLACING ALL '-' BY '_'.
    INSPECT WS-REC TALLYING WS-SCNT FOR LEADING '-'.
    INSPECT WS-REC TALLYING WS-SCNT FOR ALL '-' AFTER 'A'.
    INSPECT WS-REC TALLYING WS-SCNT FOR ALL '-' BEFORE 'Z'.
    INSPECT WS-REC TALLYING WS-ZCNT FOR ALL '-'.
    INSPECT WS-REC TALLYING WS-FCNT FOR ALL '-'.
    INSPECT WS-REC TALLYING WS-SCNT FOR ALL '--'.
    INSPECT WS-REC TALLYING WS-SCNT FOR ALL WS-C1.
    INSPECT WS-REC REPLACING FIRST '-' BY '_'.
    INSPECT WS-REC REPLACING ALL '-' BY '_' AFTER 'A'.
    INSPECT WS-REC REPLACING ALL '-' BY '_' BEFORE 'Z'.
    INSPECT WS-REC REPLACING ALL '--' BY '__'.
    INSPECT WS-REC REPLACING ALL '-' BY WS-C1.

    *> 6.3 Fast UNSTRING + fallbacks.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-T1 WS-T2
        ON OVERFLOW ADD 1 TO WS-SCNT
        NOT ON OVERFLOW ADD 1 TO WS-UCNT
    END-UNSTRING.
    UNSTRING WS-REC DELIMITED BY ALL SPACE INTO WS-T1.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-T1
        NOT ON OVERFLOW ADD 1 TO WS-SCNT
    END-UNSTRING.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-T1 WITH POINTER WS-PTR.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-T1 TALLYING IN WS-SCNT.
    UNSTRING WS-SZ DELIMITED BY '1' INTO WS-T1.
    UNSTRING WS-NAT DELIMITED BY N'|' INTO WS-NAT2.
    UNSTRING WS-REC INTO WS-T1.
    UNSTRING WS-REC DELIMITED BY '||' INTO WS-T1.
    UNSTRING WS-REC DELIMITED BY WS-C1 INTO WS-T1.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-T1 DELIMITER IN WS-D1.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-T1 COUNT IN WS-SCNT.
    UNSTRING WS-REC DELIMITED BY '||'
        INTO WS-T1 COUNT IN WS-WCNT
             WS-T2 COUNT IN WS-TCNT
        WITH POINTER WS-ICNT
        TALLYING IN WS-ZCNT.
    UNSTRING WS-REC DELIMITED BY '||' INTO WS-T1 WITH POINTER WS-ZCNT.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-REC.
    UNSTRING WS-REC DELIMITED BY '|' INTO WS-RJ.
    GOBACK.
";

/// Inline COBOL fixture exercising `EC-ALL` exception-tracking fallback guards on `STRING`, `INSPECT`, and `UNSTRING`.
const PHASE6_EC_ALL_FALLBACK_SRC: &str = "
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. P6EC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC X(4) VALUE 'A-B|'.
01 WS-B PIC X(4) VALUE SPACES.
01 WS-N PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
    STRING WS-A DELIMITED BY SIZE INTO WS-B.
    INSPECT WS-A TALLYING WS-N FOR ALL '-'.
    UNSTRING WS-A DELIMITED BY '|' INTO WS-B.
    STOP RUN.
";

/// Inline COBOL fixture exercising signed and EBCDIC `ZonedDisplay` codecs and hoisted `PERFORM` loops.
const PHASE5_ZONED_DISPLAY_DIALECTS_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P5ZDLOW.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-U        PIC 9(4) VALUE 12.
01 WS-ET       PIC S9(4)V99 VALUE -12.34.
01 WS-EL       PIC S9(4)V99 SIGN IS LEADING VALUE -5.25.
01 WS-ST       PIC S9(19)V9(6) SIGN IS TRAILING SEPARATE VALUE -10.500000.
01 WS-SL       PIC S9(4)V99 SIGN IS LEADING SEPARATE VALUE 3.75.
01 WS-SUB      PIC 9(4) COMP-5 VALUE 1.
01 WS-GRP.
   05 WS-TBL   PIC S9(3) OCCURS 2.
PROCEDURE DIVISION.
    MOVE 0 TO WS-TBL(1).
    ADD 0 TO WS-TBL(1).
    ADD 0 TO WS-ET.
    COMPUTE WS-EL = WS-EL + WS-SL - WS-U.
    MOVE 1.25 TO WS-SL.
    PERFORM VARYING WS-SUB FROM 1 BY 1 UNTIL WS-SUB > 3
        ADD 0 TO WS-ET
        COMPUTE WS-ST ROUNDED = WS-ST + WS-EL
    END-PERFORM.
    STOP RUN.
";

/// Inline COBOL fixture exercising ILP32 `USAGE INDEX`, 37-digit zoned `i256`, `AS` alias, tail `scf.if`, and `> 64 KiB` `.bss` items.
const WASM32_ILP32_COVERAGE_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. W32TEST AS 'W32-ALT'.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 IDX-A USAGE INDEX.
01 Z37 PIC 9(37) VALUE 1.
01 Z37-SC2 PIC 9(35)V99 VALUE 2.50.
01 S-BUF PIC X(16) VALUE 'A,B'.
01 S-OUT PIC X(8).
01 TBL-INIT.
   05 TI OCCURS 20000 TIMES PIC X(4) VALUE 'AAAA' 'BBBB'.
01 NAT-BIG PIC N(40000).
01 MIX-BIG.
   05 M1 PIC X(10) VALUE ZEROES.
   05 M2 PIC X(70000) VALUE SPACES.
PROCEDURE DIVISION.
    SET IDX-A TO 1.
    COMPUTE Z37 = Z37 + IDX-A.
    COMPUTE Z37 = Z37 + Z37-SC2.
    STRING 'HI' DELIMITED BY SIZE INTO S-OUT WITH POINTER IDX-A.
    UNSTRING S-BUF DELIMITED BY ',' INTO S-OUT WITH POINTER IDX-A TALLYING IN IDX-A.
    PERFORM P-TAIL-IF.
    GOBACK.
P-TAIL-IF.
    IF Z37 = 0
        NEXT SENTENCE
    ELSE
        PERFORM P-LEAF
    END-IF.
P-LEAF.
    ADD 1 TO Z37.
";
