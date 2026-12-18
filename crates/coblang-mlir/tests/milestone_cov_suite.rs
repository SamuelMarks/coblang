//! Comprehensive MLIR & LLVM lowering coverage suite for `ops`, `opt_fastpath`, `storage_init`,
//! `lower_m11`, `lower_m12`, `lower_m13`, `lower_m14`, `lower_m20`, and `lower_to_llvm`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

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

/// Covers remaining `RtDispatchTarget` symbol-name and return-kind metadata arms in `ops.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ops_rt_dispatch_target_remaining_arms() {
    assert_eq!(
        RtDispatchTarget::Utf8RefModOff.symbol_name(),
        "coblang_rt_utf8_refmod_off"
    );
    assert_eq!(
        RtDispatchTarget::Utf8RefModLen.symbol_name(),
        "coblang_rt_utf8_refmod_len"
    );
    assert_eq!(
        RtDispatchTarget::FileFhFcdPtr.symbol_name(),
        "coblang_rt_file_fh_fcd_ptr"
    );
    assert_eq!(
        RtDispatchTarget::FileFhKeydefPtr.symbol_name(),
        "coblang_rt_file_fh_keydef_ptr"
    );
    assert_eq!(
        RtDispatchTarget::M12LeaveModule.symbol_name(),
        "coblang_rt_m12_leave_module"
    );
    assert_eq!(
        RtDispatchTarget::UnstrByteFast.symbol_name(),
        "coblang_rt_unstring_byte_fast"
    );
    assert_eq!(
        RtDispatchTarget::Utf8RefModOff.return_kind(),
        RtReturnKind::I64
    );
    assert_eq!(
        RtDispatchTarget::FileFhFcdPtr.return_kind(),
        RtReturnKind::Ptr
    );
}

/// Covers `opt_fastpath.rs` alphanumeric self-move and division-compare rejection guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_move_and_div_cmp_guards() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("fp.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let interner = SymbolInterner::new();

    let alpha_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let src_pl = mk_place(1, 0, alpha_ty.clone(), sp);
    let dst_pl = mk_place(0, 0, alpha_ty, sp);
    assert!(
        try_classify_fast_move(
            &HirExpr::Place(src_pl),
            &dst_pl,
            None,
            DataItemId::new(0),
            HirProgramFormatting::default(),
        )
        .is_none()
    );

    let int_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dst_int = mk_place(0, 0, int_ty, sp);
    let leaf = HirExpr::Place(dst_int);
    let div_e = HirExpr::Binary {
        op: HirBinOp::Div,
        lhs: Box::new(leaf.clone()),
        rhs: Box::new(leaf.clone()),
        span: sp,
    };
    assert!(try_classify_fast_int_cmp(&div_e, &leaf, &interner).is_none());
    assert!(
        try_classify_fast_int_cmp(&leaf, &HirExpr::Neg(Box::new(div_e.clone())), &interner)
            .is_none()
    );
    let add_div_lhs = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(div_e.clone()),
        rhs: Box::new(leaf.clone()),
        span: sp,
    };
    let add_div_rhs = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(leaf.clone()),
        rhs: Box::new(div_e),
        span: sp,
    };
    assert!(try_classify_fast_int_cmp(&add_div_lhs, &leaf, &interner).is_none());
    assert!(try_classify_fast_int_cmp(&add_div_rhs, &leaf, &interner).is_none());
    Ok(())
}

/// Covers `opt_fastpath.rs` 63-bit depth and magnitude `Mul` guard rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_fastpath_mul_63bit_depth_and_magnitude_guards() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("fp_mul.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let one_sym = interner.intern("1")?;
    let big_sym = interner.intern("5000000000")?;

    let int_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dst_int = mk_place(0, 0, int_ty, sp);
    let one_e = mk_dec_const(
        one_sym,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let big_e = mk_dec_const(
        big_sym,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mut deep = one_e.clone();
    for _ in 0..5 {
        deep = HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(deep),
            rhs: Box::new(one_e.clone()),
            span: sp,
        };
    }
    for bad_lhs in [
        deep,
        HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(big_e.clone()),
            rhs: Box::new(one_e.clone()),
            span: sp,
        },
        HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(one_e.clone()),
            rhs: Box::new(big_e),
            span: sp,
        },
    ] {
        let mul = HirExpr::Binary {
            op: HirBinOp::Mul,
            lhs: Box::new(bad_lhs),
            rhs: Box::new(one_e.clone()),
            span: sp,
        };
        assert!(try_classify_fast_int_move(&dst_int, &mul, &interner).is_none());
    }
    Ok(())
}

/// Covers UDF-only LLVM lowering, `"val_u32"` C-ABI wrapper params, quoted `PROGRAM-ID`s, and UTF-8 open refmods.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn lower_to_llvm_udf_only_u32_c_abi_and_utf8_open_refmod() -> Result<()> {
    let udf_only_src = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. ONLY-UDF.
DATA DIVISION.
LINKAGE SECTION.
01 LK-R PIC S9(4) COMP-5.
PROCEDURE DIVISION RETURNING LK-R.
    MOVE 1 TO LK-R.
    GOBACK.
END FUNCTION ONLY-UDF.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let ir_udf = compile_and_lower_llvm("udf_only.cob", SourceFormat::Free, udf_only_src, &dcfg)?;
    assert!(ir_udf.contains("__coblang_rc_udf_0"));

    let c_abi_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. "c_u32_prog".
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-U8 PIC U(8) VALUE "hello".
01 WS-TBL.
   05 WS-EL OCCURS 2 TIMES INDEXED BY IDX-V PIC X(2).
LINKAGE SECTION.
01 LK-UBIN PIC 9(4) COMP-5.
01 LK-UZON PIC 9(4).
01 LK-B8   PIC S9(18) COMP-5.
01 LK-Z12  PIC S9(12).
01 LK-ANY  PIC X ANY LENGTH.
PROCEDURE DIVISION USING BY VALUE LK-UBIN LK-UZON LK-B8 LK-Z12 BY REFERENCE LK-ANY.
    SET IDX-V TO 1.
    DISPLAY WS-U8(2:).
    CALL "ext_idx" USING BY VALUE IDX-V.
    GOBACK.
END PROGRAM "c_u32_prog".

IDENTIFICATION DIVISION.
PROGRAM-ID. 'sgl_q_prog'.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM 'sgl_q_prog'.
"#;
    let ir_c = compile_and_lower_llvm("c_u32.cob", SourceFormat::Free, c_abi_src, &dcfg)?;
    assert!(ir_c.contains("coblang_rt_utf8_refmod_len"));
    assert!(ir_c.contains("c_u32_prog"));
    Ok(())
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

/// Covers `lower_m11` (`FileFhFcd`/`Keydef`, `place_has_dynamic_odo` children), `lower_m14`, and `lower_m20` `OdoLengthProbe`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_m11_m14_m20_synthetic_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("m14s.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M14S")?;

    let (unsigned_native, items) = build_synthetic_m11_m14_items(psym, sp)?;
    let mut prog = empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        items,
        sp,
    );
    prog.alphabets.push(HirAlphabetTable {
        name: psym,
        ranks: vec![0_u8; 256],
    });
    prog.files.push(build_synthetic_m14_file(psym, sp));
    prog.entry_statements = build_synthetic_m11_m14_m20_stmts(psym, &unsigned_native, sp);
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    let _ignored =
        lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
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

/// Covers all remaining lines and branches in `lower_m12.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_m12_all_remaining_paths() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("m12t.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M12T")?;
    let syms = [
        prog_sym,
        interner.intern("MYUDF")?,
        interner.intern("__ISO2023__")?,
        interner.intern("M12T; ")?,
        interner.intern("LEADING")?,
        interner.intern("TRAILING")?,
        interner.intern("BOTH")?,
    ];
    let (items, stmts) = build_m12_test_items_and_stmts(syms, sp)?;

    for (charset, curr) in [
        (HirInternalCharset::Ascii, '$'),
        (HirInternalCharset::Ebcdic, '£'),
    ] {
        let fmt = HirProgramFormatting {
            internal_charset: charset,
            currency_symbol: curr,
            ..HirProgramFormatting::default()
        };
        let mut prog = empty_prog(prog_sym, fmt, HirPerformStyle::IsoStack, items.clone(), sp);
        prog.entry_statements.clone_from(&stmts);
        let mut bad_child = prog.clone();
        bad_child.id = ProgramUnitId::new(1);
        bad_child.name = SymbolId::new(99_999);
        bad_child.entry_statements = vec![HirStmt::Return {
            mode: HirReturnMode::ExitProgram,
            code: None,
            span: sp,
        }];
        prog.nested.push(bad_child);
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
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

/// Builds `__M13_RT__:TRACE:CONT:*` hooks across `READY`/`RESET`/`CONTINUE`/`MOVE` spans.
///
/// # Arguments
///
/// * `spans` - `&[sp_rdy, sp_rst, sp_cnt, sp_mov, sp_rdy_now, sp_rst_now]`.
fn build_m13_trace_cont_hooks(spans: &[SourceSpan; 6]) -> Vec<HirStmt> {
    let [sp_rdy, sp_rst, sp_cnt, sp_mov, sp_rdy_now, sp_rst_now] = *spans;
    vec![
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rst,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_rst,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_cnt,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_cnt,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_mov,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rdy_now,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rst_now,
        ),
    ]
}

