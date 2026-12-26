//! Modularized unit tests for `lower_m11`.

/// Inherited parent-module imports for unit tests.
mod parent_imports {
    pub(super) use coblang_common::{DigitCount, ScaleFactor};
    pub(super) use coblang_hir::{
        ExceptionCheckMask, HirCallSpec, HirProgram, HirSetPointerSpec, HirStorageSection,
        TruncationPolicy,
    };

    pub(super) use melior::dialect::{arith, llvm};
    pub(super) use melior::ir::attribute::IntegerAttribute;
    pub(super) use melior::ir::block::BlockLike;
    pub(super) use melior::ir::r#type::{IntegerType, Type};
    pub(super) use melior::ir::{Block, Location, Region, RegionLike, ValueLike};

    pub(super) use crate::ops::{CobolRtDispatchOp, RtDispatchTarget, llvm_ptr_type};
}
use self::parent_imports::*;

use super::*;
use crate::{CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir};
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, OptimizationLevel,
    SourceFormat, SourceSpan,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::{
    Comp6Mode, FloatBinaryWidth, HirAltEntrySpec, HirBinOp, HirCallArg, HirCallReturning,
    HirConstValue, HirExpr, HirFigurative, HirFreeTarget, HirParamLengthMode, HirParamSource,
    HirPassingMode, HirPlace, HirPointerTarget, HirPointerValue, HirStmt, HirType, JustifiedSpec,
    NumericSignSpec, ResolvedHirModule, Signedness,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;
use std::path::Path;

/// Unit test slice `part2`.
mod part2;

/// Asserts `cond` without introducing an untaken branch inside `mod tests`.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Parses and semantically lowers `src` under `dcfg` into `(ResolvedHirModule, SourceMap, SymbolInterner)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Dialect configuration.
fn build_hir(
    src: &str,
    dcfg: &DialectConfig,
) -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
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
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
    preprocess_source_file(
        "m11_unit.cob",
        Path::new("m11_unit.cob"),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .ok()
    .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
    .and_then(|grp| lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok())
    .map(|h| (h, sm, interner))
}

/// Compiles `src` under `dcfg` all the way through `lower_hir_to_cobol_mlir` and `lower_cobol_to_llvm_mlir`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Dialect configuration.
fn lower_full(src: &str, dcfg: &DialectConfig) -> bool {
    build_hir(src, dcfg).is_some_and(|(h, sm, interner)| {
        let ctx = CobolMlirContext::new();
        lower_hir_to_cobol_mlir(&ctx, &h, &sm, &interner)
            .and_then(|cm| {
                lower_cobol_to_llvm_mlir(&ctx, &cm, OptimizationLevel::O0, MainEntryMode::EmitMain)
            })
            .is_ok()
    })
}

/// Builds the shared `COMP-5` / `ASBESTOS` HIR fixture used by synthetic guard tests.
fn build_comp5_synthetic_fixture() -> Option<(ResolvedHirModule, SourceMap, SymbolInterner)> {
    let src_c5 = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. F-SYNTH.
DATA DIVISION.
LINKAGE SECTION.
01 FS-RET PIC X(4).
PROCEDURE DIVISION RETURNING FS-RET.
GOBACK.
END FUNCTION F-SYNTH.

IDENTIFICATION DIVISION.
PROGRAM-ID. EMPTY-SYMS.
PROCEDURE DIVISION.
GOBACK.
END PROGRAM EMPTY-SYMS.

IDENTIFICATION DIVISION.
PROGRAM-ID. ASBESTOS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 N5 PIC S9(8) COMP-5 VALUE 5.
01 EXT-S PIC X(4) IS EXTERNAL.
01 P-SLOT USAGE PROGRAM-POINTER.
01 GRP-SYN.
   05 P-UNRES PIC X(2).
   05 P-BLANK PIC X(2).
   05 P-FILL  PIC X(2).
   05 C-LEAF  PIC X(2).
01 B-PTRS BASED.
   05 BP0 USAGE POINTER.
   05 BPX PIC X(4).
   05 BP8 USAGE POINTER.
PROCEDURE DIVISION.
ALLOCATE B-PTRS.
CALL 'EXT_C5' USING BY CONTENT 1.25 -0.00 42 LENGTH OF N5 BY VALUE FUNCTION ORD('A') LENGTH OF N5
    NOT ON EXCEPTION CONTINUE
END-CALL.
GOBACK.

IDENTIFICATION DIVISION.
PROGRAM-ID. CHILD-SYN.
PROCEDURE DIVISION.
GOBACK.
END PROGRAM CHILD-SYN.
END PROGRAM ASBESTOS.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    build_hir(src_c5, &dcfg)
}

/// Constructs a synthetic `HirDataItem` for `LOCAL-STORAGE` / dynamic-ODO unit tests.
///
/// # Arguments
///
/// * `id_num` - Raw `DataItemId` index.
/// * `level_num` - Hierarchy level number.
/// * `parent` - Optional parent `DataItemId`.
/// * `section` - Owning `HirStorageSection`.
/// * `ty` - Data item `HirType`.
/// * `span` - Source span.
fn mk_test_data_item(
    id_num: u32,
    level_num: u8,
    parent: Option<DataItemId>,
    section: HirStorageSection,
    ty: HirType,
    span: SourceSpan,
) -> coblang_hir::HirDataItem {
    let total_byte_size = match ty {
        HirType::Group {
            static_byte_len, ..
        } => static_byte_len,
        _ => 8,
    };
    coblang_hir::HirDataItem {
        id: DataItemId::new(id_num),
        scope: coblang_common::ScopeId::new(0),
        name: None,
        level: coblang_common::LevelNumber::Hierarchy(level_num),
        parent,
        children: Vec::new(),
        section,
        ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span,
    }
}

/// Builds the 6 synthetic `HirDataItem`s exercising `LOCAL-STORAGE`, `INDEXED BY`, and nested ODO.
///
/// # Arguments
///
/// * `ok_sp` - Valid `SourceSpan` for synthetic items.
fn build_synthetic_ls_and_odo_items(ok_sp: SourceSpan) -> Vec<coblang_hir::HirDataItem> {
    let ls = HirStorageSection::LocalStorage;
    let ws = HirStorageSection::WorkingStorage;
    let grp_static = |sz| HirType::Group {
        static_byte_len: sz,
        odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
    };
    let mut d2 = mk_test_data_item(2, 1, None, ls, grp_static(8), ok_sp);
    d2.children = vec![DataItemId::new(3), DataItemId::new(4)];
    d2.dimensions = vec![coblang_hir::HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: vec![DataItemId::new(0)],
    }];
    let mut d3 = mk_test_data_item(3, 5, Some(DataItemId::new(2)), ls, grp_static(4), ok_sp);
    d3.children = vec![DataItemId::new(4)];
    let mut d4 = mk_test_data_item(4, 10, Some(DataItemId::new(3)), ls, HirType::Index, ok_sp);
    d4.dimensions = vec![coblang_hir::HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 8,
        depending_on: Some(DataItemId::new(1)),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let dyn_grp = HirType::Group {
        static_byte_len: 8,
        odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
    };
    vec![
        mk_test_data_item(0, 77, None, ws, HirType::Index, ok_sp),
        mk_test_data_item(1, 1, None, ls, HirType::Index, ok_sp),
        d2,
        d3,
        d4,
        mk_test_data_item(5, 1, None, ws, dyn_grp, ok_sp),
    ]
}

/// Mutates `ASBESTOS` data items and formal parameter lists to exercise unresolved symbols,
/// blank/`FILLER` ancestor names, broken parent links, and missing `EXTERNAL` file spans.
///
/// # Arguments
///
/// * `p` - Target `HirProgram` to mutate.
/// * `interner` - Shared `SymbolInterner`.
/// * `bad_sp` - Unmapped synthetic `SourceSpan`.
/// * `bad_id` - Out-of-bounds `DataItemId`.
fn mutate_asbestos_live_symbol_items(
    p: &mut HirProgram,
    interner: &mut SymbolInterner,
    bad_sp: SourceSpan,
    bad_id: DataItemId,
) {
    let blank_sym = interner
        .intern("   ")
        .unwrap_or(coblang_common::SymbolId::new(0));
    let filler_sym = interner
        .intern("FILLER")
        .unwrap_or(coblang_common::SymbolId::new(0));
    let bad_sym = coblang_common::SymbolId::new(99_999);
    let ok_sp = p.span;
    p.returning_item = Some(bad_id);
    p.using_params.push(coblang_hir::HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: coblang_hir::HirParamOptionality::Optional,
        length_mode: HirParamLengthMode::Fixed,
        item: bad_id,
        span: ok_sp,
    });
    let mut parent_chain: Vec<DataItemId> = Vec::new();
    for di in &mut p.data_items {
        if matches!(di.section, HirStorageSection::ExternalWorkingStorage { .. }) {
            di.span = bad_sp;
        }
        let orig = di
            .name
            .and_then(|s| interner.resolve_original(s).ok())
            .unwrap_or("");
        match orig {
            "P-UNRES" => {
                di.name = Some(bad_sym);
                parent_chain.push(di.id);
            }
            "P-BLANK" => {
                di.name = Some(blank_sym);
                di.parent = parent_chain.first().copied();
                parent_chain.push(di.id);
            }
            "P-FILL" => {
                di.name = Some(filler_sym);
                di.parent = parent_chain.get(1).copied();
                parent_chain.push(di.id);
            }
            "C-LEAF" => {
                di.parent = parent_chain.get(2).copied();
            }
            "BPX" => {
                di.parent = Some(bad_id);
            }
            _ => {}
        }
    }
}

