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
use coblang_mlir::ops::{RtDispatchTarget, RtReturnKind};
use coblang_mlir::opt_fastpath::{
    try_classify_fast_int_cmp, try_classify_fast_int_move, try_classify_fast_move,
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
fn mk_span(fid: FileId) -> SourceSpan {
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
fn mk_ws_item(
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
fn mk_place(id_num: u32, off: u32, ty: HirType, sp: SourceSpan) -> HirPlace {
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

/// Covers remaining `RtDispatchTarget` symbols in `ops.rs` and `opt_fastpath.rs` division/63-bit/root guards.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Exercises `RtDispatchTarget` metadata and `opt_fastpath` integer/division guard expressions."
)]
fn ops_and_opt_fastpath_remaining_arms() -> Result<()> {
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
        RtDispatchTarget::Utf8RefModOff.return_kind(),
        RtReturnKind::I64
    );
    assert_eq!(
        RtDispatchTarget::FileFhFcdPtr.return_kind(),
        RtReturnKind::Ptr
    );

    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("fp.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let one_sym = interner.intern("1")?;
    let big_sym = interner.intern("5000000000")?;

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
    let dst_int = mk_place(0, 0, int_ty.clone(), sp);
    let leaf = HirExpr::Place(dst_int.clone());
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

    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
    let big_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: big_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };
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
PROCEDURE DIVISION USING BY VALUE LK-UBIN LK-UZON LK-B8 LK-Z12 LK-ANY.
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

/// Builds a synthetic [`HirFileConnector`] exercising all `lower_key_collation_override` and `MicroFocus` arms.
///
/// # Arguments
///
/// * `name` - File symbol.
/// * `sp` - Source span.
fn build_synthetic_m14_file(name: SymbolId, sp: SourceSpan) -> HirFileConnector {
    let mk_ak = |kids: Vec<DataItemId>, ovr: HirKeyCollationOverride| HirAltKeySpec {
        split_name: None,
        key_items: kids,
        segments: Vec::new(),
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: None,
        collating_override: ovr,
    };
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
        alternate_keys: vec![
            mk_ak(
                vec![DataItemId::new(999)],
                HirKeyCollationOverride::InheritFile,
            ),
            mk_ak(
                vec![DataItemId::new(1)],
                HirKeyCollationOverride::InheritFile,
            ),
            mk_ak(
                vec![DataItemId::new(2)],
                HirKeyCollationOverride::InheritFile,
            ),
            mk_ak(
                vec![DataItemId::new(3)],
                HirKeyCollationOverride::InheritFile,
            ),
            mk_ak(
                vec![DataItemId::new(0)],
                HirKeyCollationOverride::NativeAscii,
            ),
            mk_ak(vec![DataItemId::new(0)], HirKeyCollationOverride::Ebcdic),
            mk_ak(
                vec![DataItemId::new(0)],
                HirKeyCollationOverride::Alphabet(0),
            ),
            mk_ak(
                vec![DataItemId::new(0)],
                HirKeyCollationOverride::Alphabet(99),
            ),
        ],
        lock_mode: HirFileLockMode::Default,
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

/// Covers `lower_m11` (`FileFhFcd`/`Keydef`, `place_has_dynamic_odo` children), `lower_m14`, and `lower_m20` `OdoLengthProbe`.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Constructs synthetic M11/M14/M20 HIR items, file connectors, and pointer statements."
)]
fn lower_m11_m14_m20_synthetic_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("m14s.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M14S")?;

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
    prog.entry_statements = vec![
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
                return_ty: unsigned_native,
                location_sym: psym,
                span: sp,
            })),
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
    ];
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let cob = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    let _ = lower_cobol_to_llvm_mlir(&ctx, &cob, OptimizationLevel::O0, MainEntryMode::OmitMain)?;
    Ok(())
}

/// Builds `TRIM` calls over all [`HirFigurative`] variants and `try_eval_fast_ascii_trim` arms.
///
/// # Arguments
///
/// * `syms` - `[lead_sym, trail_sym, both_sym, loc_sym]`.
/// * `places` - `[dst_pl, nat_pl]`.
/// * `sp` - Source span.
fn build_m12_trim_move_stmts(
    syms: [SymbolId; 4],
    places: [HirPlace; 2],
    sp: SourceSpan,
) -> Vec<HirStmt> {
    let [lead_sym, trail_sym, both_sym, loc_sym] = syms;
    let [dst_pl, nat_pl] = places;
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
    let mut srcs: Vec<HirExpr> = [
        HirFigurative::Space,
        HirFigurative::Zero,
        HirFigurative::Quote,
        HirFigurative::HighValue,
        HirFigurative::LowValue,
        HirFigurative::All(vec![b'X']),
    ]
    .into_iter()
    .map(|f| {
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: trim_callee.clone(),
            args: vec![HirM12Arg::Expr(HirExpr::Const {
                value: HirConstValue::Figurative(f),
                span: sp,
            })],
            refmod: None,
            return_ty: dst_pl.effective_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        }))
    })
    .collect();

    for (arg0, arg1, rm) in [
        (HirM12Arg::RawStoragePlace(nat_pl), None, None),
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
        srcs.push(HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: trim_callee.clone(),
            args,
            refmod: rm,
            return_ty: dst_pl.effective_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        })));
    }

    srcs.into_iter()
        .map(|src| HirStmt::Move {
            src,
            dst: dst_pl.clone(),
            span: sp,
        })
        .collect()
}

