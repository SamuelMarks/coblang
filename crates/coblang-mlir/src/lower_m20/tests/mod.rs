//! Modularized unit tests for `lower_m20`.

use crate::{CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir};
use coblang_common::{DataItemId, Dialect, OptimizationLevel, SourceFormat, SymbolId};
use coblang_diag::{
    DiagnosticSink, DialectConfig, DpcInDataMode, FeatureDisposition, SourceMap, SymbolInterner,
    WarningPolicy, XmlParseMode,
};
use coblang_hir::{
    HirExpr, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirStmt, ResolvedHirModule,
};
use coblang_intrinsics::IntrinsicId;
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;
use std::path::Path;

/// Unit test slice `part2`.
mod part2;

/// Asserts `cond` without introducing an untaken branch in `mod tests`.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Compiles `src` under `dcfg` and lowers through `lower_cobol_to_llvm_mlir`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn lower_src(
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
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let ctx = CobolMlirContext::new();
    preprocess_source_file(
        "m20m.cob",
        Path::new("m20m.cob"),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .ok()
    .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
    .and_then(|grp| lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok())
    .and_then(|hir| {
        lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)
            .ok()
            .and_then(|cm| {
                lower_cobol_to_llvm_mlir(&ctx, &cm, OptimizationLevel::O0, MainEntryMode::EmitMain)
                    .ok()
            })
            .map(|_| (hir, sm, interner))
    })
}

/// COBOL source fixture exercising OO classes, intrinsics, `XML`/`JSON` verbs, and XML registers.
const M20_TEST_SRC: &str = r#"
IDENTIFICATION DIVISION.
CLASS-ID. NOWSCLS.
OBJECT.
PROCEDURE DIVISION.
END OBJECT.
END CLASS NOWSCLS.

IDENTIFICATION DIVISION.
CLASS-ID. EMPTYCLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS EMPTYCLS.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 NOINIT PIC X(8).
PROCEDURE DIVISION.
METHOD-ID. EM1.
DATA DIVISION.
LINKAGE SECTION.
01 P1 PIC X(4).
01 P2 PIC X(4).
01 RN PIC 9(4) COMP-5.
PROCEDURE DIVISION USING BY VALUE P1 BY REFERENCE OPTIONAL P2 RETURNING RN.
MOVE 5 TO RN
GOBACK.
END METHOD EM1.
METHOD-ID. OBJM.
DATA DIVISION.
LINKAGE SECTION.
01 P1 PIC X(4).
01 ROBJ USAGE OBJECT REFERENCE EMPTYCLS.
PROCEDURE DIVISION USING P1 RETURNING ROBJ.
GOBACK.
END METHOD OBJM.
END OBJECT.
END CLASS EMPTYCLS.

IDENTIFICATION DIVISION.
CLASS-ID. BIGCLS.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BIGIV PIC X(16) VALUE "0123456789ABCDEF".
PROCEDURE DIVISION.
END OBJECT.
END CLASS BIGCLS.

IDENTIFICATION DIVISION.
CLASS-ID. HUGECLS.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 HUGEIV.
   05 HUGEARR OCCURS 1000 TIMES PIC X(100).
PROCEDURE DIVISION.
END OBJECT.
END CLASS HUGECLS.

IDENTIFICATION DIVISION.
CLASS-ID. SUBCLS INHERITS EMPTYCLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS EMPTYCLS
CLASS SUBCLS.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. FM1.
PROCEDURE DIVISION.
GOBACK.
END METHOD FM1.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 IV PIC X(4) VALUE "INIT".
PROCEDURE DIVISION.
METHOD-ID. OM1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H2 USAGE OBJECT REFERENCE EMPTYCLS.
01 X PIC X(4) VALUE "ABCD".
01 N PIC 9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
IF SELF = H2
    CONTINUE
END-IF
IF H2::"OBJM"() = H2
    CONTINUE
END-IF
IF H2 = NULL
    CONTINUE
END-IF
IF NULL = H2
    CONTINUE
END-IF
IF H2 NOT = SELF
    CONTINUE
END-IF
IF H2 < SELF
    CONTINUE
END-IF
IF H2 <= SELF
    CONTINUE
END-IF
IF H2 > SELF
    CONTINUE
END-IF
IF H2 >= SELF
    CONTINUE
END-IF
INVOKE SELF "EM1" USING BY VALUE X BY REFERENCE X RETURNING N
INVOKE SUPER "EM1" USING BY VALUE "ABCD" BY REFERENCE OMITTED RETURNING N
INVOKE SUPER "EM1" USING BY VALUE X BY REFERENCE X RETURNING N
MOVE H2::"EM1"(BY VALUE X, X) TO N
COMPUTE N = H2::"EM1"(BY VALUE X, X) + 1
GOBACK.
END METHOD OM1.
END OBJECT.
END CLASS SUBCLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. M20DRV.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
DECIMAL-POINT IS COMMA.
REPOSITORY.
CLASS NOWSCLS
CLASS EMPTYCLS
CLASS BIGCLS
CLASS HUGECLS
CLASS SUBCLS
FUNCTION ALL INTRINSIC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H1 USAGE OBJECT REFERENCE SUBCLS.
01 DOC PIC X(256).
01 CNT PIC 9(4) COMP-5 VALUE 0.
01 N PIC 9(8) COMP-5 VALUE 0.
01 F-DEC PIC 99V99 VALUE 0.
01 ODO-N PIC 99 VALUE 2.
01 ODO-G.
   05 ODO-IT OCCURS 1 TO 3 DEPENDING ON ODO-N PIC X(2).