/// Appends synthetic `SetPointer` (`Entry(TRIM)`) and `Call` (`FD` sentinels + signed decimals) statements to `p`.
///
/// # Arguments
///
/// * `p` - Target `HirProgram` to extend.
/// * `interner` - Shared `SymbolInterner`.
fn append_asbestos_synthetic_entry_calls(p: &mut HirProgram, interner: &mut SymbolInterner) {
    let z_sym = coblang_common::SymbolId::new(0);
    let trim_sym = interner.intern("TRIM").unwrap_or(z_sym);
    let neg_dec_sym = interner.intern("-12").unwrap_or(z_sym);
    let pos_dec_sym = interner.intern("+12").unwrap_or(z_sym);
    let ok_sp = p.span;
    let p_slot_id = p
        .data_items
        .iter()
        .find(|d| d.ty == HirType::ProgramPointer)
        .map_or(DataItemId::new(0), |d| d.id);
    let mk_pl = |item, effective_ty| HirPlace {
        item,
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty,
        check_mask: ExceptionCheckMask::NONE,
        span: ok_sp,
    };
    let n5_pl = mk_pl(
        DataItemId::new(0),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
    );
    let p_slot_pl = mk_pl(p_slot_id, HirType::ProgramPointer);
    let mk_bytes = |b: &[u8]| HirExpr::Const {
        value: HirConstValue::Bytes(b.to_vec()),
        span: ok_sp,
    };
    let mk_dec = |text, sign| HirExpr::Const {
        value: HirConstValue::Decimal {
            text,
            scale: ScaleFactor::ZERO,
            sign,
        },
        span: ok_sp,
    };
    let trim_call = HirExpr::CallFunction {
        name: trim_sym,
        args: vec![mk_bytes(b" HI ")],
        span: ok_sp,
    };
    p.entry_statements
        .push(HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: vec![HirPointerTarget::PointerPlace(p_slot_pl)],
            value: HirPointerValue::Entry(trim_call.clone()),
            span: ok_sp,
        })));
    let mut bad_sentinel = b"__COBLANG_FD_ARG__\0".to_vec();
    bad_sentinel.extend_from_slice(&999_u32.to_le_bytes());
    p.entry_statements.push(HirStmt::Call(Box::new(HirCallSpec {
        callee: mk_bytes(b"   "),
        args: vec![
            HirCallArg::ByContent(mk_bytes(&bad_sentinel)),
            HirCallArg::ByContent(mk_bytes(b"__COBLANG_FD_ARG__\0\x01")),
            HirCallArg::ByContent(trim_call),
            HirCallArg::ByContent(HirExpr::LengthOf(n5_pl.clone())),
            HirCallArg::ByValue(HirExpr::LengthOf(n5_pl)),
            HirCallArg::ByValue(mk_dec(neg_dec_sym, coblang_hir::HirDecimalSign::Negative)),
            HirCallArg::ByValue(mk_dec(pos_dec_sym, coblang_hir::HirDecimalSign::Positive)),
        ],
        returning: HirCallReturning::ImplicitReturnCode,
        on_exception: Vec::new(),
        not_on_exception: Vec::new(),
        span: ok_sp,
    })));
}