/// Builds `__M13_RT__:DUMP:*` and `__M13_RT__:MEM:*` hooks.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `sp_rdy` - Source span.
fn build_m13_dump_and_mem_hooks(pl: &HirPlace, sp_rdy: SourceSpan) -> Vec<HirStmt> {
    vec![
        mk_dbg(
            "__M13_RT__:DUMP:ENTER:1",
            "\tJan 01",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:ENTER:0",
            "\tJan 01",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:LOC",
            "PAR-A\tMOVE",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:LEAVE",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:VAR:1:1:0",
            "WS-A",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:VAR:bad",
            "WS-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:OTHER",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:MEM:INIT",
            "WS-A",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:MEM:INIT",
            "WS-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg("__M13_RT__:MEM:CHECK", "", HirDebugContents::Spaces, sp_rdy),
        mk_dbg("__M13_RT__:MEM:OTHER", "", HirDebugContents::Spaces, sp_rdy),
    ]
}

/// Concatenates all M13 runtime control, profiling, trace, dump, and memory-check hooks.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `spans` - `&[sp_rdy, sp_rst, sp_cnt, sp_mov, sp_ntr, sp_rdy_now, sp_rst_now]`.
fn build_all_m13_hooks(pl: &HirPlace, spans: &[SourceSpan; 7]) -> Vec<HirStmt> {
    let [
        sp_rdy,
        sp_rst,
        sp_cnt,
        sp_mov,
        sp_ntr,
        sp_rdy_now,
        sp_rst_now,
    ] = *spans;
    let mut hooks = build_m13_flow_and_sec_exit_hooks(pl, sp_rdy, sp_ntr);
    hooks.extend(build_m13_sync_io_and_ec_hooks(pl, sp_rdy));
    hooks.extend(build_m13_prof_hooks(sp_rdy));
    hooks.extend(build_m13_trace_event_hooks(sp_rdy, sp_ntr));
    hooks.extend(build_m13_trace_cont_hooks(&[
        sp_rdy, sp_rst, sp_cnt, sp_mov, sp_rdy_now, sp_rst_now,
    ]));
    hooks.extend(build_m13_dump_and_mem_hooks(pl, sp_rdy));
    hooks
}

/// Registers the M13 `$SET TRACE` fixture in `sm` and returns all 7 statement [`SourceSpan`]s.
///
/// # Arguments
///
/// * `sm` - Target [`SourceMap`].
///
/// # Errors
///
/// Returns `CoblangError` if `SourceMap::add_file` fails.
fn build_m13_hook_spans(sm: &mut SourceMap) -> Result<[SourceSpan; 7]> {
    let src_text = "      $SET FOO TRACE\n      $set trace\n      $Set trace\n      *c\n       READY TRACE.\n       RESET TRACE.\n       CONTINUE.\n       MOVE A TO B.\n       READY NOW.\n       RESET NOW.\n      $SET NOTRACE\n       CONTINUE.";
    let fid = sm.add_file(String::from("dir/m13h.cob"), String::from(src_text))?;
    let span_at = |needle: &str| {
        let off = u32::try_from(src_text.find(needle).unwrap_or(0)).unwrap_or(0);
        SourceSpan::new(
            fid,
            ByteOffset::new(off),
            ByteLength::new(8),
            ExpansionId::ROOT,
        )
    };
    let ntr_off = u32::try_from(src_text.rfind("CONTINUE").unwrap_or(0)).unwrap_or(0);
    let sp_ntr = SourceSpan::new(
        fid,
        ByteOffset::new(ntr_off),
        ByteLength::new(8),
        ExpansionId::ROOT,
    );
    Ok([
        span_at("READY TRACE"),
        span_at("RESET TRACE"),
        span_at("CONTINUE"),
        span_at("MOVE A"),
        sp_ntr,
        span_at("READY NOW"),
        span_at("RESET NOW"),
    ])
}

/// Covers all `__M13_RT__:*` runtime control hooks, `$SET` trace overrides, and last-line `PROCEDURE DIVISION`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_m13_all_hooks_and_last_line_proc_div() -> Result<()> {
    let mut sm = SourceMap::new();
    let spans = build_m13_hook_spans(&mut sm)?;
    let sp_rdy = spans[0];

    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M13H")?;
    let par_sym = interner.intern("PAR-A")?;
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let item = mk_ws_item(0, Some(prog_sym), 0, 8, alpha_ty.clone(), sp_rdy);
    let pl = mk_place(0, 0, alpha_ty, sp_rdy);
    let hooks = build_all_m13_hooks(&pl, &spans);

    for (style, name_sym, empty_procs) in [
        (HirPerformStyle::IsoStack, prog_sym, false),
        (
            HirPerformStyle::OsVsContinuation,
            SymbolId::new(88_888),
            false,
        ),
        (HirPerformStyle::IsoStack, prog_sym, true),
    ] {
        let mut prog = empty_prog(
            name_sym,
            HirProgramFormatting::default(),
            style,
            vec![item.clone()],
            sp_rdy,
        );
        if empty_procs {
            prog.entry_statements.clone_from(&hooks);
        } else {
            prog.procedures = vec![HirParagraph {
                id: ProcedureId::new(0),
                name: par_sym,
                kind: HirProcKind::Paragraph,
                segment_priority: 0,
                section_end: ProcedureId::new(0),
                statements: hooks.clone(),
                span: sp_rdy,
            }];
        }
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Builds the synthetic [`HirProgram`] for 4-byte `HirType::Index` and `HasDynamicOdo` init-plan tests.
///
/// # Arguments
///
/// * `psym` - Program and item [`SymbolId`].
/// * `two_sym` - Decimal `"2"` [`SymbolId`].
/// * `odo_grp_ty` - `HasDynamicOdo` group [`HirType`].
/// * `sp` - Source span.
fn build_storage_init_edge_prog(
    psym: SymbolId,
    two_sym: SymbolId,
    odo_grp_ty: &HirType,
    sp: SourceSpan,
) -> HirProgram {
    let mut idx_def = mk_ws_item(0, Some(psym), 0, 4, HirType::Index, sp);
    idx_def.total_byte_size = 4;
    let mut idx_val = mk_ws_item(1, Some(psym), 0, 4, HirType::Index, sp);
    idx_val.initial_value = Some(HirConstValue::Decimal {
        text: two_sym,
        scale: ScaleFactor::ZERO,
        sign: HirDecimalSign::UnsignedOrEmbedded,
    });

    let mut g_no_val = mk_ws_item(2, Some(psym), 0, 8, odo_grp_ty.clone(), sp);
    g_no_val.initial_value = None;

    let mut g_bdd = mk_ws_item(3, Some(psym), 0, 8, odo_grp_ty.clone(), sp);
    g_bdd.initial_value = Some(HirConstValue::Bytes(vec![b'A', b'B']));
    g_bdd.children = vec![DataItemId::new(4)];
    let mut ch_bdd = mk_ws_item(4, Some(psym), 0, 4, HirType::Index, sp);
    ch_bdd.level = LevelNumber::Hierarchy(5);
    ch_bdd.parent = Some(DataItemId::new(3));
    let sib = mk_ws_item(5, Some(psym), 0, 8, HirType::Index, sp);

    let mut g_unb = mk_ws_item(6, Some(psym), 0, 8, odo_grp_ty.clone(), sp);
    g_unb.initial_value = Some(HirConstValue::Bytes(vec![b'X']));
    g_unb.children = vec![DataItemId::new(7)];
    let mut ch_unb = mk_ws_item(7, Some(psym), 0, 4, HirType::Index, sp);
    ch_unb.level = LevelNumber::Hierarchy(5);
    ch_unb.parent = Some(DataItemId::new(6));
    ch_unb.dimensions = vec![HirOccursDim {
        min: 0,
        max: u32::MAX,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];

    empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        vec![
            idx_def, idx_val, g_no_val, g_bdd, ch_bdd, sib, g_unb, ch_unb,
        ],
        sp,
    )
}

/// Covers 4-byte `HirType::Index` slice encoding and refmod/`HasDynamicOdo` `build_serialized_init_plan` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn storage_init_short_index_and_init_plan_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("si.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("SI")?;
    let two_sym = interner.intern("2")?;

    let odo_grp_ty = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
    let prog = build_storage_init_edge_prog(psym, two_sym, &odo_grp_ty, sp);
    let _ignored = build_program_storage_plan(&prog, "si_prog", &sm, &interner)?;

    let rm = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    for id_num in [999_u32, 2, 3, 6] {
        let mut p_rm = mk_place(id_num, 0, odo_grp_ty.clone(), sp);
        p_rm.refmod.clone_from(&rm);
        let _ignored = build_serialized_init_plan(
            &p_rm,
            HirInitFiller::IncludeFiller,
            HirInitValueMode::RestoreValue,
            &prog,
            &interner,
        )?;
        let p_plain = mk_place(id_num, 0, odo_grp_ty.clone(), sp);
        let _ignored = build_serialized_init_plan(
            &p_plain,
            HirInitFiller::ExcludeFiller,
            HirInitValueMode::RestoreValue,
            &prog,
            &interner,
        )?;
    }
    Ok(())
}

/// Covers `EXHIBIT`, `traceall`, and `SEARCH ALL` lowering with bounds and section/goback checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn sema_exhibit_traceall_and_search_all_suite() -> Result<()> {
    let mut cfg1 = DialectConfig::for_dialect(Dialect::Gnu);
    cfg1.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.subscript_scope = SubscriptCheckScope::MaxStatic;
    cfg1.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
    for k in [
        coblang_diag::FeatureRuleKey::Traceall,
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
    ] {
        cfg1.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let src1 = "
>>TURN EC-BOUNDS CHECKING ON
>>TURN REF-MOD-ZERO-LENGTH CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. TRCALL1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I9  PIC S9(9) COMP VALUE -42.
01 WS-X   PIC X(6) VALUE 'ABCDEF'.
01 WS-CNT PIC 9(2) VALUE 1.
01 WS-TBL.
   05 WS-ROW OCCURS 4 TIMES ASCENDING KEY IS WS-KEY INDEXED BY IDX-A.
      10 WS-KEY PIC X(2).
PROCEDURE DIVISION.
MAIN-SEC SECTION.
MAIN-PAR.
    READY TRACE.
    EXHIBIT NAMED WS-I9 WS-X 'LIT'.
    SET IDX-A TO 1.
    SEARCH ALL WS-ROW WHEN WS-KEY(IDX-A) = 'CC' MOVE 4 TO WS-CNT END-SEARCH.
    RESET TRACE.
    STOP RUN.
";
    let _ignored = compile_and_lower_llvm("trcall1.cob", SourceFormat::Free, src1, &cfg1)?;
    Ok(())
}

/// Covers `-fprof`, `-fdump`, `-fmemory-check`, and `EC-SIZE-*` recursive lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn sema_prof_fdump_memory_check_and_ec_size_suite() -> Result<()> {
    let mut cfg2 = DialectConfig::for_dialect(Dialect::Gnu);
    cfg2.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg2.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg2.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg2.dump_divisions_mask.enable_all();
    cfg2.memory_check_policy = coblang_diag::MemoryCheckPolicy::AllStorage;
    for k in [
        coblang_diag::FeatureRuleKey::Prof,
        coblang_diag::FeatureRuleKey::StackCheck,
        coblang_diag::FeatureRuleKey::EcSizeOverflow,
        coblang_diag::FeatureRuleKey::EcSizeTruncation,
        coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
        coblang_diag::FeatureRuleKey::EcSizeExponentiation,
    ] {
        cfg2.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let src2 = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PROFDMP1 IS RECURSIVE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC S9(4) VALUE 10.
01 WS-B PIC S9(4) VALUE 2.
01 WS-N PIC 9(2) VALUE 2.
01 WS-STR PIC X(10) VALUE 'ABCDEFGHIJ'.
01 WS-GRP.
   05 WS-ELEM PIC X(4) OCCURS 1 TO 4 TIMES DEPENDING ON WS-N.
PROCEDURE DIVISION.
SEC-ONE SECTION.
PAR-ONE.
    IF (WS-A / WS-B) > 1
        MOVE WS-STR(WS-A / 5 : WS-B ** 1) TO WS-ELEM(WS-B / 1)
    END-IF.
    PERFORM SEC-TWO.
    GOBACK.
SEC-TWO SECTION.
PAR-TWO.
    EXIT SECTION.
END PROGRAM PROFDMP1.
";
    let _ignored = compile_and_lower_llvm("profdmp1.cob", SourceFormat::Free, src2, &cfg2)?;
    Ok(())
}

/// Builds a native-endian `BinaryInt` [`HirPlace`] for Phase 3 `opt_fastpath` tests.
///
/// # Arguments
///
/// * `bw` - Byte width.
/// * `digs` - `PIC` digit count.
/// * `scale` - Decimal scale factor.
/// * `sign` - [`Signedness`].
/// * `trunc` - [`TruncationPolicy`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
fn mk_phase3_bin_place(
    bw: u8,
    digs: u8,
    scale: i16,
    sign: Signedness,
    trunc: TruncationPolicy,
    sp: SourceSpan,
) -> Result<HirPlace> {
    Ok(mk_place(
        0,
        0,
        HirType::BinaryInt {
            byte_width: bw,
            digits: DigitCount::try_new(digs)?,
            scale: ScaleFactor::try_new(scale)?,
            sign,
            endian: BinaryEndianness::Native,
            trunc,
        },
        sp,
    ))
}

/// Builds an [`HirExpr::M12Call`] node for Phase 3 and Phase 4 fast-path planner tests.
///
/// # Arguments
///
/// * `callee` - [`HirM12Callee`] target.
/// * `args` - Call arguments.
/// * `refmod` - Optional post-call [`HirRefMod`].
/// * `return_ty` - Return [`HirType`].
/// * `location_sym` - Location [`SymbolId`].
/// * `sp` - Source span.
fn mk_m12_expr(
    callee: HirM12Callee,
    args: Vec<HirM12Arg>,
    refmod: Option<HirRefMod>,
    return_ty: &HirType,
    location_sym: SymbolId,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee,
        args,
        refmod,
        return_ty: return_ty.clone(),
        location_sym,
        span: sp,
    }))
}