/// Builds synthetic `DISPLAY` and `MOVE` statements for `lower_m12` UTF-8, UDF, `OdoLengthProbe`, and ISO arms.
///
/// # Arguments
///
/// * `syms` - `[udf_sym, iso_sym, loc_sym]`.
/// * `places` - `[odo_pl, dst_pl, utf8_pl]`.
/// * `sp` - Source span.
#[expect(
    clippy::too_many_lines,
    reason = "Builds exhaustive synthetic `DISPLAY` and `MOVE` `M12Call` statement vector."
)]
fn build_m12_display_and_udf_stmts(
    syms: [SymbolId; 3],
    places: [HirPlace; 3],
    sp: SourceSpan,
) -> Result<Vec<HirStmt>> {
    let [udf_sym, iso_sym, loc_sym] = syms;
    let [odo_pl, dst_pl, utf8_pl] = places;
    let bin_ty = odo_pl.effective_ty.clone();
    let zoned_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let nat_ty = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let utf8_ty = HirType::Utf8 { byte_len: 8 };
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
    let inner_utf8 = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic { abi_code: 70 },
        args: Vec::new(),
        refmod: None,
        return_ty: utf8_ty,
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

    let disp_ops = vec![
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: udf_callee.clone(),
            args: Vec::new(),
            refmod: None,
            return_ty: bin_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        })),
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: udf_callee.clone(),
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
                    odo_place: odo_pl,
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
            args: vec![HirM12Arg::Expr(HirExpr::Place(utf8_pl))],
            refmod: None,
            return_ty: nat_ty,
            location_sym: loc_sym,
            span: sp,
        })),
    ];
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
                callee: udf_callee,
                args: Vec::new(),
                refmod: None,
                return_ty: zoned_ty,
                location_sym: loc_sym,
                span: sp,
            })),
            dst: dst_pl,
            span: sp,
        },
    ])
}

/// Covers all remaining lines and branches in `lower_m12.rs`.
#[test]
fn lower_m12_all_remaining_paths() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("m12t.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M12T")?;
    let udf_sym = interner.intern("MYUDF")?;
    let iso_sym = interner.intern("__ISO2023__")?;
    let loc_sym = interner.intern("M12T; ")?;
    let lead_sym = interner.intern("LEADING")?;
    let trail_sym = interner.intern("TRAILING")?;
    let both_sym = interner.intern("BOTH")?;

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
    let mut stmts = build_m12_trim_move_stmts(
        [lead_sym, trail_sym, both_sym, loc_sym],
        [
            mk_place(1, 4, alpha_ty.clone(), sp),
            mk_place(3, 20, nat_ty, sp),
        ],
        sp,
    );
    stmts.extend(build_m12_display_and_udf_stmts(
        [udf_sym, iso_sym, loc_sym],
        [
            mk_place(0, 0, bin_ty, sp),
            mk_place(1, 4, alpha_ty, sp),
            mk_place(2, 12, utf8_ty, sp),
        ],
        sp,
    )?);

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
        let _ = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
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