/// Appends a synthetic `Sentence`-wrapped `AltEntry` paragraph to `p`.
///
/// # Arguments
///
/// * `p` - Target `HirProgram` to extend.
/// * `bad_id` - Out-of-bounds `DataItemId`.
fn append_asbestos_synthetic_alt_entry_para(p: &mut HirProgram, bad_id: DataItemId) {
    let ok_sp = p.span;
    let mk_up = |length_mode, item| coblang_hir::HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: coblang_hir::HirParamOptionality::Optional,
        length_mode,
        item,
        span: ok_sp,
    };
    let alt = HirStmt::AltEntry(Box::new(HirAltEntrySpec {
        entry_name: p.name,
        using_params: vec![
            mk_up(HirParamLengthMode::AnyLength, DataItemId::new(0)),
            mk_up(HirParamLengthMode::Fixed, bad_id),
        ],
        span: ok_sp,
    }));
    p.procedures.push(coblang_hir::HirParagraph {
        id: coblang_common::ProcedureId::new(0),
        name: p.name,
        kind: coblang_hir::HirProcKind::Paragraph,
        segment_priority: 0,
        section_end: coblang_common::ProcedureId::new(0),
        statements: vec![HirStmt::Sentence {
            body: vec![alt],
            span: ok_sp,
        }],
        span: ok_sp,
    });
}

/// Builds the 7 unsupported synthetic `HirStmt` cases exercising defensive `Err(unimpl(...))` guards.
///
/// # Arguments
///
/// * `ok_sp` - Valid `SourceSpan`.
/// * `ord_sym` - Interned `"ORD"` symbol id.
/// * `bad_id` - Out-of-bounds `DataItemId`.
fn build_unsupported_synthetic_hir_stmts(
    ok_sp: SourceSpan,
    ord_sym: coblang_common::SymbolId,
    bad_id: DataItemId,
) -> [HirStmt; 7] {
    let zero_lit = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: ok_sp,
    };
    let bad_bin = HirExpr::Binary {
        op: HirBinOp::Add,
        lhs: Box::new(zero_lit.clone()),
        rhs: Box::new(zero_lit),
        span: ok_sp,
    };
    let ord_call = HirExpr::CallFunction {
        name: ord_sym,
        args: vec![HirExpr::Const {
            value: HirConstValue::Bytes(b"A".to_vec()),
            span: ok_sp,
        }],
        span: ok_sp,
    };
    let mk_call = |callee, args| {
        HirStmt::Call(Box::new(HirCallSpec {
            callee,
            args,
            returning: HirCallReturning::Omitted,
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: ok_sp,
        }))
    };
    let mk_set_base = |value| {
        HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: vec![HirPointerTarget::BaseAddressOf(bad_id)],
            value,
            span: ok_sp,
        }))
    };
    let ext_callee = HirExpr::Const {
        value: HirConstValue::Bytes(b"EXT".to_vec()),
        span: ok_sp,
    };
    [
        mk_call(ext_callee, vec![HirCallArg::ByContent(ord_call)]),
        mk_set_base(HirPointerValue::Null),
        mk_set_base(HirPointerValue::Entry(bad_bin.clone())),
        HirStmt::Free {
            targets: vec![HirFreeTarget::BasedItem(bad_id)],
            span: ok_sp,
        },
        HirStmt::Cancel {
            targets: vec![bad_bin.clone()],
            span: ok_sp,
        },
        mk_call(bad_bin, Vec::new()),
        HirStmt::If {
            cond: coblang_hir::HirCondition::Omitted { item: bad_id },
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: ok_sp,
        },
    ]
}