/// Builds an unscaled native `FullBinaryRange` `BinaryInt` [`HirPlace`].
///
/// # Arguments
///
/// * `bw` - Byte width.
/// * `digs` - `PIC` digit count.
/// * `sign` - [`Signedness`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` fails.
fn mk_full_bin_place(bw: u8, digs: u8, sign: Signedness, sp: SourceSpan) -> Result<HirPlace> {
    mk_phase3_bin_place(bw, digs, 0, sign, TruncationPolicy::FullBinaryRange, sp)
}

/// Exercises Phase 3 `opt_fastpath` `HirType::Index` and accepted `FUNCTION MOD`/`REM` plans.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_index_and_mod_rem_acceptance() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let idx_pl = mk_place(0, 0, HirType::Index, sp);
    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let s4_sc2 = mk_phase3_bin_place(
        4,
        9,
        2,
        Signedness::Signed,
        TruncationPolicy::FullBinaryRange,
        sp,
    )?;
    let c3 = mk_uint_const(sym_3, sp);

    let idx_plan = try_classify_fast_int_move(&idx_pl, &c3, &interner);
    assert_eq!(idx_plan.as_ref().map(|p| p.width), Some(FastIntWidth::I64));
    assert!(idx_plan.is_some_and(|p| !p.expr.has_div()));
    assert!(
        try_classify_fast_int_move(&s4_pl, &HirExpr::Place(idx_pl.clone()), &interner).is_some()
    );
    assert!(try_classify_fast_int_move(&s4_sc2, &HirExpr::Place(idx_pl), &interner).is_none());

    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let rem_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Rem.to_abi_code(),
    };
    let args = vec![
        HirM12Arg::Expr(HirExpr::Place(s4_pl.clone())),
        HirM12Arg::Expr(c3.clone()),
    ];
    let mod_ok = mk_m12_expr(
        mod_cal,
        args.clone(),
        None,
        &s8_pl.effective_ty,
        sym_loc,
        sp,
    );
    let rem_ok = mk_m12_expr(rem_cal, args, None, &s8_pl.effective_ty, sym_loc, sp);
    assert_ne!(
        ModuloSemantics::FlooredIsoMod,
        ModuloSemantics::TruncatedIsoRem
    );
    assert_eq!(
        try_classify_fast_int_move(&s4_pl, &mod_ok, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    assert_eq!(
        try_classify_fast_int_move(&s4_pl, &rem_ok, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    let mod_mul = mk_bin_expr(HirBinOp::Mul, mod_ok, c3, sp);
    assert_eq!(
        try_classify_fast_int_move(&s4_pl, &mod_mul, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    Ok(())
}

/// Exercises Phase 3 `opt_fastpath` `MOD`/`REM` target-scale, `refmod`, UDF, and non-modulo callee rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mod_rem_callee_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_udf = interner.intern("MYUDF")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let s4_sc2 = mk_phase3_bin_place(
        4,
        9,
        2,
        Signedness::Signed,
        TruncationPolicy::FullBinaryRange,
        sp,
    )?;
    let c3 = mk_uint_const(sym_3, sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let abs_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Abs.to_abi_code(),
    };
    let ret_ty = &s8_pl.effective_ty;
    let mod_ok = mk_m12_expr(
        mod_cal.clone(),
        vec![
            HirM12Arg::Expr(HirExpr::Place(s4_pl.clone())),
            HirM12Arg::Expr(c3.clone()),
        ],
        None,
        ret_ty,
        sym_loc,
        sp,
    );
    assert!(try_classify_fast_int_move(&s4_sc2, &mod_ok, &interner).is_none());

    let rm_some = Some(HirRefMod {
        offset: Box::new(c3.clone()),
        length: None,
    });
    let two_c3 = vec![HirM12Arg::Expr(c3.clone()), HirM12Arg::Expr(c3.clone())];
    for bad_call in [
        mk_m12_expr(mod_cal, two_c3.clone(), rm_some, ret_ty, sym_loc, sp),
        mk_m12_expr(
            HirM12Callee::UserDefined {
                external_name: sym_udf,
            },
            two_c3,
            None,
            ret_ty,
            sym_loc,
            sp,
        ),
        mk_m12_expr(
            abs_cal,
            vec![HirM12Arg::Expr(c3)],
            None,
            ret_ty,
            sym_loc,
            sp,
        ),
    ] {
        assert!(try_classify_fast_int_move(&s4_pl, &bad_call, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 3 `opt_fastpath` `MOD` arity, `Omitted`, and `LengthOf` argument-shape rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mod_rem_arity_and_arg_shape_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let ret_ty = &s8_pl.effective_ty;

    for bad_args in [
        vec![HirM12Arg::Expr(c3.clone())],
        vec![HirM12Arg::Omitted, HirM12Arg::Expr(c3.clone())],
        vec![
            HirM12Arg::Expr(HirExpr::LengthOf(s4_pl.clone())),
            HirM12Arg::Expr(c3.clone()),
        ],
        vec![
            HirM12Arg::Expr(c3),
            HirM12Arg::Expr(HirExpr::LengthOf(s4_pl.clone())),
        ],
    ] {
        let bad_call = mk_m12_expr(mod_cal.clone(), bad_args, None, ret_ty, sym_loc, sp);
        assert!(try_classify_fast_int_move(&s4_pl, &bad_call, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 3 `opt_fastpath` `MOD`/`REM` nested-division and unbounded `u64` operand rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mod_rem_div_and_u64_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let u8_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let div_s4 = mk_bin_expr(HirBinOp::Div, HirExpr::Place(s4_pl.clone()), c3.clone(), sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let ret_ty = &s8_pl.effective_ty;

    for (lhs_e, rhs_e) in [
        (div_s4.clone(), c3.clone()),
        (c3.clone(), div_s4),
        (HirExpr::Place(u8_pl.clone()), c3.clone()),
        (c3, HirExpr::Place(u8_pl)),
    ] {
        let bad_call = mk_m12_expr(
            mod_cal.clone(),
            vec![HirM12Arg::Expr(lhs_e), HirM12Arg::Expr(rhs_e)],
            None,
            ret_ty,
            sym_loc,
            sp,
        );
        assert!(try_classify_fast_int_move(&s4_pl, &bad_call, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 3 `FastIntWidth::{I64, I128}` interval bounds across `Neg`, `Add`, `Sub`, and `Div`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_neg_add_sub_div_width_bounds() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_neg1 = interner.intern("-1")?;
    let sym_u63 = interner.intern("9223372036854775808")?;
    let sp = mk_span(FileId::new(0));

    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let u8_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let c_neg1 = mk_dec_const(sym_neg1, ScaleFactor::ZERO, HirDecimalSign::Negative, sp);
    let c_u63 = mk_uint_const(sym_u63, sp);

    for wide_e in [
        c_u63,
        HirExpr::Neg(Box::new(HirExpr::Place(u8_pl.clone()))),
        HirExpr::Neg(Box::new(HirExpr::Place(s8_pl.clone()))),
        mk_bin_expr(HirBinOp::Add, HirExpr::Place(u8_pl.clone()), c3.clone(), sp),
        mk_bin_expr(HirBinOp::Add, c3.clone(), HirExpr::Place(u8_pl), sp),
        mk_bin_expr(HirBinOp::Add, HirExpr::Place(s8_pl.clone()), c_neg1, sp),
        mk_bin_expr(HirBinOp::Div, HirExpr::Place(s8_pl.clone()), c3.clone(), sp),
    ] {
        assert_eq!(
            try_classify_fast_int_move(&s8_pl, &wide_e, &interner).map(|p| p.width),
            Some(FastIntWidth::I128)
        );
    }

    assert_eq!(
        try_classify_fast_int_move(
            &s8_pl,
            &HirExpr::Neg(Box::new(HirExpr::Place(s4_pl.clone()))),
            &interner
        )
        .map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    for narrow_e in [
        mk_bin_expr(HirBinOp::Sub, HirExpr::Place(s4_pl.clone()), c3.clone(), sp),
        mk_bin_expr(HirBinOp::Div, HirExpr::Place(s4_pl.clone()), c3, sp),
    ] {
        assert_eq!(
            try_classify_fast_int_move(&s4_pl, &narrow_e, &interner).map(|p| p.width),
            Some(FastIntWidth::I64)
        );
    }
    Ok(())
}

/// Exercises Phase 3 `FastIntWidth::I128` promotion for wide `Mul` and `IntModRem` operands.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_mul_and_mod_i128_width_bounds() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sym_u63 = interner.intern("9223372036854775808")?;
    let sym_loc = interner.intern("P; ; 1")?;
    let sp = mk_span(FileId::new(0));

    let u4_pl = mk_full_bin_place(4, 9, Signedness::Unsigned, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let c3 = mk_uint_const(sym_3, sp);
    let c_u63 = mk_uint_const(sym_u63, sp);
    let mod_cal = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let u4_sq = mk_bin_expr(
        HirBinOp::Mul,
        HirExpr::Place(u4_pl.clone()),
        HirExpr::Place(u4_pl),
        sp,
    );
    let mod_div_i128 = mk_m12_expr(
        mod_cal.clone(),
        vec![HirM12Arg::Expr(c_u63.clone()), HirM12Arg::Expr(c3.clone())],
        None,
        &s8_pl.effective_ty,
        sym_loc,
        sp,
    );
    let mod_den_i128 = mk_m12_expr(
        mod_cal,
        vec![HirM12Arg::Expr(c3), HirM12Arg::Expr(c_u63)],
        None,
        &s8_pl.effective_ty,
        sym_loc,
        sp,
    );
    for e128 in [u4_sq, mod_div_i128, mod_den_i128] {
        assert_eq!(
            try_classify_fast_int_move(&s8_pl, &e128, &interner).map(|p| p.width),
            Some(FastIntWidth::I128)
        );
    }
    Ok(())
}

/// Exercises Phase 3 `FastIntWidth` across unsigned/PIC-modulo targets and `select_fast_cmp_width`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_opt_fastpath_target_trunc_and_cmp_widths() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let sym_3 = interner.intern("3")?;
    let sp = mk_span(FileId::new(0));

    let idx_pl = mk_place(0, 0, HirType::Index, sp);
    let s4_pl = mk_full_bin_place(4, 9, Signedness::Signed, sp)?;
    let u4_pl = mk_full_bin_place(4, 9, Signedness::Unsigned, sp)?;
    let s8_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let u8_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let narrow_pic_pl = mk_phase3_bin_place(
        4,
        9,
        0,
        Signedness::Signed,
        TruncationPolicy::TruncateToPic,
        sp,
    )?;
    let wide_pic_pl = mk_phase3_bin_place(
        8,
        19,
        0,
        Signedness::Signed,
        TruncationPolicy::TruncateToPic,
        sp,
    )?;
    let c3 = mk_uint_const(sym_3, sp);

    assert_eq!(
        try_classify_fast_int_move(&u4_pl, &HirExpr::Place(s8_pl), &interner).map(|p| p.width),
        Some(FastIntWidth::I128)
    );
    assert_eq!(
        try_classify_fast_int_move(&u4_pl, &HirExpr::Place(s4_pl.clone()), &interner)
            .map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    assert_eq!(
        try_classify_fast_int_move(&u8_pl, &HirExpr::Place(s4_pl), &interner).map(|p| p.width),
        Some(FastIntWidth::I128)
    );
    assert_eq!(
        try_classify_fast_int_move(&narrow_pic_pl, &c3, &interner).map(|p| p.width),
        Some(FastIntWidth::I64)
    );
    assert_eq!(
        try_classify_fast_int_move(&wide_pic_pl, &c3, &interner).map(|p| p.width),
        Some(FastIntWidth::I128)
    );

    assert!(matches!(
        try_classify_fast_int_cmp(&HirExpr::Place(idx_pl), &c3, &interner),
        Some((left_64, right_64)) if select_fast_cmp_width(&left_64, &right_64) == FastIntWidth::I64
    ));
    assert!(matches!(
        try_classify_fast_int_cmp(&HirExpr::Place(u8_pl), &c3, &interner),
        Some((left_128, right_128))
            if select_fast_cmp_width(&left_128, &right_128) == FastIntWidth::I128
                && select_fast_cmp_width(&right_128, &left_128) == FastIntWidth::I128
    ));
    Ok(())
}

/// Exercises Phase 3 MLIR/LLVM lowering for `INDEXED BY`, `FUNCTION MOD`/`REM` (with/without `>>TURN`), and static/dynamic `OCCURS` subscripts.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase3_mlir_lowering_mod_rem_index_and_static_subscripts() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let src_no_ec = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P3FAST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I        PIC S9(9) COMP-5 VALUE 7.
01 WS-J        PIC S9(9) COMP-5 VALUE 2.
01 WS-R4       PIC S9(9) COMP-5 VALUE 0.
01 WS-R8       PIC S9(18) COMP-5 VALUE 0.
01 WS-PIC      PIC S9(9) COMP VALUE 0.
01 WS-DEC      PIC S9(5)V99 COMP-3 VALUE 12.50.
01 WS-TBL.
   05 WS-CH    PIC X OCCURS 8 TIMES INDEXED BY IDX-1.
   05 WS-MAT   OCCURS 4 TIMES INDEXED BY IDX-M1.
      10 WS-CELL PIC S9(9) COMP-5 OCCURS 4 TIMES INDEXED BY IDX-M2.
PROCEDURE DIVISION.
    MOVE 'A' TO WS-CH(1).
    MOVE 'B' TO WS-CH(2).
    MOVE 'C' TO WS-CH(WS-I).
    COMPUTE WS-CELL(1, 1) = 10.
    COMPUTE WS-CELL(2, WS-J) = WS-I / WS-J.
    COMPUTE WS-CELL(WS-I, WS-J) = FUNCTION MOD(WS-I, 4) + FUNCTION REM(WS-I, -3).
    MOVE WS-CH(FUNCTION MOD(WS-I, 4) + 1) TO WS-CH(FUNCTION REM(WS-I, 4) + 1).
    MOVE WS-CH(FUNCTION MOD(WS-DEC, 2) + 1) TO WS-CH(FUNCTION MOD(2, WS-DEC) + 1).
    MOVE WS-CH(FUNCTION ABS(WS-I)) TO WS-CH(1).
    COMPUTE WS-R8 = FUNCTION MOD(WS-I, 3).
    COMPUTE WS-PIC = FUNCTION REM(WS-I, 3).
    SET IDX-1 TO 1.
    SET IDX-1 UP BY 2.
    SET IDX-1 DOWN BY 1.
    IF IDX-1 > 4 OR FUNCTION MOD(WS-I, 2) = 0
        ADD 1 TO WS-R4
    END-IF.
    STOP RUN.
";
    let llvm_no_ec = compile_and_lower_llvm("p3fast.cob", SourceFormat::Free, src_no_ec, &cfg)?;
    assert!(llvm_no_ec.contains("llvm.srem"));

    let src_with_ec = "
>>TURN EC-ARGUMENT-FUNCTION CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. P3EC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I   PIC S9(9) COMP-5 VALUE 7.
01 WS-Z   PIC S9(9) COMP-5 VALUE 0.
01 WS-OUT PIC S9(9) COMP-5 VALUE 0.
01 WS-ARR.
   05 WS-EL PIC X OCCURS 4 TIMES.
PROCEDURE DIVISION.
DECLARATIVES.
EC-SEC SECTION.
    USE AFTER EXCEPTION EC-ARGUMENT-FUNCTION.
EC-PAR.
    ADD 1 TO WS-OUT.
    RESUME AT NEXT STATEMENT.
END DECLARATIVES.
MAIN-SEC SECTION.
MAIN-PAR.
    MOVE FUNCTION MOD(WS-I, WS-Z) TO WS-OUT.
    MOVE WS-EL(FUNCTION REM(WS-I, WS-Z) + 1) TO WS-EL(1).
    IF FUNCTION MOD(WS-I, WS-Z) = 0
        ADD 1 TO WS-OUT
    END-IF.
    STOP RUN.
";
    let llvm_ec = compile_and_lower_llvm("p3ec.cob", SourceFormat::Free, src_with_ec, &cfg)?;
    assert!(llvm_ec.contains("coblang_rt_m13_debug_prepare"));
    Ok(())
}

/// Builds synthetic HIR subscript expressions (`ZERO`, negative, 19-digit, and `M12Call` guard variants).
///
/// # Arguments
///
/// * `syms` - `[sym_neg2, sym_19d, sym_udf, sym_loc]`.
/// * `sp` - Source span.
fn build_phase3_synthetic_subscript_exprs(syms: [SymbolId; 4], sp: SourceSpan) -> Vec<HirExpr> {
    let [sym_neg2, sym_19d, sym_udf, sym_loc] = syms;
    let one_c = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let neg_c = mk_dec_const(sym_neg2, ScaleFactor::ZERO, HirDecimalSign::Negative, sp);
    let big_c = mk_dec_const(
        sym_19d,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mod_callee = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let a2 = HirType::Alphanumeric {
        byte_len: 2,
        justified: JustifiedSpec::Left,
    };
    let m12_rm = mk_m12_expr(
        mod_callee.clone(),
        vec![
            HirM12Arg::Expr(one_c.clone()),
            HirM12Arg::Expr(one_c.clone()),
        ],
        Some(HirRefMod {
            offset: Box::new(one_c.clone()),
            length: None,
        }),
        &a2,
        sym_loc,
        sp,
    );
    let m12_1arg = mk_m12_expr(
        mod_callee,
        vec![HirM12Arg::Expr(one_c.clone())],
        None,
        &HirType::Index,
        sym_loc,
        sp,
    );
    let m12_udf = mk_m12_expr(
        HirM12Callee::UserDefined {
            external_name: sym_udf,
        },
        Vec::new(),
        None,
        &HirType::Index,
        sym_loc,
        sp,
    );
    vec![one_c, neg_c, big_c, m12_rm, m12_1arg, m12_udf]
}

/// Exercises Phase 3 synthetic HIR subscript constants (`ZERO`, negative, 19-digit) and `M12Call` subscript guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn phase3_synthetic_hir_subscript_constants_and_m12_guards() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let src_base = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P3SYN.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-TBL.
   05 WS-CH PIC X OCCURS 8 TIMES.
PROCEDURE DIVISION.
    STOP RUN.
";
    let (sm, mut interner, mut hir) = compile_free_cobol_hir("p3syn.cob", src_base, &cfg)?;
    let syms = [
        interner.intern("-2")?,
        interner.intern("9999999999999999999")?,
        interner.intern("EXTUDF")?,
        interner.intern("P3FAST; ; 1")?,
    ];
    if let Some(p0) = hir.0.programs.first_mut() {
        let sp = p0.span;
        if let Some((ch_idx, ch_item)) = p0
            .data_items
            .iter()
            .enumerate()
            .find(|(_, it)| !it.dimensions.is_empty() && it.ty.static_byte_size() == 1)
        {
            let ch_id = DataItemId::new(u32::try_from(ch_idx).unwrap_or(0));
            let ch_ty = ch_item.ty.clone();
            let zero_c = HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::Zero),
                span: sp,
            };
            for sub_e in build_phase3_synthetic_subscript_exprs(syms, sp) {
                let pl = HirPlace {
                    item: ch_id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: vec![(sub_e, 1)],
                    refmod: None,
                    effective_ty: ch_ty.clone(),
                    check_mask: ExceptionCheckMask::default(),
                    span: sp,
                };
                p0.entry_statements.insert(
                    0,
                    HirStmt::Move {
                        src: zero_c.clone(),
                        dst: pl,
                        span: sp,
                    },
                );
            }
        }
    }
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    Ok(())
}

/// Builds the [`HirProgram`] fixture for Phase 4 `fast_decimal` load/store/expr classification tests.
///
/// # Arguments
///
/// * `psym` - Program [`SymbolId`].
/// * `sp` - Source span.
fn build_phase4_domain_prog(psym: SymbolId, sp: SourceSpan) -> HirProgram {
    use coblang_hir::{
        HirParamLengthMode, HirParamOptionality, HirParamSource, HirPassingMode, HirUsingParam,
    };

    let mut prog = empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        Vec::new(),
        sp,
    );
    prog.pic_l_depending
        .insert(DataItemId::new(90), (DataItemId::new(0), 1));
    prog.using_params.push(HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::AnyLength,
        item: DataItemId::new(91),
        span: sp,
    });
    prog.using_params.push(HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::Fixed,
        item: DataItemId::new(92),
        span: sp,
    });
    prog
}

/// Builds a binary [`HirExpr::Binary`] node.
///
/// # Arguments
///
/// * `op` - [`HirBinOp`] operator.
/// * `lhs` - Left operand expression.
/// * `rhs` - Right operand expression.
/// * `sp` - Source span.
fn mk_bin_expr(op: HirBinOp, lhs: HirExpr, rhs: HirExpr, sp: SourceSpan) -> HirExpr {
    HirExpr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        span: sp,
    }
}

/// Exercises Phase 4 `FastNumericWidth`, `PackedSignRule`, and `ScaleAlignPlan::try_align` domain boundaries.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_width_sign_and_scale_align_domain() {
    assert_eq!(
        FastNumericWidth::from_max_digits(0),
        Some(FastNumericWidth::Bits64)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(18),
        Some(FastNumericWidth::Bits64)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(19),
        Some(FastNumericWidth::Bits128)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(37),
        Some(FastNumericWidth::Bits128)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(38),
        Some(FastNumericWidth::Bits256)
    );
    assert_eq!(
        FastNumericWidth::from_max_digits(75),
        Some(FastNumericWidth::Bits256)
    );
    assert_eq!(FastNumericWidth::from_max_digits(76), None);

    assert_eq!(FastNumericWidth::Bits64.bit_width(), 64);
    assert_eq!(FastNumericWidth::Bits128.bit_width(), 128);
    assert_eq!(FastNumericWidth::Bits256.bit_width(), 256);
    assert_eq!(FastNumericWidth::Bits64.max_safe_digits(), 18);
    assert_eq!(FastNumericWidth::Bits128.max_safe_digits(), 37);
    assert_eq!(FastNumericWidth::Bits256.max_safe_digits(), 75);

    assert!(PackedSignRule::SignedStandard.is_signed());
    assert!(!PackedSignRule::UnsignedStandardF.is_signed());
    assert!(!PackedSignRule::UnsignedComp6NoSignNibble.is_signed());

    assert!(ScaleAlignPlan::try_align((-200, 5), (100, 5), 0).is_none());
    assert!(ScaleAlignPlan::try_align((100, 5), (-200, 5), 0).is_none());
    assert!(ScaleAlignPlan::try_align((0, 40), (40, 40), 1).is_none());
    assert!(ScaleAlignPlan::try_align((0, 0), (75, 0), 0).is_none());
    assert!(ScaleAlignPlan::try_align((75, 0), (0, 0), 0).is_none());
    assert!(ScaleAlignPlan::try_align((2, 5), (4, 7), 1).is_some());
}

/// Exercises Phase 4 `FastDecimalStoreKind::BinaryNative` signedness, stored width, and digit accessors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_binary_store_kind_accessors() -> Result<()> {
    let d3 = DigitCount::try_new(3)?;
    for (sk, exp_sign, exp_w, exp_max_d) in [
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 1,
                sign: Signedness::Signed,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            3_u8,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 2,
                sign: Signedness::Unsigned,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits64,
            5,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 4,
                sign: Signedness::Signed,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            10,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 8,
                sign: Signedness::Signed,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            19,
        ),
        (
            FastDecimalStoreKind::BinaryNative {
                byte_width: 8,
                sign: Signedness::Unsigned,
                digits: d3,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits128,
            20,
        ),
    ] {
        assert_eq!(sk.signedness(), exp_sign);
        assert_eq!(sk.stored_width(), exp_w);
        assert_eq!(sk.to_load_kind_and_digits().1, exp_max_d);
    }
    Ok(())
}

/// Exercises Phase 4 `PackedBcd` and `UnsignedAsciiZoned` store-kind accessors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_bcd_and_zoned_store_kind_accessors() -> Result<()> {
    use coblang_common::PackedByteLen;

    let narrow_len = PackedByteLen::try_new(2)?;
    let wide_len = PackedByteLen::try_new(12)?;
    let d3 = DigitCount::try_new(3)?;
    let d23 = DigitCount::try_new(23)?;
    for (sk, exp_sign, exp_w, exp_max_d) in [
        (
            FastDecimalStoreKind::PackedBcd {
                byte_len: narrow_len,
                digits: d3,
                sign_rule: PackedSignRule::SignedStandard,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            3_u8,
        ),
        (
            FastDecimalStoreKind::PackedBcd {
                byte_len: wide_len,
                digits: d23,
                sign_rule: PackedSignRule::UnsignedStandardF,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits128,
            23,
        ),
        (
            FastDecimalStoreKind::UnsignedAsciiZoned {
                byte_len: 3,
                digits: d3,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits64,
            3,
        ),
        (
            FastDecimalStoreKind::UnsignedAsciiZoned {
                byte_len: 23,
                digits: d23,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits128,
            23,
        ),
    ] {
        assert_eq!(sk.signedness(), exp_sign);
        assert_eq!(sk.stored_width(), exp_w);
        assert_eq!(sk.to_load_kind_and_digits().1, exp_max_d);
    }
    Ok(())
}

/// Builds a `StandardComp3` `PackedDecimal` [`HirPlace`].
///
/// # Arguments
///
/// * `id_num` - Target item numeric ID.
/// * `digits` - `PIC` digit count.
/// * `scale` - Decimal scale factor.
/// * `sign` - [`Signedness`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
fn mk_c3_place(
    id_num: u32,
    digits: u8,
    scale: i16,
    sign: Signedness,
    sp: SourceSpan,
) -> Result<HirPlace> {
    Ok(mk_place(
        id_num,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(digits)?,
            scale: ScaleFactor::try_new(scale)?,
            sign,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        sp,
    ))
}

/// Builds an unsigned `RetainZero` `ZonedDecimal` [`HirPlace`].
///
/// # Arguments
///
/// * `id_num` - Target item numeric ID.
/// * `digits` - `PIC` digit count.
/// * `scale` - Decimal scale factor.
/// * `sp` - Source span.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
fn mk_unsigned_zoned_place(
    id_num: u32,
    digits: u8,
    scale: i16,
    sp: SourceSpan,
) -> Result<HirPlace> {
    Ok(mk_place(
        id_num,
        0,
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(digits)?,
            scale: ScaleFactor::try_new(scale)?,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    ))
}

/// Exercises Phase 4 `classify_fast_decimal_load`/`store` place, `pic_l_depending`, and `USING` parameter guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_place_and_param_load_store_rejections() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);
    let mut rm_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let c3_ty = rm_pl.effective_ty.clone();
    rm_pl.refmod = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    for rej_pl in [
        rm_pl,
        mk_place(90, 0, c3_ty.clone(), sp),
        mk_place(91, 0, c3_ty, sp),
    ] {
        assert!(classify_fast_decimal_load(&rej_pl, &prog).is_none());
        assert!(classify_fast_decimal_store(&rej_pl, &prog).is_none());
    }
    let fixed_idx = mk_place(92, 0, HirType::Index, sp);
    assert!(classify_fast_decimal_load(&fixed_idx, &prog).is_some());
    assert!(classify_fast_decimal_store(&fixed_idx, &prog).is_none());
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_load`/`store` unsupported `HirType` and 38-digit store rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_type_load_store_rejections() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    for bad_ty in [
        HirType::BinaryInt {
            byte_width: 3,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::BigEndian,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirType::PackedDecimal {
            digits: DigitCount::try_new(38)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::BlankWhenZero,
        },
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(38)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirType::Pointer,
    ] {
        let pl = mk_place(1, 0, bad_ty, sp);
        assert!(classify_fast_decimal_load(&pl, &prog).is_none());
        assert!(classify_fast_decimal_store(&pl, &prog).is_none());
    }
    let bin_38_pl = mk_phase3_bin_place(
        8,
        38,
        0,
        Signedness::Signed,
        TruncationPolicy::TruncateToPic,
        sp,
    )?;
    assert!(classify_fast_decimal_load(&bin_38_pl, &prog).is_some());
    assert!(classify_fast_decimal_store(&bin_38_pl, &prog).is_none());
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_load` and `classify_fast_decimal_store` accepted storage types.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_load_and_store_acceptances() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    for bw in [1_u8, 2, 4, 8] {
        for sgn in [Signedness::Signed, Signedness::Unsigned] {
            let pl = mk_phase3_bin_place(bw, 4, 0, sgn, TruncationPolicy::FullBinaryRange, sp)?;
            assert!(classify_fast_decimal_load(&pl, &prog).is_some());
            assert!(classify_fast_decimal_store(&pl, &prog).is_some());
        }
    }

    let z0_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    for good_ty in [
        HirType::PackedDecimal {
            digits: DigitCount::try_new(7)?,
            scale: ScaleFactor::try_new(2)?,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::PackedDecimal {
            digits: DigitCount::try_new(6)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::PackedDecimal {
            digits: DigitCount::try_new(5)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::UnsignedComp6,
        },
        z0_ty.clone(),
        HirType::ZonedDecimal {
            digits: DigitCount::try_new(4)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
    ] {
        let pl = mk_place(1, 0, good_ty, sp);
        assert!(classify_fast_decimal_load(&pl, &prog).is_some());
        assert!(classify_fast_decimal_store(&pl, &prog).is_some());
    }

    let mut ebcdic_prog = prog;
    ebcdic_prog.formatting.internal_charset = HirInternalCharset::Ebcdic;
    let z0_pl = mk_place(1, 0, z0_ty, sp);
    assert!(classify_fast_decimal_load(&z0_pl, &ebcdic_prog).is_some());
    assert!(classify_fast_decimal_store(&z0_pl, &ebcdic_prog).is_some());
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` on literals, places, `LengthOf`, and unary `Neg`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_leaf_and_unary_expr_classification() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_neg5 = interner.intern("-5")?;
    let sym_bad = interner.intern("not_num")?;
    let sym_huge = interner.intern("340282366920938463463374607431768211455")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let ptr_pl = mk_place(5, 0, HirType::Pointer, sp);
    let zero_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_uint_const(sym_12, sp);
    let neg5_txt_e = mk_uint_const(sym_neg5, sp);
    let neg12_sgn_e = mk_dec_const(sym_12, ScaleFactor::ZERO, HirDecimalSign::Negative, sp);
    let bad_dec_e = mk_uint_const(sym_bad, sp);
    let huge_dec_e = mk_uint_const(sym_huge, sp);

    for ok_e in [
        zero_e,
        dec12_e.clone(),
        neg5_txt_e,
        neg12_sgn_e,
        HirExpr::Neg(Box::new(dec12_e)),
    ] {
        assert!(classify_fast_decimal_expr(&ok_e, &prog, &interner).is_some());
    }
    for rej_e in [
        space_e.clone(),
        bad_dec_e,
        huge_dec_e,
        HirExpr::Place(ptr_pl),
        HirExpr::LengthOf(c3_pl),
        HirExpr::Neg(Box::new(space_e)),
    ] {
        assert!(classify_fast_decimal_expr(&rej_e, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` binary `Add`/`Sub`/`Mul`/`Div` rejection boundaries.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_binary_expr_classification() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_dec_const(
        sym_12,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mul_74d_sc0 = mk_bin_expr(HirBinOp::Mul, d37_sc38_e.clone(), d37_neg38_e.clone(), sp);

    for rej_bin in [
        mk_bin_expr(HirBinOp::Add, space_e.clone(), dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Sub, dec12_e.clone(), space_e.clone(), sp),
        mk_bin_expr(HirBinOp::Add, d37_sc38_e.clone(), d37_neg38_e.clone(), sp),
        mk_bin_expr(HirBinOp::Mul, space_e.clone(), dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Mul, dec12_e.clone(), space_e, sp),
        mk_bin_expr(HirBinOp::Mul, d37_sc38_e.clone(), d37_sc38_e, sp),
        mk_bin_expr(HirBinOp::Mul, d37_neg38_e.clone(), d37_neg38_e, sp),
        mk_bin_expr(HirBinOp::Mul, mul_74d_sc0, dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Div, dec12_e.clone(), dec12_e, sp),
    ] {
        assert!(classify_fast_decimal_expr(&rej_bin, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` `MOD`/`REM` acceptance and `refmod`/callee/arity rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_m12_mod_rem_accept_and_callee_guards() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_udf = interner.intern("UDF4")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let dec12_e = mk_uint_const(sym_12, sp);
    let mod_c = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let rem_c = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Rem.to_abi_code(),
    };
    let idx_ty = &HirType::Index;
    let two_12 = vec![
        HirM12Arg::Expr(dec12_e.clone()),
        HirM12Arg::Expr(dec12_e.clone()),
    ];
    for cal in [mod_c.clone(), rem_c] {
        let ok_call = mk_m12_expr(cal, two_12.clone(), None, idx_ty, psym, sp);
        assert!(classify_fast_decimal_expr(&ok_call, &prog, &interner).is_some());
    }

    let rm_zero = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    let one_12 = vec![HirM12Arg::Expr(dec12_e)];
    for (cal, args, rm) in [
        (mod_c.clone(), two_12, rm_zero),
        (
            HirM12Callee::UserDefined {
                external_name: sym_udf,
            },
            one_12.clone(),
            None,
        ),
        (
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::Abs.to_abi_code(),
            },
            one_12.clone(),
            None,
        ),
        (mod_c, one_12, None),
    ] {
        let bad_m12 = mk_m12_expr(cal, args, rm, idx_ty, psym, sp);
        assert!(classify_fast_decimal_expr(&bad_m12, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `classify_fast_decimal_expr` `MOD` non-numeric, scaled, and 19-digit operand guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_m12_mod_rem_operand_guards() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_19d = interner.intern("1234567890123456789")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_dec_const(
        sym_12,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d19_e = mk_dec_const(
        sym_19d,
        ScaleFactor::ZERO,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let c3_pl = mk_place(
        1,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(7)?,
            scale: ScaleFactor::try_new(2)?,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        sp,
    );
    let mod_c = HirM12Callee::Intrinsic {
        abi_code: IntrinsicId::Mod.to_abi_code(),
    };
    let idx_ty = &HirType::Index;

    for (lhs_e, rhs_e) in [
        (space_e.clone(), dec12_e.clone()),
        (dec12_e.clone(), space_e),
        (HirExpr::Place(c3_pl.clone()), dec12_e.clone()),
        (dec12_e.clone(), HirExpr::Place(c3_pl)),
        (d19_e.clone(), dec12_e.clone()),
        (dec12_e, d19_e),
    ] {
        let call = mk_m12_expr(
            mod_c.clone(),
            vec![HirM12Arg::Expr(lhs_e), HirM12Arg::Expr(rhs_e)],
            None,
            idx_ty,
            psym,
            sp,
        );
        assert!(classify_fast_decimal_expr(&call, &prog, &interner).is_none());
    }
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_arith` target store guards and non-numeric `Div` operands.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_arith_target_and_div_operand_guards() -> Result<()> {
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let ptr_pl = mk_place(5, 0, HirType::Pointer, sp);
    let u8_bin_pl = mk_full_bin_place(8, 18, Signedness::Unsigned, sp)?;
    let s8_bin_pl = mk_full_bin_place(8, 18, Signedness::Signed, sp)?;
    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_uint_const(sym_12, sp);

    assert!(
        try_classify_fast_decimal_arith(&ptr_pl, HirRounding::Truncate, &dec12_e, &prog, &interner)
            .is_none()
    );
    for ok_dst in [&u8_bin_pl, &s8_bin_pl] {
        assert!(
            try_classify_fast_decimal_arith(
                ok_dst,
                HirRounding::Truncate,
                &dec12_e,
                &prog,
                &interner
            )
            .is_some()
        );
    }
    for bad_rhs in [
        space_e.clone(),
        mk_bin_expr(HirBinOp::Div, space_e.clone(), dec12_e.clone(), sp),
        mk_bin_expr(HirBinOp::Div, dec12_e, space_e, sp),
    ] {
        assert!(
            try_classify_fast_decimal_arith(
                &c3_pl,
                HirRounding::Truncate,
                &bad_rhs,
                &prog,
                &interner
            )
            .is_none()
        );
    }
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_arith` `TopDiv` shift and digit-width boundary checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_arith_top_div_scale_bounds() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let c6_pl = mk_place(
        2,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(5)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::UnsignedComp6,
        },
        sp,
    );
    let dec12_e = mk_uint_const(sym_12, sp);
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );

    for (dst, lhs_e, rhs_e, exp_some) in [
        (&c6_pl, d37_neg38_e.clone(), d37_sc38_e.clone(), false),
        (&c6_pl, d37_sc38_e, d37_neg38_e.clone(), false),
        (&c6_pl, HirExpr::Place(c3_pl.clone()), dec12_e.clone(), true),
        (&c3_pl, d37_neg38_e, dec12_e, false),
    ] {
        let div_e = mk_bin_expr(HirBinOp::Div, lhs_e, rhs_e, sp);
        assert_eq!(
            try_classify_fast_decimal_arith(dst, HirRounding::Truncate, &div_e, &prog, &interner)
                .is_some(),
            exp_some
        );
    }
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_arith` non-division scale-diff and `req_digits > 75` bounds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_arith_scaled_expr_bounds() -> Result<()> {
    use coblang_hir::Comp6Mode;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let c6_pl = mk_place(
        2,
        0,
        HirType::PackedDecimal {
            digits: DigitCount::try_new(5)?,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::UnsignedComp6,
        },
        sp,
    );
    let dst_sc38_pl = mk_c3_place(8, 5, 38, Signedness::Signed, sp)?;
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let mul_74d_sc0 = mk_bin_expr(HirBinOp::Mul, d37_sc38_e, d37_neg38_e.clone(), sp);

    assert!(
        try_classify_fast_decimal_arith(
            &dst_sc38_pl,
            HirRounding::Truncate,
            &d37_neg38_e,
            &prog,
            &interner
        )
        .is_none()
    );
    assert!(
        try_classify_fast_decimal_arith(
            &c3_pl,
            HirRounding::Truncate,
            &mul_74d_sc0,
            &prog,
            &interner
        )
        .is_none()
    );
    assert!(
        try_classify_fast_decimal_arith(
            &c6_pl,
            HirRounding::Truncate,
            &HirExpr::Place(c3_pl),
            &prog,
            &interner
        )
        .is_some()
    );
    Ok(())
}

/// Exercises Phase 4 `try_classify_fast_decimal_cmp` and `GnuCOBOL` raw-zoned `ZERO` compare guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_cmp_and_raw_zoned_zero_guard() -> Result<()> {
    use coblang_hir::HirDisplayStyle;

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P4DOM")?;
    let sym_12 = interner.intern("12")?;
    let sym_37d = interner.intern("9999999999999999999999999999999999999")?;
    let sp = mk_span(FileId::new(0));
    let prog = build_phase4_domain_prog(psym, sp);

    let c3_pl = mk_c3_place(1, 7, 2, Signedness::Signed, sp)?;
    let z0_pl = mk_unsigned_zoned_place(3, 4, 0, sp)?;
    let z2_pl = mk_unsigned_zoned_place(4, 4, 2, sp)?;
    let zero_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };
    let space_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    let dec12_e = mk_uint_const(sym_12, sp);
    let d37_sc38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );
    let d37_neg38_e = mk_dec_const(
        sym_37d,
        ScaleFactor::try_new(-38)?,
        HirDecimalSign::UnsignedOrEmbedded,
        sp,
    );

    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z0_pl.clone()), &zero_e, &prog, &interner)
            .is_none()
    );
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z0_pl.clone()), &dec12_e, &prog, &interner)
            .is_some()
    );
    assert!(
        try_classify_fast_decimal_cmp(&zero_e, &HirExpr::Place(z0_pl.clone()), &prog, &interner)
            .is_none()
    );
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z2_pl), &zero_e, &prog, &interner).is_some()
    );
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(c3_pl), &zero_e, &prog, &interner).is_some()
    );
    let mut iso_prog = prog.clone();
    iso_prog.formatting.display_style = HirDisplayStyle::IsoPicWidth;
    assert!(
        try_classify_fast_decimal_cmp(&HirExpr::Place(z0_pl), &zero_e, &iso_prog, &interner)
            .is_some()
    );
    assert!(try_classify_fast_decimal_cmp(&space_e, &dec12_e, &prog, &interner).is_none());
    assert!(try_classify_fast_decimal_cmp(&dec12_e, &space_e, &prog, &interner).is_none());
    assert!(try_classify_fast_decimal_cmp(&d37_sc38_e, &d37_neg38_e, &prog, &interner).is_none());
    Ok(())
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

/// Exercises Phase 4 MLIR/LLVM lowering across all BCD/Zoned/Binary codecs, all 8 ISO roundings, `Bits64`/`Bits128`/`Bits256`, `SIZE ERROR`, and `bb_cache`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase4_fast_decimal_mlir_lowering_all_codecs_roundings_and_caches() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    cfg.max_pic_digits = 38;
    for k in [
        coblang_diag::FeatureRuleKey::Comp6,
        coblang_diag::FeatureRuleKey::AllocateStatement,
    ] {
        cfg.feature_rules.insert(k, FeatureDisposition::Ok);
    }
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "p4mlir.cob",
        Path::new("."),
        PHASE4_FAST_DECIMAL_MLIR_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &cfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &cfg, &mut interner, &mut sink)?;
    if let Some(p0) = hir.0.programs.first_mut() {
        let sp = p0.span;
        let next_id = DataItemId::new(u32::try_from(p0.data_items.len()).unwrap_or(0));
        let mut syn_occ = mk_ws_item(next_id.as_u32(), None, 0, 8, HirType::Index, sp);
        syn_occ.dimensions = vec![HirOccursDim {
            min: 1,
            max: 2,
            element_byte_stride: 8,
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
        }];
        syn_occ.total_byte_size = 16;
        p0.data_items.push(syn_occ);
    }
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_ir = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    assert!(llvm_ir.to_mlir_text().contains("i256"));
    Ok(())
}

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

/// Injects synthetic `NumericEdited` fallback `MOVE` targets (`expected_byte_len != byte_len` and empty `edit_ops`).
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Scratch working-storage item numeric ID.
/// * `z_expr` - Constant `0` source expression.
fn inject_phase5_numeric_edited_edge_stmts(p0: &mut HirProgram, ws_idx_u32: u32, z_expr: &HirExpr) {
    let sp = p0.span;
    let bad_ne_pl = mk_place(
        ws_idx_u32,
        0,
        HirType::NumericEdited {
            byte_len: 99,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            edit_ops: vec![coblang_hir::PicEditOp::DigitSlot],
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    let unsup_ne_pl = mk_place(
        ws_idx_u32,
        0,
        HirType::NumericEdited {
            byte_len: 1,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Unsigned,
            edit_ops: Vec::new(),
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    for ne_dst in [bad_ne_pl, unsup_ne_pl] {
        p0.entry_statements.insert(
            0,
            HirStmt::Move {
                src: z_expr.clone(),
                dst: ne_dst,
                span: sp,
            },
        );
    }
}

/// Injects `pic_l_depending` (`WS-C6`) and 18-byte constant `RefMod` (`WS-C20`) alpha comparison edges.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Depending-on item numeric ID.
/// * `one_expr` - Constant `1` expression.
/// * `sym_18` - Interned `"18"` [`SymbolId`].
fn inject_phase5_picl_and_c20_refmod_stmts(
    p0: &mut HirProgram,
    ws_idx_u32: u32,
    one_expr: &HirExpr,
    sym_18: SymbolId,
) {
    let sp = p0.span;
    if let Some(c6_it) = p0
        .data_items
        .iter()
        .find(|it| {
            it.section == HirStorageSection::WorkingStorage
                && matches!(it.ty, HirType::Alphanumeric { byte_len: 6, .. })
        })
        .cloned()
    {
        let c6_id = c6_it.id;
        p0.pic_l_depending
            .insert(c6_id, (DataItemId::new(ws_idx_u32), 6));
        let mut r_picl = mk_place(c6_id.as_u32(), 0, c6_it.ty, sp);
        r_picl.refmod = Some(HirRefMod {
            offset: Box::new(one_expr.clone()),
            length: Some(Box::new(one_expr.clone())),
        });
        p0.entry_statements.insert(
            0,
            HirStmt::If {
                cond: coblang_hir::HirCondition::Compare {
                    op: coblang_hir::HirRelOp::Eq,
                    lhs: HirExpr::Place(r_picl),
                    rhs: HirExpr::Const {
                        value: HirConstValue::Bytes(vec![b'A']),
                        span: sp,
                    },
                },
                then_body: Vec::new(),
                else_body: Vec::new(),
                span: sp,
            },
        );
    }
    if let Some(c20_it) = p0
        .data_items
        .iter()
        .find(|it| {
            it.section == HirStorageSection::WorkingStorage
                && matches!(it.ty, HirType::Alphanumeric { byte_len: 20, .. })
        })
        .cloned()
    {
        let mut r20 = mk_place(c20_it.id.as_u32(), 0, c20_it.ty, sp);
        r20.refmod = Some(HirRefMod {
            offset: Box::new(one_expr.clone()),
            length: Some(Box::new(mk_dec_const(
                sym_18,
                ScaleFactor::ZERO,
                HirDecimalSign::UnsignedOrEmbedded,
                sp,
            ))),
        });
        p0.entry_statements.insert(
            0,
            HirStmt::If {
                cond: coblang_hir::HirCondition::Compare {
                    op: coblang_hir::HirRelOp::Eq,
                    lhs: HirExpr::Place(r20),
                    rhs: HirExpr::Const {
                        value: HirConstValue::Bytes(vec![b'X']),
                        span: sp,
                    },
                },
                then_body: Vec::new(),
                else_body: Vec::new(),
                span: sp,
            },
        );
    }
}

/// Prepends an empty-body `IF lhs_pl = '<byte>'` statement onto `p0.entry_statements`.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `lhs_pl` - Left-hand [`HirPlace`] operand.
/// * `byte` - Single-byte RHS literal value.
fn prepend_eq_byte_if(p0: &mut HirProgram, lhs_pl: HirPlace, byte: u8) {
    let sp = p0.span;
    p0.entry_statements.insert(
        0,
        HirStmt::If {
            cond: coblang_hir::HirCondition::Compare {
                op: coblang_hir::HirRelOp::Eq,
                lhs: HirExpr::Place(lhs_pl),
                rhs: HirExpr::Const {
                    value: HirConstValue::Bytes(vec![byte]),
                    span: sp,
                },
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: sp,
        },
    );
}

/// Injects out-of-bounds, fractional, dynamic-length, non-decimal, and `BOUND_REF_MOD` `RefMod` comparisons on `WS-C8`.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Scratch index place item ID.
/// * `exprs` - `&[z_expr, one_expr, frac_expr, n99_expr]`.
fn inject_phase5_c8_refmod_edge_stmts(p0: &mut HirProgram, ws_idx_u32: u32, exprs: &[HirExpr; 4]) {
    let [z_expr, one_expr, frac_expr, n99_expr] = exprs;
    let sp = p0.span;
    if let Some(c8_it) = p0
        .data_items
        .iter()
        .find(|it| {
            it.section == HirStorageSection::WorkingStorage
                && matches!(it.ty, HirType::Alphanumeric { byte_len: 8, .. })
        })
        .cloned()
    {
        let idx_e = HirExpr::Place(mk_place(ws_idx_u32, 0, HirType::Index, sp));
        for (o_e, l_e, mask) in [
            (
                z_expr.clone(),
                Some(n99_expr.clone()),
                ExceptionCheckMask::NONE,
            ),
            (n99_expr.clone(), None, ExceptionCheckMask::NONE),
            (
                one_expr.clone(),
                Some(z_expr.clone()),
                ExceptionCheckMask::NONE,
            ),
            (
                one_expr.clone(),
                Some(n99_expr.clone()),
                ExceptionCheckMask::NONE,
            ),
            (frac_expr.clone(), None, ExceptionCheckMask::NONE),
            (
                one_expr.clone(),
                Some(idx_e.clone()),
                ExceptionCheckMask::NONE,
            ),
            (
                HirExpr::Const {
                    value: HirConstValue::Bytes(vec![b'A']),
                    span: sp,
                },
                None,
                ExceptionCheckMask::NONE,
            ),
            (idx_e, None, ExceptionCheckMask::BOUND_REF_MOD),
        ] {
            let mut rpl = mk_place(c8_it.id.as_u32(), 0, c8_it.ty.clone(), sp);
            rpl.check_mask = mask;
            rpl.refmod = Some(HirRefMod {
                offset: Box::new(o_e),
                length: l_e.map(Box::new),
            });
            prepend_eq_byte_if(p0, rpl, b'X');
        }
    }
}

/// Mutates `p0` to `HirInternalCharset::Ebcdic` and adds `__COBLANG_NO_FAST_COMPARE` to test fallback lowering.
///
/// # Arguments
///
/// * `p0` - Target [`HirProgram`] to mutate.
/// * `ws_idx_u32` - Scratch working-storage item numeric ID.
/// * `no_fast_sym` - Interned `"__COBLANG_NO_FAST_COMPARE"` [`SymbolId`].
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or `ScaleFactor::try_new` fails.
fn inject_phase5_ebcdic_no_fast_cmp_variant(
    p0: &mut HirProgram,
    ws_idx_u32: u32,
    no_fast_sym: SymbolId,
) -> Result<()> {
    p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
    let next_id = u32::try_from(p0.data_items.len()).unwrap_or(0);
    p0.data_items.push(mk_ws_item(
        next_id,
        Some(no_fast_sym),
        0,
        1,
        HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        },
        p0.span,
    ));
    let lhs_pl = mk_c3_place(ws_idx_u32, 5, 2, Signedness::Signed, p0.span)?;
    p0.entry_statements.insert(
        0,
        HirStmt::If {
            cond: coblang_hir::HirCondition::Compare {
                op: coblang_hir::HirRelOp::Eq,
                lhs: HirExpr::Place(lhs_pl),
                rhs: HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Zero),
                    span: p0.span,
                },
            },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: p0.span,
        },
    );
    Ok(())
}

/// Exercises Phase 5 `EditI128Fast`, constant SBCS `RefMod` folding, and `try_lower_fast_alpha_cmp` across all widths and fallback guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_fast_edited_move_const_refmod_and_alpha_cmp_lowering() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    cfg.max_pic_digits = 38;
    let (sm, mut interner, mut hir) =
        compile_free_cobol_hir("p5mlir.cob", PHASE5_FAST_EDITED_AND_ALPHA_SRC, &cfg)?;

    let sym_zero = interner.intern("0")?;
    let sym_1 = interner.intern("1")?;
    let sym_15 = interner.intern("15")?;
    let sym_18 = interner.intern("18")?;
    let sym_99 = interner.intern("99")?;
    let ws_idx_u32 = hir
        .0
        .programs
        .first()
        .and_then(|p| {
            p.data_items
                .iter()
                .find(|it| {
                    it.section == HirStorageSection::WorkingStorage
                        && matches!(it.ty, HirType::BinaryInt { .. })
                })
                .map(|it| it.id.as_u32())
        })
        .unwrap_or(0);
    if let Some(p0) = hir.0.programs.first_mut() {
        let sp = p0.span;
        let exprs = [
            mk_uint_const(sym_zero, sp),
            mk_uint_const(sym_1, sp),
            mk_dec_const(
                sym_15,
                ScaleFactor::try_new(1)?,
                HirDecimalSign::UnsignedOrEmbedded,
                sp,
            ),
            mk_uint_const(sym_99, sp),
        ];
        inject_phase5_numeric_edited_edge_stmts(p0, ws_idx_u32, &exprs[0]);
        inject_phase5_picl_and_c20_refmod_stmts(p0, ws_idx_u32, &exprs[1], sym_18);
        inject_phase5_c8_refmod_edge_stmts(p0, ws_idx_u32, &exprs);
    }
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_ir = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;
    assert!(llvm_ir.to_mlir_text().contains("coblang_rt_edit_i128_fast"));
    assert!(llvm_ir.to_mlir_text().contains("llvm.intr.bswap"));

    let no_fast_sym = interner.intern("__COBLANG_NO_FAST_COMPARE")?;
    if let Some(p0) = hir.0.programs.first_mut() {
        inject_phase5_ebcdic_no_fast_cmp_variant(p0, ws_idx_u32, no_fast_sym)?;
    }
    let verified_eb = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified_eb,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    Ok(())
}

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

/// Covers Phase 6 inline `STRING ... DELIMITED BY SIZE`, inline single-byte `INSPECT`, and `coblang_rt_unstring_byte_fast` MLIR lowering + fallback guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase6_fast_string_inspect_and_unstring_mlir_lowering() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    cfg.max_pic_digits = 38;
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "p6mlir.cob",
        Path::new("."),
        PHASE6_FAST_STRING_INSPECT_UNSTRING_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &cfg, &mut interner, &mut sink)?;
    let mut hir = lower_compilation_group(&grp, &cfg, &mut interner, &mut sink)?;

    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_ir = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;
    let text = llvm_ir.to_mlir_text();
    assert!(text.contains("coblang_rt_unstring_byte_fast"));
    assert!(text.contains("llvm.intr.memcpy"));

    if let Some(p0) = hir.0.programs.first_mut() {
        p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
    }
    let verified_eb = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified_eb,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;
    let _ignored = compile_and_lower_llvm(
        "p6ec.cob",
        SourceFormat::Free,
        PHASE6_EC_ALL_FALLBACK_SRC,
        &cfg,
    )?;
    Ok(())
}