/// Builds the `__M13_RT__:*` hook list covering `IMP_GOBACK`, `SEC_EXIT`, `SYNC_IO`, `NOTE_EC`, and `PROF`.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `sp_rdy` - Early-line span.
/// * `sp_last` - Last-line span (`line_num == total_lines`).
#[expect(
    clippy::too_many_lines,
    reason = "Builds exhaustive `__M13_RT__:*` `IMP_GOBACK`, `SEC_EXIT`, `SYNC_IO`, `NOTE_EC`, and `PROF` hook vector."
)]
fn build_m13_hooks_part1(pl: &HirPlace, sp_rdy: SourceSpan, sp_last: SourceSpan) -> Vec<HirStmt> {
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

/// Builds the `__M13_RT__:*` hook list covering `TRACE`, `DUMP`, and `MEM`.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `spans` - `[rdy, rst, cnt, mov, ntr, rdy_now, rst_now]`.
#[expect(
    clippy::too_many_lines,
    reason = "Builds exhaustive `__M13_RT__:*` `TRACE`, `DUMP`, and `MEM` hook vector."
)]
fn build_m13_hooks_part2(pl: &HirPlace, spans: [SourceSpan; 7]) -> Vec<HirStmt> {
    let [
        sp_rdy,
        sp_rst,
        sp_cnt,
        sp_mov,
        sp_ntr,
        sp_rdy_now,
        sp_rst_now,
    ] = spans;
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

/// Covers all `__M13_RT__:*` runtime control hooks, `$SET` trace overrides, and last-line `PROCEDURE DIVISION`.
#[test]
fn lower_m13_all_hooks_and_last_line_proc_div() -> Result<()> {
    let src_text = "      $SET FOO TRACE\n      $set trace\n      $Set trace\n      *c\n       READY TRACE.\n       RESET TRACE.\n       CONTINUE.\n       MOVE A TO B.\n       READY NOW.\n       RESET NOW.\n      $SET NOTRACE\n       CONTINUE.";
    let mut sm = SourceMap::new();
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
    let sp_rdy = span_at("READY TRACE");

    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M13H")?;
    let par_sym = interner.intern("PAR-A")?;
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let item = mk_ws_item(0, Some(prog_sym), 0, 8, alpha_ty.clone(), sp_rdy);
    let pl = mk_place(0, 0, alpha_ty, sp_rdy);
    let mut hooks = build_m13_hooks_part1(&pl, sp_rdy, sp_ntr);
    hooks.extend(build_m13_hooks_part2(
        &pl,
        [
            sp_rdy,
            span_at("RESET TRACE"),
            span_at("CONTINUE"),
            span_at("MOVE A"),
            sp_ntr,
            span_at("READY NOW"),
            span_at("RESET NOW"),
        ],
    ));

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
        let _ = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Covers 4-byte `HirType::Index` slice encoding and refmod/`HasDynamicOdo` `build_serialized_init_plan` branches.
#[test]
fn storage_init_short_index_and_init_plan_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("si.cob"), String::from("ID DIVISION.\n"))?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("SI")?;
    let two_sym = interner.intern("2")?;

    let mut idx_def = mk_ws_item(0, Some(psym), 0, 4, HirType::Index, sp);
    idx_def.total_byte_size = 4;
    let mut idx_val = mk_ws_item(1, Some(psym), 0, 4, HirType::Index, sp);
    idx_val.initial_value = Some(HirConstValue::Decimal {
        text: two_sym,
        scale: ScaleFactor::ZERO,
        sign: HirDecimalSign::UnsignedOrEmbedded,
    });

    let odo_grp_ty = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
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

    let prog = empty_prog(
        psym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        vec![
            idx_def, idx_val, g_no_val, g_bdd, ch_bdd, sib, g_unb, ch_unb,
        ],
        sp,
    );
    let _ = build_program_storage_plan(&prog, "si_prog", &sm, &interner)?;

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
        let _ = build_serialized_init_plan(
            &p_rm,
            HirInitFiller::IncludeFiller,
            HirInitValueMode::RestoreValue,
            &prog,
            &interner,
        )?;
        let p_plain = mk_place(id_num, 0, odo_grp_ty.clone(), sp);
        let _ = build_serialized_init_plan(
            &p_plain,
            HirInitFiller::ExcludeFiller,
            HirInitValueMode::RestoreValue,
            &prog,
            &interner,
        )?;
    }
    Ok(())
}

/// Covers `EXHIBIT`, `traceall`, `SEARCH`, `-fprof`, `-fdump`, `-fmemory-check`, and `EC-SIZE-*` lowering.
#[test]
fn sema_exhibit_traceall_and_prof_fdump_suites() -> Result<()> {
    let mut cfg1 = DialectConfig::for_dialect(Dialect::Gnu);
    cfg1.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.subscript_scope = SubscriptCheckScope::MaxStatic;
    cfg1.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg1.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
    for k in ["traceall", "section-exit-check", "implicit-goback-check"] {
        cfg1.feature_rules
            .insert(String::from(k), FeatureDisposition::Ok);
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
    let _ = compile_and_lower_llvm("trcall1.cob", SourceFormat::Free, src1, &cfg1)?;

    let mut cfg2 = DialectConfig::for_dialect(Dialect::Gnu);
    cfg2.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg2.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg2.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    for k in [
        "prof",
        "fdump",
        "memory-check",
        "stack-check",
        "ec-size-overflow",
        "ec-size-truncation",
        "ec-size-zero-divide",
        "ec-size-exponentiation",
    ] {
        cfg2.feature_rules
            .insert(String::from(k), FeatureDisposition::Ok);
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
    let _ = compile_and_lower_llvm("profdmp1.cob", SourceFormat::Free, src2, &cfg2)?;
    Ok(())
}