/// Exercises `find_unquoted_period`, `is_pointer_compare_pair`, `is_contained_ancestor`, and `classify_explicit_attr_fields`.
#[test]
fn pure_helper_classifiers_and_attr_packing_branches() {
    must(find_unquoted_period("PROG AS 'a.b' IS INITIAL.") == 24);
    must(find_unquoted_period("PROG AS \"x.y\"") == 13);

    let sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mk_pl = |ty: HirType| {
        HirExpr::Place(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: ty,
            check_mask: ExceptionCheckMask::NONE,
            span: sp,
        })
    };
    let alpha_e = mk_pl(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    let ptr_e = mk_pl(HirType::Pointer);
    let prog_ptr_e = mk_pl(HirType::ProgramPointer);
    let addr_e = HirExpr::AddressOf(HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Pointer,
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    });
    let null_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Null),
        span: sp,
    };
    let zero_e = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Zero),
        span: sp,
    };

    must(!is_pointer_compare_pair(&alpha_e, &zero_e));
    must(!is_pointer_compare_pair(&null_e, &zero_e));
    must(is_pointer_compare_pair(&null_e, &null_e));
    must(is_pointer_compare_pair(&ptr_e, &alpha_e));
    must(is_pointer_compare_pair(&alpha_e, &prog_ptr_e));
    must(is_pointer_compare_pair(&addr_e, &null_e));

    let mut tree = std::collections::BTreeMap::new();
    let _ignored = tree.insert(String::from("C"), (String::from("B"), true));
    let _ignored = tree.insert(String::from("B"), (String::from("A"), false));
    must(is_contained_ancestor(&tree, "A", "C"));
    must(!is_contained_ancestor(&tree, "X", "C"));
    must(!place_has_dynamic_odo(DataItemId::new(9999), &[]));

    for ty in [
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        },
        HirType::National {
            char_len: 2,
            justified: JustifiedSpec::Right,
        },
        HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::try_new(-2).unwrap_or(ScaleFactor::ZERO),
            sign: NumericSignSpec::SeparateLeading,
            blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
        },
        HirType::PackedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::try_new(2).unwrap_or(ScaleFactor::ZERO),
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::NumericEdited {
            byte_len: 4,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign_capability: Signedness::Signed,
            blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
            edit_ops: Vec::new(),
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirType::Pointer,
    ] {
        let _ignored = pack_explicit_attr_hi_bits(&ty, false, 2, ByValCopyMode::CopyBufferPtr);
        let _ignored = pack_explicit_attr_hi_bits(&ty, true, 0, ByValCopyMode::DirectWord);
    }
}

/// Exercises `FUNCTION-ID` `RETURNING` prologues across alphanumeric, binary, pointer, and `> 64 KiB`
/// buffers alongside a `RECURSIVE` `BY VALUE` / `RETURNING` subprogram.
#[test]
fn udf_returning_variants_and_recursive_by_value_formal() {
    let src = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. F-AL.
DATA DIVISION.
LINKAGE SECTION.
01 R-AL PIC X(4).
PROCEDURE DIVISION RETURNING R-AL.
MOVE 'OKAY' TO R-AL.
GOBACK.
END FUNCTION F-AL.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-NM.
DATA DIVISION.
LINKAGE SECTION.
01 R-NM PIC S9(4) COMP-5.
PROCEDURE DIVISION RETURNING R-NM.
MOVE 42 TO R-NM.
GOBACK.
END FUNCTION F-NM.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-PT.
DATA DIVISION.
LINKAGE SECTION.
01 R-PT USAGE POINTER.
PROCEDURE DIVISION RETURNING R-PT.
SET R-PT TO NULL.
GOBACK.
END FUNCTION F-PT.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-BIG-X.
DATA DIVISION.
LINKAGE SECTION.
01 R-BIG-X PIC X(65537).
PROCEDURE DIVISION RETURNING R-BIG-X.
GOBACK.
END FUNCTION F-BIG-X.

IDENTIFICATION DIVISION.
FUNCTION-ID. F-BIG-N.
DATA DIVISION.
LINKAGE SECTION.
01 R-BIG-N PIC N(33000) USAGE NATIONAL.
PROCEDURE DIVISION RETURNING R-BIG-N.
GOBACK.
END FUNCTION F-BIG-N.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-REC IS RECURSIVE.
DATA DIVISION.
LINKAGE SECTION.
01 R-BV PIC S9(4) COMP.
01 R-PT USAGE POINTER.
PROCEDURE DIVISION USING BY VALUE R-BV RETURNING R-PT.
SET R-PT TO NULL.
GOBACK.
END PROGRAM SUB-REC.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    must(lower_full(src, &dcfg));
}

/// Exercises `BY VALUE` formals across all storage categories, `ANY LENGTH` / `ANY NUMERIC` forwarding,
/// `ENTRY`, and live-symbol wire registration.
#[test]
fn by_value_storage_categories_and_live_symbol_wire() {
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ANY.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FIXED PIC X(8) VALUE 'HELLO   '.
01 WS-LEN   PIC 9(4) COMP-5 VALUE 0.
01 WS-PTR   USAGE POINTER.
01 GRP-SYM.
   05 FILLER.
  10 NAMED-LEAF PIC S9(4) SIGN LEADING SEPARATE VALUE -12.
   05 JUST-LEAF PIC X(4) JUSTIFIED RIGHT VALUE 'Z'.
   05 TBL-LEAF  PIC X(2) OCCURS 2.
LINKAGE SECTION.
01 LK-AX  PIC X ANY LENGTH.
01 LK-AX2 PIC X ANY LENGTH.
01 LK-AN  PIC 9 ANY NUMERIC.
01 BV-BE  PIC S9(4) COMP.
01 BV-SB  PIC S9(4)V99 COMP.
01 BV-C5  PIC S9(4) COMP-5.
01 BV-C1  COMP-1.
01 BV-C2  COMP-2.
01 BV-ZD  PIC S9(4)V99.
01 BV-PK  PIC S9(5) COMP-3.
01 BV-ED  PIC +999.99.
01 BV-PT  USAGE POINTER.
01 BV-BIG PIC X(48).
01 LK-OM  PIC X(4).
01 LK-FIXED PIC X(8).
PROCEDURE DIVISION USING
BY REFERENCE LK-AX LK-AX2 LK-AN
BY VALUE BV-BE BV-SB BV-C5 BV-C1 BV-C2 BV-ZD BV-PK BV-ED BV-PT BV-BIG
BY REFERENCE LK-OM.
CALL 'EXT_PASS' USING BY REFERENCE TBL-LEAF(1) LK-AX LK-AX(1:1) BY CONTENT LK-AX BY VALUE LK-AN.
ENTRY 'ALT-ANY' USING LK-AX LK-FIXED.
GOBACK.
END PROGRAM SUB-ANY.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    must(lower_full(src, &dcfg));
}