/// Covers `ZonedDisplay` domain accessors and `overpunch_dialect_for_formatting`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_signed_zoned_display_domain_accessors() -> Result<()> {
    use coblang_decimal::OverpunchDialect;
    use coblang_hir::HirSignConvention;
    use coblang_mlir::fast_decimal::{
        FastDecimalLoadKind, FastDecimalStoreKind, FastNumericWidth,
        overpunch_dialect_for_formatting,
    };

    let d3 = DigitCount::try_new(3)?;
    let d25 = DigitCount::try_new(25)?;
    for (sk, exp_sign, exp_w, exp_d) in [
        (
            FastDecimalStoreKind::ZonedDisplay {
                digits: d3,
                sign: NumericSignSpec::Unsigned,
                dialect: OverpunchDialect::EbcdicIbm,
            },
            Signedness::Unsigned,
            FastNumericWidth::Bits64,
            3_u8,
        ),
        (
            FastDecimalStoreKind::ZonedDisplay {
                digits: d3,
                sign: NumericSignSpec::EmbeddedTrailing,
                dialect: OverpunchDialect::AsciiGnu,
            },
            Signedness::Signed,
            FastNumericWidth::Bits64,
            3,
        ),
        (
            FastDecimalStoreKind::ZonedDisplay {
                digits: d25,
                sign: NumericSignSpec::SeparateTrailing,
                dialect: OverpunchDialect::Cobol85Standard,
            },
            Signedness::Signed,
            FastNumericWidth::Bits128,
            25,
        ),
    ] {
        assert_eq!(sk.signedness(), exp_sign);
        assert_eq!(sk.stored_width(), exp_w);
        let (lk, md) = sk.to_load_kind_and_digits();
        assert_eq!(md, exp_d);
        assert!(matches!(lk, FastDecimalLoadKind::ZonedDisplay { .. }));
    }

    for (conv, exp_dialect) in [
        (HirSignConvention::AsciiGnu, OverpunchDialect::AsciiGnu),
        (
            HirSignConvention::EbcdicOverpunch,
            OverpunchDialect::Cobol85Standard,
        ),
        (
            HirSignConvention::IbmMainframe,
            OverpunchDialect::Cobol85Standard,
        ),
        (HirSignConvention::MicroFocus, OverpunchDialect::MicroFocus),
        (HirSignConvention::EbcdicNative, OverpunchDialect::EbcdicIbm),
    ] {
        let fmt = HirProgramFormatting {
            sign_convention: conv,
            ..HirProgramFormatting::default()
        };
        assert_eq!(overpunch_dialect_for_formatting(fmt), exp_dialect);
    }
    Ok(())
}