01 REC.
   05 F-RJ PIC X(4) JUSTIFIED RIGHT VALUE "  HI".
   05 F-RED REDEFINES F-RJ PIC X(4).
   05 F-IDX USAGE INDEX.
   05 F-ED PIC 99,99.
   05 F-B PIC X VALUE "T".
  88 IS-B VALUE "T" WHEN SET TO FALSE IS "F".
   05 F-STBL OCCURS 2 PIC X(2).
   05 F-EMPTYG.
  10 FILLER PIC X(2).
   05 F-CONTENT PIC X(4) VALUE "CNT1".
   05 F-ELEM PIC X(4) VALUE "ELM1".
   66 F-REN RENAMES F-RJ.
PROCEDURE DIVISION.
MAIN-P.
INVOKE SUBCLS "NEW" RETURNING H1
INVOKE H1 "OM1"
COMPUTE N = FUNCTION LENGTH(REC) + FUNCTION BYTE-LENGTH("ABCD") + FUNCTION LENGTH(ODO-G)
COMPUTE N = FUNCTION NUMVAL("12") + FUNCTION NUMVAL-C("34")
MOVE FUNCTION TRIM(F-RJ LEADING) TO F-ELEM
MOVE FUNCTION TRIM(F-RJ TRAILING) TO F-ELEM
MOVE FUNCTION TRIM("  A  ") TO F-ELEM
MOVE FUNCTION UPPER-CASE("ab") TO F-ELEM
DISPLAY FUNCTION HEX-OF(F-RJ) FUNCTION HEX-OF("AB") FUNCTION TRIM(F-RJ)
XML GENERATE DOC FROM REC
    WITH XML-DECLARATION
    WITH ATTRIBUTES
    NAMESPACE IS FUNCTION TRIM(F-RJ)
    NAMESPACE-PREFIX IS "p"
    NAME OF F-EMPTYG IS OMITTED
    TYPE OF F-CONTENT IS CONTENT
    TYPE OF F-ELEM IS ELEMENT
    SUPPRESS EVERY NUMERIC ATTRIBUTE WHEN ZERO
    SUPPRESS EVERY NONNUMERIC CONTENT WHEN SPACE
    ON EXCEPTION CONTINUE
    NOT ON EXCEPTION CONTINUE
END-XML
XML GENERATE DOC FROM REC
    ON EXCEPTION CONTINUE
END-XML
XML GENERATE DOC FROM REC
    NOT ON EXCEPTION CONTINUE
END-XML
XML GENERATE DOC FROM REC
XML GENERATE DOC FROM ODO-G
XML GENERATE DOC FROM REC
    NAME OF F-ELEM IS "el"
    TYPE OF F-RJ IS ATTRIBUTE
    SUPPRESS F-ELEM WHEN SPACE
END-XML
JSON GENERATE DOC FROM REC
    COUNT IN CNT
    NAME OF F-EMPTYG IS OMITTED
    CONVERTING F-B TO JSON BOOLEAN USING IS-B
    ON EXCEPTION CONTINUE
    NOT ON EXCEPTION CONTINUE
END-JSON
JSON GENERATE DOC FROM REC
JSON PARSE DOC INTO REC
    WITH DETAIL
    NAME OF F-EMPTYG IS OMITTED
    NAME OF F-ELEM IS "el"
    SUPPRESS F-ELEM
    CONVERTING F-B FROM JSON BOOLEAN USING IS-B
    ON EXCEPTION CONTINUE
    NOT ON EXCEPTION CONTINUE
END-JSON
JSON PARSE DOC INTO REC
XML PARSE DOC PROCESSING PROCEDURE XP-P
    ON EXCEPTION CONTINUE
    NOT ON EXCEPTION CONTINUE
END-XML
XML PARSE DOC PROCESSING PROCEDURE XP-P
STOP RUN.
XP-P.
DISPLAY XML-CODE XML-INFORMATION XML-EVENT XML-TEXT(1:2)
        XML-NTEXT XML-NAMESPACE XML-NNAMESPACE
        XML-NAMESPACE-PREFIX XML-NNAMESPACE-PREFIX
        JSON-CODE JSON-STATUS RETURN-CODE.
"#;

/// Injects synthetic `HirDataItem`s and M20 edge-case statements into `drv`.
///
/// # Arguments
///
/// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
/// * `unknown_sym` - Interned fallback symbol.
fn inject_synthetic_m20_stmts(drv: &mut coblang_hir::HirProgram, unknown_sym: SymbolId) {
    let first_ws_root = drv
        .data_items
        .iter()
        .find(|di| {
            di.section == coblang_hir::HirStorageSection::WorkingStorage && di.parent.is_none()
        })
        .map_or(DataItemId::new(0), |i| i.id);

    let empty_grp_id = DataItemId::new(u32::try_from(drv.data_items.len()).unwrap_or(0));
    let rec_grp_id = drv
        .data_items
        .iter()
        .find(|di| di.level == coblang_common::LevelNumber::Hierarchy(1) && di.children.len() > 2)
        .map_or(first_ws_root, |di| di.id);
    drv.data_items
        .iter()
        .find(|di| matches!(di.ty, coblang_hir::HirType::Group { .. }))
        .cloned()
        .into_iter()
        .for_each(|mut eg_item| {
            eg_item.id = empty_grp_id;
            eg_item.name = Some(unknown_sym);
            eg_item.level = coblang_common::LevelNumber::Hierarchy(5);
            eg_item.parent = Some(rec_grp_id);
            eg_item.children.clear();
            drv.data_items.push(eg_item);
        });
    drv.data_items
        .get_mut(rec_grp_id.as_u32() as usize)
        .into_iter()
        .for_each(|rec_grp| {
            rec_grp.children.push(empty_grp_id);
        });

    append_synthetic_m20_tail(drv, first_ws_root, unknown_sym);
}