/// Exercises `NUMBER-OF-CALL-PARAMETERS`, `ANY LENGTH` / `ANY NUMERIC` `DISPLAY`, `LENGTH OF`,
/// `INITIALIZE`, `MOVE`, `SET ENVIRONMENT`, `IS OMITTED`, `STOP RUN`, and `ENTRY`-only `ANY LENGTH`.
#[test]
fn any_length_narg_and_post_lowering_op_fixups() {
    let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ANY-INLINE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FIXED PIC X(8) VALUE 'HELLO   '.
01 WS-LEN   PIC 9(4) COMP-5 VALUE 0.
01 WS-ZD    PIC S9(4)V99 VALUE 0.
01 WS-PTR   USAGE POINTER.
01 GRP-SYM.
   05 SUB-LEAF PIC X(4) VALUE 'ABCD'.
LINKAGE SECTION.
01 LK-AX   PIC X ANY LENGTH.
01 LK-AX2  PIC X ANY LENGTH.
01 LK-AN   PIC 9 ANY NUMERIC.
01 LK-ANAT PIC N ANY LENGTH.
01 LK-OM   PIC X(4).
PROCEDURE DIVISION USING BY REFERENCE LK-AX LK-AX2 LK-AN LK-ANAT LK-OM.
DISPLAY NUMBER-OF-CALL-PARAMETERS.
DISPLAY WS-LEN.
DISPLAY WS-FIXED.
DISPLAY LK-AX.
DISPLAY LK-AN.
DISPLAY LK-ANAT.
DISPLAY LENGTH OF LK-AX.
COMPUTE WS-ZD = LENGTH OF LK-AX + 1.5.
MOVE SPACE TO LK-AX.
MOVE SPACE TO WS-FIXED.
MOVE 1 TO WS-LEN.
INITIALIZE LK-AX WS-FIXED WS-PTR GRP-SYM.
MOVE LK-AX TO WS-FIXED.
MOVE WS-FIXED TO LK-AX.
MOVE LK-AX TO LK-AX2.
SET ENVIRONMENT 'M11_K' TO 'M11_V'.
IF LK-OM IS OMITTED
    STOP RUN RETURNING 0
END-IF.
GOBACK.
END PROGRAM SUB-ANY-INLINE.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ANY-NO-NARG.
DATA DIVISION.
LINKAGE SECTION.
01 LK-AN PIC 9 ANY NUMERIC.
PROCEDURE DIVISION USING BY REFERENCE LK-AN.
DISPLAY LK-AN.
GOBACK.
END PROGRAM SUB-ANY-NO-NARG.

IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-ENTRY-ONLY-ANY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FIXED PIC X(8) VALUE 'HELLO   '.
LINKAGE SECTION.
01 LK-EAX PIC X ANY LENGTH.
PROCEDURE DIVISION.
ENTRY 'ALT-EAX' USING BY REFERENCE LK-EAX.
DISPLAY LENGTH OF LK-EAX.
MOVE LK-EAX TO WS-FIXED.
GOBACK.
END PROGRAM SUB-ENTRY-ONLY-ANY.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    must(lower_full(src, &dcfg));
}