/// Covers `ZonedZeroSignPolicy` builder and explicit `-0` literal rejection in `classify_fast_decimal_expr`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_signed_zoned_display_zero_sign_policies() -> Result<()> {
    use coblang_mlir::fast_decimal::{
        ZonedZeroSignPolicy, classify_fast_decimal_expr, try_classify_fast_decimal_arith,
    };

    let d3 = DigitCount::try_new(3)?;
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("P5ZD")?;
    let neg_zero_sym = interner.intern("-0")?;
    let pos_one_sym = interner.intern("1")?;
    let sp = mk_span(FileId::new(0));
    let prog = empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        Vec::new(),
        sp,
    );
    let neg_zero_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: neg_zero_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Negative,
        },
        span: sp,
    };
    assert!(classify_fast_decimal_expr(&neg_zero_e, &prog, &interner).is_none());

    let pos_one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: pos_one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Positive,
        },
        span: sp,
    };
    let zd_pl = mk_place(
        0,
        0,
        HirType::ZonedDecimal {
            digits: d3,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        sp,
    );
    let plan = try_classify_fast_decimal_arith(
        &zd_pl,
        HirRounding::Truncate,
        &pos_one_e,
        &prog,
        &interner,
    )
    .ok_or_else(|| coblang_common::CoblangError::InvalidDomainValue {
        domain_type: "FastDecimalArithPlan",
        value: String::from("None"),
        reason: String::from("expected ZonedDisplay plan"),
    })?;
    assert_eq!(plan.zero_sign_policy, ZonedZeroSignPolicy::MovePositiveZero);
    assert_eq!(
        plan.with_zero_sign_policy(ZonedZeroSignPolicy::ArithPreserveExistingNegZero)
            .zero_sign_policy,
        ZonedZeroSignPolicy::ArithPreserveExistingNegZero
    );
    Ok(())
}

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