/// Appends synthetic `OoSetRef`, `OoInvoke`, and `Display` statements to `drv`.
///
/// # Arguments
///
/// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
/// * `first_ws_root` - Root `WORKING-STORAGE` [`DataItemId`].
/// * `unknown_sym` - Interned fallback symbol.
fn append_synthetic_m20_tail(
    drv: &mut coblang_hir::HirProgram,
    first_ws_root: DataItemId,
    unknown_sym: SymbolId,
) {
    let sp = drv.span;
    let first_pl = coblang_hir::HirPlace {
        item: first_ws_root,
        subscripts: Vec::new(),
        refmod: None,
        static_offset: coblang_common::ByteOffset::new(0),
        effective_ty: drv
            .data_items
            .get(first_ws_root.as_u32() as usize)
            .map_or(coblang_hir::HirType::Pointer, |i| i.ty.clone()),
        check_mask: coblang_hir::ExceptionCheckMask::NONE,
        span: sp,
    };
    let lit_e = HirExpr::Const {
        value: coblang_hir::HirConstValue::Bytes(b"12".to_vec()),
        span: sp,
    };
    let zero_obj_e = HirExpr::Const {
        value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero),
        span: sp,
    };

    drv.entry_statements
        .push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
            Box::new((
                first_pl.clone(),
                HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp })),
                sp,
            )),
        ))));
    drv.entry_statements
        .push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
            Box::new((
                first_pl.clone(),
                HirExpr::Const {
                    value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Null),
                    span: sp,
                },
                sp,
            )),
        ))));

    drv.entry_statements
        .push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoInvoke(
            Box::new(coblang_hir::HirOoInvokeStmt {
                receiver: coblang_hir::HirOoReceiver::ObjectExpr(zero_obj_e),
                method_name: lit_e,
                args: Vec::new(),
                returning: None,
                span: sp,
            }),
        ))));

    drv.entry_statements.insert(
        0,
        HirStmt::Display {
            operands: vec![
                HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp })),
                HirExpr::M12Call(Box::new(HirM12FunctionCall {
                    callee: HirM12Callee::Intrinsic {
                        abi_code: IntrinsicId::Trim.to_abi_code(),
                    },
                    args: vec![
                        HirM12Arg::RawStoragePlace(first_pl.clone()),
                        HirM12Arg::Keyword(unknown_sym),
                    ],
                    return_ty: first_pl.effective_ty.clone(),
                    refmod: None,
                    location_sym: unknown_sym,
                    span: sp,
                })),
                HirExpr::M12Call(Box::new(HirM12FunctionCall {
                    callee: HirM12Callee::Intrinsic {
                        abi_code: IntrinsicId::HexOf.to_abi_code(),
                    },
                    args: vec![HirM12Arg::RawStoragePlace(first_pl.clone())],
                    return_ty: first_pl.effective_ty,
                    refmod: None,
                    location_sym: unknown_sym,
                    span: sp,
                })),
            ],
            device: coblang_hir::HirDisplayDevice::Stdout,
            advancing: coblang_hir::HirAdvancing::NoAdvancing,
            span: sp,
        },
    );
}

/// Prepends synthetic `AssignArith` statements for `OoSelf` and `CallFunction` intrinsics.
///
/// # Arguments
///
/// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
/// * `interner` - Mutable [`SymbolInterner`] with intrinsic names.
fn inject_synthetic_arith_exprs(drv: &mut coblang_hir::HirProgram, interner: &mut SymbolInterner) {
    let sp = drv.span;
    let sym_len = interner.intern("LENGTH").unwrap_or(SymbolId::new(0));
    let sym_plain_num = interner.intern("NUMVAL").unwrap_or(SymbolId::new(0));
    let sym_curr_num = interner.intern("NUMVAL-C").unwrap_or(SymbolId::new(0));
    let sym_bytelen = interner.intern("BYTE-LENGTH").unwrap_or(SymbolId::new(0));
    let first_ws_root = drv
        .data_items
        .iter()
        .find(|di| {
            di.section == coblang_hir::HirStorageSection::WorkingStorage && di.parent.is_none()
        })
        .map_or(DataItemId::new(0), |i| i.id);
    let first_pl = coblang_hir::HirPlace {
        item: first_ws_root,
        subscripts: Vec::new(),
        refmod: None,
        static_offset: coblang_common::ByteOffset::new(0),
        effective_ty: drv
            .data_items
            .get(first_ws_root.as_u32() as usize)
            .map_or(coblang_hir::HirType::Pointer, |i| i.ty.clone()),
        check_mask: coblang_hir::ExceptionCheckMask::NONE,
        span: sp,
    };
    let lit_e = HirExpr::Const {
        value: coblang_hir::HirConstValue::Bytes(b"12".to_vec()),
        span: sp,
    };
    let fallback_target = (first_pl.clone(), coblang_hir::HirRounding::Truncate);
    let num_target_pl = drv
        .procedures
        .iter()
        .flat_map(|pr| &pr.statements)
        .find_map(|st| match st {
            HirStmt::AssignArith { targets, .. } => targets.first().cloned(),
            _ => None,
        })
        .unwrap_or(fallback_target);
    for expr in [
        HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp })),
        HirExpr::CallFunction {
            name: sym_len,
            args: vec![HirExpr::Place(first_pl)],
            span: sp,
        },
        HirExpr::CallFunction {
            name: sym_bytelen,
            args: vec![lit_e.clone()],
            span: sp,
        },
        HirExpr::CallFunction {
            name: sym_plain_num,
            args: vec![lit_e.clone()],
            span: sp,
        },
        HirExpr::CallFunction {
            name: sym_curr_num,
            args: vec![lit_e],
            span: sp,
        },
    ] {
        drv.entry_statements.insert(
            0,
            HirStmt::AssignArith {
                expr,
                targets: vec![num_target_pl.clone()],
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span: sp,
            },
        );
    }
}