/// Exercises `CHAINING`, `LOCAL-STORAGE` with `INDEXED BY`, `EXTERNAL`, `AS "..."`, and nested
/// `COMMON`/private containment visibility across top-level and nested callers.
#[test]
fn chaining_nested_containment_visibility_and_as_aliases() {
    let src = r#"
  >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION. PROGRAM-ID. CH-PROG.
DATA DIVISION. WORKING-STORAGE SECTION.
01 CH-A PIC X(16). 01 CH-BASED PIC X(4) BASED.
PROCEDURE DIVISION CHAINING CH-A. DISPLAY CH-BASED. GOBACK.
END PROGRAM CH-PROG.
IDENTIFICATION DIVISION. PROGRAM-ID. PLAIN-TOP.
PROCEDURE DIVISION. GOBACK. END PROGRAM PLAIN-TOP.
IDENTIFICATION DIVISION. PROGRAM-ID. INIT-AS AS 'init.alias' IS INITIAL.
PROCEDURE DIVISION. GOBACK. END PROGRAM INIT-AS.
IDENTIFICATION DIVISION. PROGRAM-ID. OUTER-M11 AS 'outer.alias'.
DATA DIVISION. WORKING-STORAGE SECTION.
01 EXT-SHARED PIC X(8) IS EXTERNAL VALUE 'EXT12345'.
01 WS-ALP PIC X(8) VALUE 'ABCDEFGH'. 01 WS-C5 PIC S9(8) COMP-5 VALUE 99.
01 ODO-CNT PIC 9(2) COMP-5 VALUE 2.
01 ODO-GRP. 05 ODO-EL PIC X(2) OCCURS 1 TO 4 DEPENDING ON ODO-CNT.
LOCAL-STORAGE SECTION.
01 LS-TBL. 05 LS-ROW OCCURS 2 INDEXED BY LS-IX PIC X(4).
LINKAGE SECTION.
01 LK-ROOT. 05 LK-CHILD PIC X(4). 05 LK-CHILD2 PIC X(4).
PROCEDURE DIVISION USING LK-ROOT.
DISPLAY EXT-SHARED LK-ROOT LK-CHILD LK-CHILD2. CALL 'SIB-PRIV'.
CALL 'CHILD-COMM' USING BY REFERENCE ODO-GRP WS-ALP RETURNING WS-C5
    NOT ON EXCEPTION CONTINUE END-CALL.
CALL 'CHILD-INIT' ON EXCEPTION CONTINUE NOT ON EXCEPTION CONTINUE END-CALL.
GOBACK.
IDENTIFICATION DIVISION. PROGRAM-ID. CHILD-COMM IS COMMON RECURSIVE.
DATA DIVISION. WORKING-STORAGE SECTION. 01 CC-X PIC X(4).
PROCEDURE DIVISION USING CC-X.
CALL 'CHILD-COMM'. CALL 'SIB-PRIV' ON EXCEPTION CONTINUE END-CALL.
ENTRY 'CC-ALT'. GOBACK.
END PROGRAM CHILD-COMM.
IDENTIFICATION DIVISION. PROGRAM-ID. CHILD-INIT IS INITIAL.
DATA DIVISION. WORKING-STORAGE SECTION. 01 CI-WS PIC X(4).
LOCAL-STORAGE SECTION. 01 CI-LS PIC X(4).
PROCEDURE DIVISION. CALL 'CHILD-COMM'. GOBACK.
END PROGRAM CHILD-INIT.
IDENTIFICATION DIVISION. PROGRAM-ID. SIB-PRIV AS "sib_priv_alias".
PROCEDURE DIVISION. GOBACK. END PROGRAM SIB-PRIV.
IDENTIFICATION DIVISION. PROGRAM-ID. NEST-DUP AS 'PLAIN-TOP'.
PROCEDURE DIVISION. GOBACK. END PROGRAM NEST-DUP.
END PROGRAM OUTER-M11.
IDENTIFICATION DIVISION. PROGRAM-ID. SAME-AS AS 'SAME-AS'.
PROCEDURE DIVISION.
CALL 'PLAIN-TOP'. CALL 'PLAIN-TOP' ON EXCEPTION CONTINUE END-CALL.
CALL 'OUTER-M11'. CALL 'OUTER-M11' ON EXCEPTION CONTINUE END-CALL.
CALL 'INIT-AS'. CALL 'CH-PROG'.
CALL 'CHILD-COMM' ON EXCEPTION CONTINUE END-CALL.
CALL 'SAME-AS' ON EXCEPTION CONTINUE END-CALL. GOBACK.
END PROGRAM SAME-AS.
"#;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    must(lower_full(src, &dcfg));
}

/// Exercises `SET` pointer/address/`ENTRY` forms, pointer relational operators, `ALLOCATE`
/// initialization variants, `FREE`, and `CANCEL`.
#[test]
fn pointer_set_compare_allocate_free_and_cancel_modes() {
    let src = r"
  >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
FUNCTION-ID. F-STR.
DATA DIVISION.
LINKAGE SECTION.
01 R-S PIC X(4) VALUE 'INIT'.
PROCEDURE DIVISION RETURNING R-S.
GOBACK.
END FUNCTION F-STR.

IDENTIFICATION DIVISION.
PROGRAM-ID. PTR-M11.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
FUNCTION F-STR
FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DYN-CALLEE PIC X(16) VALUE 'EXT_MOD'.
01 PROG-PTR USAGE PROGRAM-POINTER.
01 DATA-PTR USAGE POINTER.
01 WS-ALP   PIC X(8) VALUE 'ABCDEFGH'.
01 B-REC BASED.
   05 B-P0  USAGE POINTER.
   05 B-SUB PIC X(4).
   05 B-P8  USAGE POINTER.
LINKAGE SECTION.
01 LK-ROOT.
   05 LK-CHILD PIC X(4).
PROCEDURE DIVISION USING LK-ROOT.
SET DATA-PTR TO ADDRESS OF LK-CHILD.
SET DATA-PTR TO DATA-PTR.
SET ADDRESS OF B-REC TO DATA-PTR.
SET DATA-PTR UP BY 1.
SET DATA-PTR DOWN BY 1.
SET PROG-PTR TO ENTRY 'EXT_ENTRY'.
SET PROG-PTR TO ENTRY WS-ALP.
SET PROG-PTR TO ENTRY FUNCTION TRIM(WS-ALP).
SET PROG-PTR TO ENTRY FUNCTION F-STR().
IF DATA-PTR = NULL OR DATA-PTR NOT = ADDRESS OF WS-ALP OR DATA-PTR < ZERO OR DATA-PTR <= LOW-VALUE OR DATA-PTR > 1 OR DATA-PTR >= DATA-PTR
    CONTINUE
END-IF.
ALLOCATE 16 CHARACTERS RETURNING DATA-PTR.
ALLOCATE 16 CHARACTERS INITIALIZED TO ZERO RETURNING DATA-PTR.
ALLOCATE 16 CHARACTERS INITIALIZED TO SPACE RETURNING DATA-PTR.
ALLOCATE 16 CHARACTERS INITIALIZED TO HIGH-VALUE RETURNING DATA-PTR.
ALLOCATE 16 CHARACTERS INITIALIZED TO LOW-VALUE RETURNING DATA-PTR.
ALLOCATE 16 CHARACTERS INITIALIZED TO QUOTE RETURNING DATA-PTR.
ALLOCATE 16 CHARACTERS INITIALIZED TO ALL 'XY' RETURNING DATA-PTR.
ALLOCATE 16 CHARACTERS INITIALIZED TO WS-ALP RETURNING DATA-PTR.
ALLOCATE B-REC.
ALLOCATE B-REC INITIALIZED RETURNING DATA-PTR.
FREE B-REC DATA-PTR.
CANCEL 'EXT_MOD' DYN-CALLEE.
GOBACK.
END PROGRAM PTR-M11.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    must(lower_full(src, &dcfg));
}