/// Covers inline MLIR lowering of signed and EBCDIC `ZonedDisplay` codecs across all sign conventions and hoisted loops.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase5_signed_zoned_display_mlir_lowering_dialects() -> Result<()> {
    use coblang_hir::HirSignConvention;

    for (sign_conv, ebcdic) in [
        (HirSignConvention::AsciiGnu, false),
        (HirSignConvention::IbmMainframe, false),
        (HirSignConvention::MicroFocus, false),
        (HirSignConvention::EbcdicNative, true),
    ] {
        let cfg = DialectConfig::for_dialect(Dialect::Gnu);
        let res_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &cfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &InMemoryCopybookResolver::default(),
        };
        let mut sm = SourceMap::new();
        let mut intr = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let unit = preprocess_source_file(
            "p5zd.cob",
            Path::new("."),
            PHASE5_ZONED_DISPLAY_DIALECTS_SRC,
            &res_cfg,
            &mut sm,
            &mut sink,
        )?;
        let grp = parse_preprocessed_unit(&unit, &cfg, &mut intr, &mut sink)?;
        let mut hir = lower_compilation_group(&grp, &cfg, &mut intr, &mut sink)?;
        if let Some(p0) = hir.0.programs.first_mut() {
            p0.formatting.sign_convention = sign_conv;
            if ebcdic {
                p0.formatting.internal_charset = HirInternalCharset::Ebcdic;
            }
        }
        let ctx = CobolMlirContext::new();
        let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &intr)?;
        let llvm_ir = lower_cobol_to_llvm_mlir(
            &ctx,
            &verified,
            OptimizationLevel::O2,
            MainEntryMode::OmitMain,
        )?;
        assert!(
            !llvm_ir
                .to_mlir_text()
                .contains("llvm.call @coblang_rt_dec_begin")
        );
    }
    Ok(())
}