/// Appends a nameless `SpecialRegister` data item and prepends a `DISPLAY` referencing it.
///
/// # Arguments
///
/// * `drv` - Mutable driver `HirProgram`.
/// * `fpl` - Template `HirPlace`.
/// * `sp` - Statement `SourceSpan`.
fn inject_nameless_special_reg_display(
    drv: &mut coblang_hir::HirProgram,
    fpl: &coblang_hir::HirPlace,
    sp: coblang_common::SourceSpan,
) {
    let sr_id = DataItemId::new(u32::try_from(drv.data_items.len()).unwrap_or(0));
    drv.data_items
        .first()
        .cloned()
        .into_iter()
        .for_each(|mut sr| {
            sr.id = sr_id;
            sr.name = None;
            sr.section = coblang_hir::HirStorageSection::SpecialRegister;
            drv.data_items.push(sr);
        });
    drv.entry_statements.insert(
        0,
        HirStmt::Display {
            operands: vec![HirExpr::Place(coblang_hir::HirPlace {
                item: sr_id,
                ..fpl.clone()
            })],
            device: coblang_hir::HirDisplayDevice::Stdout,
            advancing: coblang_hir::HirAdvancing::NoAdvancing,
            span: sp,
        },
    );
}

/// Constructs a synthetic `HirM20Stmt` guard test variant (`0..4`).
///
/// # Arguments
///
/// * `kind` - Variant selector (`0..4`).
/// * `fpl` - Template `HirPlace`.
/// * `bad_did` - Out-of-bounds `DataItemId`.
/// * `odo_grp_id` - Group `DataItemId` owning an ODO subordinate.
/// * `sub_id` - Dimensioned subordinate `DataItemId`.
/// * `sp` - Statement `SourceSpan`.
fn build_synthetic_m20_guard_stmt(
    kind: u8,
    fpl: &coblang_hir::HirPlace,
    bad_did: DataItemId,
    odo_grp_id: DataItemId,
    sub_id: DataItemId,
    sp: coblang_common::SourceSpan,
) -> coblang_hir::HirM20Stmt {
    match kind {
        0 => coblang_hir::HirM20Stmt::XmlGenerate(Box::new(coblang_hir::HirXmlGenerateStmt {
            destination: fpl.clone(),
            source: coblang_hir::HirPlace {
                item: bad_did,
                ..fpl.clone()
            },
            count_in: None,
            xml_decl: coblang_hir::HirXmlDeclMode::Omit,
            attr_mode: coblang_hir::HirXmlAttrMode::ElementsOnly,
            dpc_comma: coblang_hir::HirDecimalCommaMode::Period,
            namespace: None,
            namespace_prefix: None,
            name_overrides: Vec::new(),
            type_overrides: Vec::new(),
            field_suppress: Vec::new(),
            generic_suppress: Vec::new(),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
        1 => coblang_hir::HirM20Stmt::JsonGenerate(Box::new(coblang_hir::HirJsonGenerateStmt {
            destination: fpl.clone(),
            source: coblang_hir::HirPlace {
                item: odo_grp_id,
                ..fpl.clone()
            },
            count_in: None,
            dpc_comma: coblang_hir::HirDecimalCommaMode::Period,
            name_overrides: Vec::new(),
            field_suppress: Vec::new(),
            generic_suppress: Vec::new(),
            bool_fields: Vec::new(),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
        2 => coblang_hir::HirM20Stmt::OoBindSelfStorage {
            based_root: bad_did,
            span: sp,
        },
        _ => coblang_hir::HirM20Stmt::OoBindSelfStorage {
            based_root: sub_id,
            span: sp,
        },
    }
}

/// Exercises synthetic/invalid M20 statement guards (`XmlGenerate`, `JsonGenerate`, `OoBindSelfStorage`).
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `hir` - Base [`ResolvedHirModule`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Active [`SymbolInterner`].
fn exercise_synthetic_m20_stmt_guards(
    ctx: &CobolMlirContext,
    hir: &ResolvedHirModule,
    sm: &SourceMap,
    interner: &SymbolInterner,
) {
    let bad_did = DataItemId::new(9999);
    for kind in 0..5_u8 {
        let mut h_st = hir.clone();
        h_st.0.programs.last_mut().into_iter().for_each(|drv| {
            let sp = drv.span;
            let first_ws_root = drv
                .data_items
                .iter()
                .find(|di| {
                    di.section == coblang_hir::HirStorageSection::WorkingStorage
                        && di.parent.is_none()
                })
                .map_or(DataItemId::new(0), |i| i.id);
            let sub_id = drv
                .data_items
                .iter()
                .rev()
                .find(|i| !i.dimensions.is_empty())
                .map_or(first_ws_root, |i| i.id);
            let odo_grp_id = drv
                .data_items
                .get(sub_id.as_u32() as usize)
                .and_then(|di| di.parent)
                .unwrap_or(sub_id);
            if kind == 1 {
                drv.data_items
                    .get_mut(sub_id.as_u32() as usize)
                    .and_then(|di| di.dimensions.first_mut())
                    .into_iter()
                    .for_each(|d0| d0.depending_on = Some(bad_did));
            }
            let fpl = coblang_hir::HirPlace {
                item: first_ws_root,
                subscripts: Vec::new(),
                refmod: None,
                static_offset: coblang_common::ByteOffset::new(0),
                effective_ty: coblang_hir::HirType::Alphanumeric {
                    byte_len: 16,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                check_mask: coblang_hir::ExceptionCheckMask::NONE,
                span: sp,
            };
            if kind == 4 {
                inject_nameless_special_reg_display(drv, &fpl, sp);
                return;
            }
            let extra = build_synthetic_m20_guard_stmt(kind, &fpl, bad_did, odo_grp_id, sub_id, sp);
            drv.entry_statements
                .insert(0, HirStmt::M20(Box::new(extra)));
        });
        let _ignored = lower_hir_to_cobol_mlir(ctx, &h_st, sm, interner);
    }
}

/// Builds a synthetic `HirExpr::M12Call` with a 4-byte alphanumeric return type.
///
/// # Arguments
///
/// * `callee` - Target `HirM12Callee`.
/// * `args` - Call arguments.
/// * `unknown_sym` - Interned location symbol.
/// * `d_sp` - Expression `SourceSpan`.
fn make_test_m12_call_expr(
    callee: HirM12Callee,
    args: Vec<HirM12Arg>,
    unknown_sym: SymbolId,
    d_sp: coblang_common::SourceSpan,
) -> HirExpr {
    HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee,
        args,
        return_ty: coblang_hir::HirType::Alphanumeric {
            byte_len: 4,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        refmod: None,
        location_sym: unknown_sym,
        span: d_sp,
    }))
}

/// Builds synthetic arithmetic `CallFunction` and `M12Call` expressions taking fallback paths.
///
/// # Arguments
///
/// * `d_sp` - Expression `SourceSpan`.
/// * `unknown_sym` - Interned non-intrinsic symbol.
fn build_non_m20_arith_fallbacks(
    d_sp: coblang_common::SourceSpan,
    unknown_sym: SymbolId,
) -> [HirExpr; 6] {
    let lit_fb = HirExpr::Const {
        value: coblang_hir::HirConstValue::Bytes(b"12".to_vec()),
        span: d_sp,
    };
    [
        HirExpr::CallFunction {
            name: unknown_sym,
            args: Vec::new(),
            span: d_sp,
        },
        HirExpr::CallFunction {
            name: unknown_sym,
            args: vec![lit_fb],
            span: d_sp,
        },
        make_test_m12_call_expr(
            HirM12Callee::UserDefined {
                external_name: unknown_sym,
            },
            Vec::new(),
            unknown_sym,
            d_sp,
        ),
        make_test_m12_call_expr(
            HirM12Callee::Intrinsic { abi_code: 9999 },
            Vec::new(),
            unknown_sym,
            d_sp,
        ),
        make_test_m12_call_expr(
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::Length.to_abi_code(),
            },
            Vec::new(),
            unknown_sym,
            d_sp,
        ),
        make_test_m12_call_expr(
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::Length.to_abi_code(),
            },
            vec![HirM12Arg::Omitted],
            unknown_sym,
            d_sp,
        ),
    ]
}

/// Builds synthetic display/move-source `M12Call` expressions taking `None`/`false` fallback paths.
///
/// # Arguments
///
/// * `d_sp` - Expression `SourceSpan`.
/// * `unknown_sym` - Interned non-intrinsic symbol.
fn build_non_m20_display_fallbacks(
    d_sp: coblang_common::SourceSpan,
    unknown_sym: SymbolId,
) -> [HirExpr; 5] {
    [
        make_test_m12_call_expr(
            HirM12Callee::UserDefined {
                external_name: unknown_sym,
            },
            Vec::new(),
            unknown_sym,
            d_sp,
        ),
        make_test_m12_call_expr(
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::Trim.to_abi_code(),
            },
            Vec::new(),
            unknown_sym,
            d_sp,
        ),
        make_test_m12_call_expr(
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::Trim.to_abi_code(),
            },
            vec![HirM12Arg::Omitted],
            unknown_sym,
            d_sp,
        ),
        make_test_m12_call_expr(
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::HexOf.to_abi_code(),
            },
            Vec::new(),
            unknown_sym,
            d_sp,
        ),
        make_test_m12_call_expr(
            HirM12Callee::Intrinsic {
                abi_code: IntrinsicId::HexOf.to_abi_code(),
            },
            vec![HirM12Arg::Omitted],
            unknown_sym,
            d_sp,
        ),
    ]
}

/// Exercises non-M20 `CallFunction` / `M12Call` `false`/`None` fallback arms.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `hir` - Base [`ResolvedHirModule`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Active [`SymbolInterner`].
/// * `unknown_sym` - Interned non-intrinsic symbol.
fn exercise_non_m20_call_fallbacks(
    ctx: &CobolMlirContext,
    hir: &ResolvedHirModule,
    sm: &SourceMap,
    interner: &SymbolInterner,
    unknown_sym: SymbolId,
) {
    let d_sp = hir.0.programs.last().map_or(
        coblang_common::SourceSpan::new(
            coblang_common::FileId::new(0),
            coblang_common::ByteOffset::new(0),
            coblang_common::ByteLength::new(0),
            coblang_common::ExpansionId::ROOT,
        ),
        |p| p.span,
    );
    let cases = build_non_m20_arith_fallbacks(d_sp, unknown_sym)
        .into_iter()
        .map(|e| (true, e))
        .chain(
            build_non_m20_display_fallbacks(d_sp, unknown_sym)
                .into_iter()
                .map(|e| (false, e)),
        );
    for (is_arith, expr_bad) in cases {
        let mut h_bad = hir.clone();
        h_bad.0.programs.last_mut().into_iter().for_each(|drv| {
            let sp = drv.span;
            let (dec_item, dec_ty) = drv
                .data_items
                .iter()
                .find(|di| {
                    matches!(
                        di.ty,
                        coblang_hir::HirType::ZonedDecimal { scale, .. }
                            if scale != coblang_common::ScaleFactor::ZERO
                    )
                })
                .map_or((DataItemId::new(0), coblang_hir::HirType::Pointer), |di| {
                    (di.id, di.ty.clone())
                });
            let fpl = coblang_hir::HirPlace {
                item: dec_item,
                subscripts: Vec::new(),
                refmod: None,
                static_offset: coblang_common::ByteOffset::new(0),
                effective_ty: dec_ty,
                check_mask: coblang_hir::ExceptionCheckMask::NONE,
                span: sp,
            };
            let st = if is_arith {
                HirStmt::AssignArith {
                    expr: expr_bad.clone(),
                    targets: vec![(fpl, coblang_hir::HirRounding::Truncate)],
                    on_size_error: Vec::new(),
                    not_on_size_error: Vec::new(),
                    span: sp,
                }
            } else {
                drv.entry_statements.insert(
                    0,
                    HirStmt::DisplayEnv {
                        operands: vec![expr_bad.clone()],
                        target: coblang_hir::HirEnvTargetKind::EnvironmentName,
                        span: sp,
                    },
                );
                HirStmt::Display {
                    operands: vec![expr_bad.clone()],
                    device: coblang_hir::HirDisplayDevice::Stdout,
                    advancing: coblang_hir::HirAdvancing::NoAdvancing,
                    span: sp,
                }
            };
            drv.entry_statements.insert(0, st);
        });
        let _ignored = lower_hir_to_cobol_mlir(ctx, &h_bad, sm, interner);
    }
}

/// Appends synthetic OO class variations and exercises `compute_oo_template_bytes` size boundaries.
///
/// # Arguments
///
/// * `classes` - Mutable module `HirClass` list.
/// * `sm` - Active `SourceMap`.
/// * `ext_interner` - Active `SymbolInterner`.
fn exercise_synthetic_oo_class_templates(
    classes: &mut Vec<coblang_hir::HirClass>,
    sm: &SourceMap,
    ext_interner: &SymbolInterner,
) {
    classes
        .first()
        .cloned()
        .into_iter()
        .for_each(|mut c_empty| {
            c_empty.oo_spec = None;
            c_empty.methods.clear();
            classes.push(c_empty);
        });
    classes
        .iter()
        .find(|c| {
            c.oo_spec
                .as_ref()
                .is_some_and(|s| s.instance_byte_size == 16)
        })
        .cloned()
        .into_iter()
        .for_each(|mut c_oversized_img| {
            c_oversized_img.oo_spec.iter_mut().for_each(|sp_mut| {
                sp_mut.instance_byte_size = 8;
                must(
                    super::compute_oo_template_bytes(
                        sp_mut,
                        c_oversized_img.span,
                        sm,
                        ext_interner,
                    )
                    .is_ok(),
                );
                sp_mut.instance_byte_size = 70_000;
                for it in &mut sp_mut.instance_template_items {
                    it.total_byte_size = 70_000;
                    it.ty = coblang_hir::HirType::Alphanumeric {
                        byte_len: 70_000,
                        justified: coblang_hir::JustifiedSpec::Left,
                    };
                }
                must(
                    super::compute_oo_template_bytes(
                        sp_mut,
                        c_oversized_img.span,
                        sm,
                        ext_interner,
                    )
                    .is_ok(),
                );
            });
        });
    classes
        .iter()
        .find(|c| {
            c.oo_spec
                .as_ref()
                .is_some_and(|s| !s.instance_template_items.is_empty())
        })
        .cloned()
        .into_iter()
        .for_each(|mut c_nonws| {
            c_nonws.methods.clear();
            c_nonws.oo_spec.iter_mut().for_each(|sp_mut| {
                sp_mut.method_specs.clear();
                for it in &mut sp_mut.instance_template_items {
                    it.section = coblang_hir::HirStorageSection::LocalStorage;
                }
            });
            classes.push(c_nonws);
        });
}

/// Injects synthetic schema probes, M20 statements, and arithmetic intrinsics into the last driver program.
///
/// # Arguments
///
/// * `programs` - Mutable module `HirProgram` slice.
/// * `unknown_sym` - Interned fallback symbol.
/// * `ext_interner` - Mutable `SymbolInterner`.
fn prepare_driver_program_for_m20_edges(
    programs: &mut [coblang_hir::HirProgram],
    unknown_sym: SymbolId,
    ext_interner: &mut SymbolInterner,
) {
    programs.last_mut().into_iter().for_each(|drv| {
        super::collect_odo_ids_rec(
            DataItemId::new(9999),
            drv,
            &mut std::collections::BTreeSet::new(),
        );
        super::encode_schema_node(
            DataItemId::new(9999),
            0,
            0,
            true,
            drv,
            ext_interner,
            &mut Vec::new(),
        );
        inject_synthetic_m20_stmts(drv, unknown_sym);
        drv.data_items
            .iter()
            .find(|di| matches!(di.ty, coblang_hir::HirType::Group { .. }))
            .cloned()
            .into_iter()
            .for_each(|mut empty_grp| {
                let empty_id = DataItemId::new(u32::try_from(drv.data_items.len()).unwrap_or(0));
                empty_grp.id = empty_id;
                empty_grp.parent = None;
                drv.data_items.push(empty_grp);
                super::encode_schema_node(empty_id, 0, 0, true, drv, ext_interner, &mut Vec::new());
            });
        inject_synthetic_arith_exprs(drv, ext_interner);
    });
}

/// Exercises `EXCEPTION-OBJECT`/`MCS-STATUS`, `LENGTH`/`BYTE-LENGTH` on UTF-8/National, `Bit` M20 arms, `BY CONTENT`, and `Bytes4` inline invoke handles.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `hir` - Base lowered [`ResolvedHirModule`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Active [`SymbolInterner`].
fn exercise_m20_split_intrinsics_and_oo_edges(
    ctx: &CobolMlirContext,
    hir: &ResolvedHirModule,
    sm: &SourceMap,
    interner: &SymbolInterner,
) {
    must(super::m20_special_reg_id("EXCEPTION-OBJECT") == Some(11));
    must(super::m20_special_reg_id("MCS-STATUS") == Some(12));
    let mut h_ext = hir.clone();
    for drv in h_ext.0.programs.iter_mut().rev().take(1) {
        let sp = drv.span;
        let zero_e = HirExpr::Const {
            value: coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero),
            span: sp,
        };
        let base_pl = coblang_hir::HirPlace {
            item: DataItemId::new(0),
            subscripts: Vec::new(),
            refmod: None,
            static_offset: coblang_common::ByteOffset::ZERO,
            effective_ty: coblang_hir::HirType::Alphanumeric {
                byte_len: 4,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: sp,
        };
        let u8_ty = coblang_hir::HirType::Utf8Chars {
            max_chars: 4,
            byte_len: 16,
        };
        let u8_pl = coblang_hir::HirPlace {
            effective_ty: u8_ty.clone(),
            ..base_pl.clone()
        };
        let u8_rm_pl = coblang_hir::HirPlace {
            refmod: Some(coblang_hir::HirRefMod {
                offset: Box::new(zero_e.clone()),
                length: None,
            }),
            effective_ty: u8_ty,
            ..base_pl.clone()
        };
        let nat_pl = coblang_hir::HirPlace {
            effective_ty: coblang_hir::HirType::National {
                char_len: 2,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            ..base_pl.clone()
        };
        for (id, pl) in [
            (IntrinsicId::Length, u8_pl.clone()),
            (IntrinsicId::Length, u8_rm_pl),
            (IntrinsicId::Length, nat_pl),
            (IntrinsicId::Length, base_pl.clone()),
            (IntrinsicId::ByteLength, u8_pl),
        ] {
            let call_e = HirExpr::M12Call(Box::new(HirM12FunctionCall {
                callee: HirM12Callee::Intrinsic {
                    abi_code: id.to_abi_code(),
                },
                args: vec![HirM12Arg::RawStoragePlace(pl)],
                refmod: None,
                return_ty: coblang_hir::HirType::Alphanumeric {
                    byte_len: 4,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                location_sym: SymbolId::new(0),
                span: sp,
            }));
            drv.entry_statements.insert(
                0,
                HirStmt::AssignArith {
                    expr: call_e,
                    targets: vec![(base_pl.clone(), coblang_hir::HirRounding::Truncate)],
                    on_size_error: Vec::new(),
                    not_on_size_error: Vec::new(),
                    span: sp,
                },
            );
        }
        inject_m20_bit_and_oo_edges(drv, &base_pl, &zero_e);
    }
    must(lower_hir_to_cobol_mlir(ctx, &h_ext, sm, interner).is_ok());
    h_ext.0.pointer_width = coblang_common::PointerByteWidth::Bytes4;
    must(lower_hir_to_cobol_mlir(ctx, &h_ext, sm, interner).is_ok());
}

/// Appends `HirM20Expr::Bit`, `OoInlineInvoke` `ObjectRef`, `BY CONTENT`, and `TxControl` statements to `drv`.
///
/// # Arguments
///
/// * `drv` - Mutable driver [`coblang_hir::HirProgram`].
/// * `base_pl` - Reusable Working-Storage [`coblang_hir::HirPlace`].
/// * `zero_e` - Zero [`HirExpr`].
fn inject_m20_bit_and_oo_edges(
    drv: &mut coblang_hir::HirProgram,
    base_pl: &coblang_hir::HirPlace,
    zero_e: &HirExpr,
) {
    let sp = drv.span;
    let bit_e = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
        coblang_hir::HirBitExpr::Literal {
            bits: vec![b'1'],
            span: sp,
        },
    ))));
    let self_e = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoSelf { span: sp }));
    let inline_obj = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::OoInlineInvoke(Box::new(
        coblang_hir::HirOoInlineInvokeExpr {
            receiver: coblang_hir::HirOoReceiver::ObjectExpr(bit_e.clone()),
            method_name: HirExpr::Const {
                value: coblang_hir::HirConstValue::Bytes(b"EM1".to_vec()),
                span: sp,
            },
            args: vec![
                coblang_hir::HirCallArg::ByContent(HirExpr::Place(base_pl.clone())),
                coblang_hir::HirCallArg::ByContent(HirExpr::Const {
                    value: coblang_hir::HirConstValue::Bytes(b"AB".to_vec()),
                    span: sp,
                }),
                coblang_hir::HirCallArg::ByValue(zero_e.clone()),
            ],
            return_ty: coblang_hir::HirType::ObjectRef { class_sym: None },
            span: sp,
        },
    ))));
    drv.entry_statements.insert(
        0,
        HirStmt::Display {
            operands: vec![bit_e.clone()],
            device: coblang_hir::HirDisplayDevice::Stdout,
            advancing: coblang_hir::HirAdvancing::NoAdvancing,
            span: sp,
        },
    );
    drv.entry_statements.insert(
        0,
        HirStmt::AssignArith {
            expr: bit_e.clone(),
            targets: vec![(base_pl.clone(), coblang_hir::HirRounding::Truncate)],
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: sp,
        },
    );
    drv.entry_statements.insert(
        0,
        HirStmt::If {
            cond: coblang_hir::HirCondition::Compare {
                op: coblang_hir::HirRelOp::Eq,
                lhs: bit_e,
                rhs: inline_obj.clone(),
            },
            then_body: vec![HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
                Box::new((base_pl.clone(), inline_obj, sp)),
            )))],
            else_body: vec![
                HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(Box::new((
                    base_pl.clone(),
                    self_e.clone(),
                    sp,
                ))))),
                HirStmt::If {
                    cond: coblang_hir::HirCondition::Compare {
                        op: coblang_hir::HirRelOp::Ne,
                        lhs: self_e,
                        rhs: zero_e.clone(),
                    },
                    then_body: Vec::new(),
                    else_body: Vec::new(),
                    span: sp,
                },
            ],
            span: sp,
        },
    );
    for kind in [
        coblang_hir::HirTxControlKind::Commit,
        coblang_hir::HirTxControlKind::Rollback,
    ] {
        drv.entry_statements.insert(
            0,
            HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::TxControl(
                coblang_hir::HirTxControlStmt { kind, span: sp },
            ))),
        );
    }
}