/// Exercises dynamic and `PROGRAM-POINTER` `CALL` marshalling across `OMITTED`, `BY CONTENT`,
/// `BY VALUE`, and `RETURNING` operands.
#[test]
fn dynamic_and_program_pointer_call_argument_marshalling() {
    let src = r"
  >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
FUNCTION-ID. F-STR.
DATA DIVISION.
LINKAGE SECTION.
01 R-S PIC X(4) VALUE 'INIT'.
PROCEDURE DIVISION RETURNING R-S.
GOBACK.
END FUNCTION F-STR.

IDENTIFICATION DIVISION.
PROGRAM-ID. CALL-M11.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
FUNCTION F-STR
FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DYN-CALLEE PIC X(16) VALUE 'EXT_MOD'.
01 PROG-PTR USAGE PROGRAM-POINTER.
01 DATA-PTR USAGE POINTER.
01 WS-ALP   PIC X(8) VALUE 'ABCDEFGH'.
01 WS-COMP  PIC S9(8) COMP VALUE -42.
01 WS-ZD    PIC S9(4)V99 VALUE -12.34.
01 WS-PK    PIC S9(5) COMP-3 VALUE 123.
01 WS-C1    COMP-1 VALUE 1.5.
01 WS-C2    COMP-2 VALUE 2.5.
01 WS-NAT   PIC N(2) VALUE N'AB'.
01 ODO-CNT  PIC 9(2) COMP-5 VALUE 2.
01 ODO-GRP.
   05 ODO-EL PIC X(2) OCCURS 1 TO 4 DEPENDING ON ODO-CNT.
PROCEDURE DIVISION.
CALL DYN-CALLEE USING
    OMITTED
    BY CONTENT WS-ALP 'LIT' NULL FUNCTION TRIM(WS-ALP) FUNCTION F-STR() FUNCTION ORD('A') ADDRESS OF WS-ALP 123 -45 0 1.25 -0.00 LENGTH OF ODO-GRP
    BY VALUE ADDRESS OF WS-ALP DATA-PTR WS-COMP WS-ZD WS-PK WS-C1 WS-C2 WS-NAT 77 -9 1.25 -1.25 LENGTH OF WS-ALP LENGTH OF ODO-GRP
    RETURNING DATA-PTR
END-CALL.
CALL PROG-PTR RETURNING OMITTED ON EXCEPTION CONTINUE END-CALL.
GOBACK.
END PROGRAM CALL-M11.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    must(lower_full(src, &dcfg));
}

/// Exercises `FD` `X"91"` file-connector bridge descriptors across sequential, line-sequential,
/// optional relative/random, and indexed/dynamic organizations.
#[test]
fn fd_x91_bridge_call_organizations_and_access_modes() {
    let src = r"
  >>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. FD-M11.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F-SEQ ASSIGN 's.dat' ORGANIZATION SEQUENTIAL FILE STATUS IS FS-CODE.
SELECT F-LS  ASSIGN 'l.dat' ORGANIZATION LINE SEQUENTIAL.
SELECT OPTIONAL F-REL ASSIGN 'r.dat' ORGANIZATION RELATIVE ACCESS RANDOM RELATIVE KEY IS REL-K.
SELECT F-IDX ASSIGN 'i.dat' ORGANIZATION INDEXED ACCESS DYNAMIC RECORD KEY IS IDX-K.
DATA DIVISION.
FILE SECTION.
FD F-SEQ.
01 R-SEQ PIC X(8).
FD F-LS.
01 R-LS  PIC X(8).
FD F-REL.
01 R-REL PIC X(8).
FD F-IDX.
01 R-IDX.
   05 IDX-K PIC X(4).
WORKING-STORAGE SECTION.
01 FS-CODE PIC XX.
01 REL-K   PIC 9(4) COMP VALUE 1.
01 WS-C5   PIC S9(8) COMP-5 VALUE 99.
PROCEDURE DIVISION.
DISPLAY FS-CODE.
CALL X'91' USING WS-C5 WS-C5 F-SEQ.
CALL X'91' USING WS-C5 WS-C5 F-LS.
CALL X'91' USING WS-C5 WS-C5 F-REL.
CALL X'91' USING WS-C5 WS-C5 F-IDX.
GOBACK.
END PROGRAM FD-M11.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    must(lower_full(src, &dcfg));
}