/// Covers `map_hir_rounding` ISO 2023 rounding modes when `AssignArith` lowers via `DecimalEvalStack` (`BLANK WHEN ZERO`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn phase5_iso2023_runtime_rounding_modes_on_blank_when_zero() -> Result<()> {
    let cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let rnd_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P5RND.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-BWZ      PIC 9(4)V99 BLANK WHEN ZERO.
01 WS-SRC      PIC 9(4)V999 VALUE 12.345.
01 WS-EVEN-P   PIC S9(4) COMP-3 VALUE 10.
01 WS-SUB      PIC 9(4) COMP-5 VALUE 1.
LINKAGE SECTION.
01 LK-ANY      PIC X ANY LENGTH.
PROCEDURE DIVISION USING LK-ANY.
    MOVE LENGTH OF LK-ANY TO WS-BWZ.
    PERFORM VARYING WS-SUB FROM 1 BY 1 UNTIL WS-SUB > 2
        ADD 1 TO WS-EVEN-P
    END-PERFORM.
    COMPUTE WS-BWZ ROUNDED MODE IS NEAREST-EVEN = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS NEAREST-TOWARD-ZERO = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS PROHIBITED = WS-SRC + 0.005.
    COMPUTE WS-BWZ ROUNDED MODE IS TOWARD-GREATER = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS TOWARD-LESSER = WS-SRC + 0.001.
    COMPUTE WS-BWZ ROUNDED MODE IS AWAY-FROM-ZERO = WS-SRC + 0.001.
    STOP RUN.