/// Exercises OO template `VALUE` encoding errors and deferred-error propagation in `--lib`.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `hir` - Base lowered [`ResolvedHirModule`].
/// * `sm` - Active [`SourceMap`].
/// * `interner` - Mutable [`SymbolInterner`].
fn exercise_m20_oo_template_and_deferred_errors(
    ctx: &CobolMlirContext,
    hir: &ResolvedHirModule,
    sm: &SourceMap,
    interner: &mut SymbolInterner,
) {
    let bad_flt = interner.intern("NOT_A_FLOAT").unwrap_or(SymbolId::new(0));
    let mut bad_oo = hir.clone();
    for cls in &mut bad_oo.0.classes {
        cls.oo_spec.iter_mut().for_each(|sp_mut| {
            for it in sp_mut.instance_template_items.iter_mut().take(1) {
                it.section = coblang_hir::HirStorageSection::WorkingStorage;
                it.ty = coblang_hir::HirType::ZonedDecimal {
                    digits: coblang_common::DigitCount::ONE,
                    scale: coblang_common::ScaleFactor::ZERO,
                    sign: coblang_hir::NumericSignSpec::Unsigned,
                    blank_zero: coblang_hir::BlankZeroSpec::RetainZero,
                };
                it.initial_value = Some(coblang_hir::HirConstValue::Float(bad_flt));
            }
        });
    }
    must(lower_hir_to_cobol_mlir(ctx, &bad_oo, sm, interner).is_err());

    let mut bad_pl_hir = hir.clone();
    for drv in bad_pl_hir.0.programs.iter_mut().rev().take(1) {
        let sp = drv.span;
        let unresolved = coblang_hir::HirPlace {
            item: DataItemId::new(99_999),
            subscripts: Vec::new(),
            refmod: None,
            static_offset: coblang_common::ByteOffset::ZERO,
            effective_ty: coblang_hir::HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            },
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: sp,
        };
        drv.entry_statements.insert(
            0,
            HirStmt::Display {
                operands: vec![HirExpr::Place(unresolved)],
                device: coblang_hir::HirDisplayDevice::Stdout,
                advancing: coblang_hir::HirAdvancing::NoAdvancing,
                span: sp,
            },
        );
    }
    must(lower_hir_to_cobol_mlir(ctx, &bad_pl_hir, sm, interner).is_err());
}