/// Exercises `default_byte != 0` pointer-leaf zeroing, native-endian `TruncateToPic`,
/// `extract_program_id_as_literal` edge headers, and UDF `returning_item` missing/invalid ids.
#[test]
fn comp5_default_byte_native_trunc_as_headers_and_udf_returning_edges() {
    let built = build_comp5_synthetic_fixture();
    must(built.is_some());
    let _ignored = built.map(|(mut h, mut sm, interner)| {
        let ctx = CobolMlirContext::new();
        let bad_id = DataItemId::new(9999);

        h.0.programs.iter_mut().for_each(|p| {
            p.formatting.default_byte = Some(b'X');
        });
        must(lower_hir_to_cobol_mlir(&ctx, &h, &sm, &interner).is_ok());

        let mut h_nat = h.clone();
        h_nat
            .0
            .programs
            .iter_mut()
            .flat_map(|p| p.data_items.iter_mut())
            .for_each(|it| {
                if let HirType::BinaryInt { trunc, .. } = &mut it.ty {
                    *trunc = TruncationPolicy::TruncateToPic;
                }
            });
        must(lower_hir_to_cobol_mlir(&ctx, &h_nat, &sm, &interner).is_ok());

        for hdr_txt in [
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P1 XAS 'no'.\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P2 AS 123.\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P3 AS 'unclosed.\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P4 AS 'single.alias'.\n",
            "PROGRAM-ID.AS\"q1\".\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P5 AS'q2'.\n",
        ] {
            let fid = sm
                .add_file(String::from("hdr_edge.cob"), String::from(hdr_txt))
                .unwrap_or(FileId::new(0));
            let mut h_hdr = h.clone();
            h_hdr.0.programs.get_mut(0).into_iter().for_each(|p| {
                p.data_items.clear();
                p.span = SourceSpan::new(
                    fid,
                    ByteOffset::ZERO,
                    ByteLength::new(40),
                    ExpansionId::ROOT,
                );
            });
            must(lower_hir_to_cobol_mlir(&ctx, &h_hdr, &sm, &interner).is_ok());
        }

        for udf_ret in [None, Some(bad_id)] {
            let mut h_udf = h.clone();
            h_udf.0.functions.first_mut().into_iter().for_each(|f| {
                f.body.returning_item = udf_ret;
            });
            must(lower_hir_to_cobol_mlir(&ctx, &h_udf, &sm, &interner).is_ok());
        }
    });
}

/// Exercises `is_local_storage_or_index_root` and `place_has_dynamic_odo` across synthetic
/// hierarchy items, `INDEXED BY` references, and nested `depending_on` dimensions.
#[test]
fn local_storage_index_root_and_dynamic_odo_synthetic_classifiers() {
    let built = build_comp5_synthetic_fixture();
    must(built.is_some());
    let _ignored = built.map(|(h, _, _)| {
        let bad_id = DataItemId::new(9999);
        h.0.programs.last().into_iter().for_each(|p| {
            must(!is_local_storage_or_index_root(bad_id, p));
            let mut ls_prog = p.clone();
            ls_prog.data_items = build_synthetic_ls_and_odo_items(p.span);
            must(is_local_storage_or_index_root(DataItemId::new(0), &ls_prog));
            must(is_local_storage_or_index_root(DataItemId::new(1), &ls_prog));
            must(!place_has_dynamic_odo(bad_id, &ls_prog.data_items));
            must(!place_has_dynamic_odo(
                DataItemId::new(0),
                &ls_prog.data_items,
            ));
            must(place_has_dynamic_odo(
                DataItemId::new(2),
                &ls_prog.data_items,
            ));
            must(place_has_dynamic_odo(
                DataItemId::new(5),
                &ls_prog.data_items,
            ));
        });
    });
}

/// Exercises valid-span synthetic program mutations (`CallFunction` `TRIM`, `FD` sentinels,
/// live-symbol wire edge items, `Sentence`-wrapped `AltEntry`, and unresolved formal ids).
#[test]
fn synthetic_valid_span_call_alt_entry_and_live_symbol_edges() {
    let built = build_comp5_synthetic_fixture();
    must(built.is_some());
    let _ignored = built.map(|(mut h_syn, sm, mut interner)| {
        let ctx = CobolMlirContext::new();
        let bad_sp = SourceSpan::new(
            FileId::new(999),
            ByteOffset::ZERO,
            ByteLength::new(1),
            ExpansionId::ROOT,
        );
        let bad_id = DataItemId::new(9999);
        h_syn.0.programs.iter_mut().for_each(|p| {
            p.formatting.default_byte = Some(b'X');
        });
        h_syn.0.programs.last_mut().into_iter().for_each(|p| {
            mutate_asbestos_live_symbol_items(p, &mut interner, bad_sp, bad_id);
            append_asbestos_synthetic_entry_calls(p, &mut interner);
            append_asbestos_synthetic_alt_entry_para(p, bad_id);
        });
        must(lower_hir_to_cobol_mlir(&ctx, &h_syn, &sm, &interner).is_ok());
    });
}

/// Exercises unmapped child span errors and unsupported synthetic HIR operand diagnostics across
/// `Call`, `SetPointer`, `Free`, `Cancel`, and `HirCondition::Omitted`.
#[test]
fn synthetic_invalid_span_and_unsupported_hir_stmt_error_guards() {
    let built = build_comp5_synthetic_fixture();
    must(built.is_some());
    let _ignored = built.map(|(mut h, sm, mut interner)| {
        let ctx = CobolMlirContext::new();
        let ord_sym = interner
            .intern("ORD")
            .unwrap_or(coblang_common::SymbolId::new(0));
        let bad_sp = SourceSpan::new(
            FileId::new(999),
            ByteOffset::ZERO,
            ByteLength::new(1),
            ExpansionId::ROOT,
        );
        let bad_id = DataItemId::new(9999);
        h.0.programs.iter_mut().for_each(|p| {
            p.formatting.default_byte = Some(b'X');
        });

        let mut h_bad_child = h.clone();
        h_bad_child.0.programs.last_mut().into_iter().for_each(|p| {
            p.nested.first_mut().into_iter().for_each(|ch| {
                ch.span = bad_sp;
            });
        });
        must(lower_hir_to_cobol_mlir(&ctx, &h_bad_child, &sm, &interner).is_err());

        let ok_sp = h.0.programs.first().map_or(bad_sp, |p| p.span);
        for bad_stmt in build_unsupported_synthetic_hir_stmts(ok_sp, ord_sym, bad_id) {
            let mut h_err = h.clone();
            h_err.0.programs.first_mut().into_iter().for_each(|p| {
                p.entry_statements.push(bad_stmt.clone());
            });
            must(lower_hir_to_cobol_mlir(&ctx, &h_err, &sm, &interner).is_err());
        }
    });
}