";
    let _ignored = compile_and_lower_llvm("p5rnd.cob", SourceFormat::Free, rnd_src, &cfg)?;
    Ok(())
}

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

/// Covers 32-bit ILP32 `USAGE INDEX`, 38-digit zoned SIMD/`i256` paths, `AS` program aliases, tail `scf.if` promotion, and `> 64 KiB` `.bss` guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_ilp32_index_zoned38_tail_if_and_bss_guards_coverage() -> Result<()> {
    assert_eq!(
        coblang_mlir::storage_init::required_type_alignment(&HirType::Pointer),
        8
    );
    assert!(coblang_mlir::lower_to_llvm::decode_mangled_cobol_prog_suffix("BAD$CHAR").is_none());

    let mut wasm_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    wasm_cfg.apply_target_triple("wasm32-wasip1");
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &wasm_cfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut intr = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let unit = preprocess_source_file(
        "w32test.cob",
        Path::new("."),
        WASM32_ILP32_COVERAGE_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, &wasm_cfg, &mut intr, &mut sink)?;
    let hir = lower_compilation_group(&grp, &wasm_cfg, &mut intr, &mut sink)?;
    assert_eq!(
        sink.error_count(),
        0,
        "unexpected errors: {:?}",
        sink.diagnostics()
    );
    let ctx = CobolMlirContext::new();
    let verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &intr)?;
    let llvm_ir = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &verified,
        OptimizationLevel::O3,
        MainEntryMode::OmitMain,
        Some("wasm32-wasip1"),
    )?;
    assert!(llvm_ir.to_mlir_text().contains("__coblang_prog_W32_2D_ALT"));
    Ok(())
}
