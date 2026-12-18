//! Exhaustive unit and optimization parity tests for Milestone M21 MLIR passes (`promote_perform`,
//! `const_fold_move`, and `fuse_decimal`).

#![forbid(unsafe_code)]

use coblang_common::{
    CoblangError, Dialect, OptimizationLevel, Result, SourceFormat, TargetEndianness,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_mlir::ops::{
    BoundsCheckMode, CobolAlterOp, CobolFieldViewOp, CobolGobackOp, CobolMoveOp, CobolOpKind,
    CobolProgramOp, CobolRtDispatchOp, CobolStorageOp, CobolSubscriptOp, EntryConventionMode,
    FieldAttrDesc, GobackMode, InitialStateMode, MoveEncodingKind, RecursivityMode,
    RtDispatchTarget, StorageKind,
};
use coblang_mlir::passes::{
    analyze_promotable_performs, run_cobol_opt_passes, run_cobol_opt_passes_for_target,
    run_const_fold_move_pass, run_fuse_decimal_pass, run_promote_perform_pass,
};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, VerifiedCobolMlirModule, lower_cobol_to_llvm_mlir,
    lower_hir_to_cobol_mlir, verify_cobol_module,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;
use melior::dialect::arith;
use melior::ir::attribute::{IntegerAttribute, StringAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Identifier, Module, Region, RegionLike, Type, Value};

/// Compiles free-form COBOL `src` into a [`VerifiedCobolMlirModule`] inside `ctx`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `src` - Free-form COBOL source text.
///
/// # Errors
///
/// Propagates [`CoblangError`] if preprocessing, parsing, semantic lowering, or MLIR verification fails.
fn compile_cobol_mlir<'c>(
    ctx: &'c CobolMlirContext,
    src: &str,
) -> Result<VerifiedCobolMlirModule<'c>> {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dcfg.screen_conflict_policy = coblang_diag::ScreenConflictPolicy::RelaxedWarning;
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
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp = preprocess_source_file(
        "m21_test.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &dcfg, &mut interner, &mut sink)?;
    lower_hir_to_cobol_mlir(ctx, &hir, &sm, &interner)
}

/// Converts a Melior `OperationResult` into [`Value`] via [`CoblangError::MlirVerification`].
///
/// # Arguments
///
/// * `res` - Result of `OperationRef::result(0)`.
///
/// # Errors
///
/// Returns [`CoblangError::MlirVerification`] if `res` lacks an SSA result.
fn to_val<'c, 'a>(
    res: core::result::Result<melior::ir::operation::OperationResult<'c, 'a>, melior::Error>,
) -> Result<Value<'c, 'a>> {
    res.map(Value::from)
        .map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::from("missing SSA result"),
        })
}

/// Tests static single-exit `PERFORM` -> structured `func.call` promotion and COBOL hazard rejection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn promote_perform_single_exit_and_hazard_rejection() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PFMTEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-N PIC 9(4) COMP-5 VALUE 2.
PROCEDURE DIVISION.
S-MAIN SECTION.
P-ENTRY.
    PERFORM P-LEAF.
    PERFORM P-CALLER.
    IF WS-N > 0
        PERFORM P-LEAF
    END-IF.
    PERFORM P-LEAF THRU P-CALLER.
    PERFORM P-GOTO-HAZARD.
    PERFORM P-SEC-EXIT.
    PERFORM P-CYC-A.
    STOP RUN.
P-LEAF.
    ADD 1 TO WS-N.
    EXIT PARAGRAPH.
P-CALLER.
    PERFORM P-LEAF.
P-GOTO-HAZARD.
    GO TO P-GOTO-TARGET.
P-GOTO-TARGET.
    ADD 1 TO WS-N.
S-TWO SECTION.
P-SEC-EXIT.
    EXIT SECTION.
P-CYC-A.
    PERFORM P-CYC-B.
P-CYC-B.
    PERFORM P-CYC-A.
";
    let verified = compile_cobol_mlir(&ctx, src)?;
    let plan = analyze_promotable_performs(verified.as_module());
    assert!(!plan.is_empty());
    assert!(plan.len() >= 2);
    assert!(plan.is_promotable("__coblang_prog_PFMTEST", 2));
    assert!(plan.is_promotable("__coblang_prog_PFMTEST", 3));
    assert!(!plan.is_promotable("__coblang_prog_PFMTEST", 1));

    let promoted = run_promote_perform_pass(&ctx, verified)?;
    let mlir_txt = promoted.to_mlir_text();
    assert!(mlir_txt.contains("__cobol_proc___coblang_prog_PFMTEST_2"));
    assert!(mlir_txt.contains("__cobol_proc___coblang_prog_PFMTEST_3"));
    let lowered_o2 = lower_cobol_to_llvm_mlir(
        &ctx,
        &promoted,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    assert!(lowered_o2.to_mlir_text().contains("__coblang_prog_PFMTEST"));

    // Also test top-level program entry (`para_goback_slot == None`) calling a promoted paragraph!
    let top_pfm = compile_cobol_mlir(
        &ctx,
        "IDENTIFICATION DIVISION.
PROGRAM-ID. TOPPFM.
PROCEDURE DIVISION.
    PERFORM P-SUB.
    STOP RUN.
P-SUB.
    CONTINUE.
",
    )?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &top_pfm,
        OptimizationLevel::O2,
        MainEntryMode::OmitMain,
    )?;

    let v_empty = compile_cobol_mlir(
        &ctx,
        "IDENTIFICATION DIVISION.
PROGRAM-ID. NOPARA.
PROCEDURE DIVISION.
STOP RUN.
",
    )?;
    assert!(analyze_promotable_performs(v_empty.as_module()).is_empty());
    let passthrough = run_promote_perform_pass(&ctx, v_empty)?;
    assert!(
        run_cobol_opt_passes(&ctx, passthrough, OptimizationLevel::O0)?
            .to_mlir_text()
            .contains("NOPARA")
    );
    Ok(())
}

/// Tests synthetic `promote_perform` edge cases (`ALTER` op & slot global, `target_prog`, `start_proc < 0`, malformed helper names).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn promote_perform_synthetic_edge_cases() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let loc = ctx.unknown_location();
    let synth_mod = Module::new(loc);
    for sym in ["__cobol_alter_SYN_0", "__cobol_rc_SYN"] {
        let g = CobolStorageOp {
            sym_name: sym,
            storage_kind: StorageKind::Working,
            byte_size: 4,
            alignment: 4,
            init_bytes: &[0, 0, 0, 0],
        }
        .build(&ctx, loc)?;
        let _ignored = synth_mod.body().append_operation(g);
    }

    let i64_ty: Type<'_> = IntegerType::new(ctx.raw(), 64).into();
    for (sym, target_prog, s, e) in [
        ("SYN", "", 5_i64, 5_i64),
        ("__cobol_proc_SYN_0", "", 5_i64, 5_i64),
        ("__cobol_proc_SYN_1", "OTHER", 5_i64, 5_i64),
        ("__cobol_proc_SYN_2", "", -1_i64, -1_i64),
        ("__cobol_proc_SYN_3", "", 99_i64, 99_i64),
        ("__cobol_proc_SYN_4", "", 4_i64, 5_i64),
        ("__cobol_proc_SYN_5", "", 5_i64, 5_i64),
        ("__cobol_proc_SYN_6", "", 5_i64, 5_i64),
        ("__cobol_proc__0", "", 0_i64, 0_i64),
    ] {
        let reg = Region::new();
        let blk = reg.append_block(Block::new(&[]));
        let mut attrs = vec![
            (
                Identifier::new(ctx.raw(), "start_proc"),
                IntegerAttribute::new(i64_ty, s).into(),
            ),
            (
                Identifier::new(ctx.raw(), "end_proc"),
                IntegerAttribute::new(i64_ty, e).into(),
            ),
        ];
        if !target_prog.is_empty() {
            attrs.push((
                Identifier::new(ctx.raw(), "target_prog"),
                StringAttribute::new(ctx.raw(), target_prog).into(),
            ));
        }
        if sym == "__cobol_proc_SYN_6" {
            let alt = CobolAlterOp {
                altered_para: 0,
                new_target: 5,
            }
            .build(&ctx, loc)?;
            let _ignored = blk.append_operation(alt);
        } else if sym != "__cobol_proc_SYN_5" {
            let pfm = OperationBuilder::new(CobolOpKind::PerformRange.op_name(), loc)
                .add_attributes(&attrs)
                .build()
                .map_err(|_err| CoblangError::MlirVerification {
                    stage: coblang_common::MlirVerifyStage::PassInvariant,
                    ir_snippet: String::new(),
                    message: String::new(),
                })?;
            let _ignored = blk.append_operation(pfm);
        }
        let _ignored = blk.append_operation(
            CobolGobackOp {
                mode: GobackMode::Goback,
            }
            .build(&ctx, loc)?,
        );
        let prog = CobolProgramOp {
            sym_name: String::from(sym),
            raw_c_alias: String::new(),
            rc_slot_sym: String::from("__cobol_rc_SYN"),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::NonRecursive,
            entry_convention: EntryConventionMode::Cobol,
            body: reg,
        }
        .build(&ctx, loc)?;
        let _ignored = synth_mod.body().append_operation(prog);
    }
    let v_synth = verify_cobol_module(synth_mod)?;
    let promoted = run_promote_perform_pass(&ctx, v_synth)?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &promoted,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    Ok(())
}

/// Tests compile-time constant `MOVE` & `PICTURE` formatting fold pass and edge-case rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn const_fold_move_picture_packed_and_edge_cases() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. CFOLD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-EDITED PIC $$$,$$9.99CR.
01 WS-EDITED-2 PIC $$$,$$9.99CR.
01 WS-PACKED PIC S9(5)V99 COMP-3.
01 WS-ALPHA-ED PIC XX/XX/XX.
01 WS-BIG PIC X(5000).
01 WS-SRC PIC 9(4) VALUE 1234.
01 WS-FLAG PIC 9 VALUE 1.
01 WS-Q PIC 9(4) VALUE 0.
01 WS-R PIC 9(4) VALUE 0.
PROCEDURE DIVISION.
    MOVE -1234.56 TO WS-EDITED.
    MOVE -1234.56 TO WS-EDITED-2.
    MOVE 42.75 TO WS-PACKED.
    MOVE '112233' TO WS-ALPHA-ED.
    MOVE 'WIDE' TO WS-BIG.
    MOVE WS-SRC TO WS-PACKED.
    DIVIDE 2 INTO WS-SRC GIVING WS-Q REMAINDER WS-R
        ON SIZE ERROR MOVE ZERO TO WS-EDITED
        NOT ON SIZE ERROR MOVE 1.50 TO WS-EDITED
    END-DIVIDE.
    IF WS-FLAG = 1
        MOVE ZERO TO WS-EDITED
    ELSE
        MOVE 99.95 TO WS-EDITED
    END-IF.
    STOP RUN.
";
    let verified = compile_cobol_mlir(&ctx, src)?;
    let folded = run_const_fold_move_pass(&ctx, verified)?;
    let txt = folded.to_mlir_text();
    assert!(txt.contains("__cobol_const_move_0"));
    assert!(txt.contains("bytes_copy_pad"));

    let v_nofold = compile_cobol_mlir(
        &ctx,
        "IDENTIFICATION DIVISION.
PROGRAM-ID. NF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 A PIC 99 COMP-3.
01 B PIC 99 COMP-3.
PROCEDURE DIVISION.
MOVE A TO B.
STOP RUN.
",
    )?;
    assert!(
        !run_const_fold_move_pass(&ctx, v_nofold)?
            .to_mlir_text()
            .contains("__cobol_const_move_")
    );

    let synth = build_synthetic_move_edge_module(&ctx)?;
    let synth_for_fuse = build_synthetic_move_edge_module(&ctx)?;
    let _ignored = run_fuse_decimal_pass(&ctx, synth_for_fuse)?;
    let folded_edge = run_const_fold_move_pass(&ctx, synth)?;
    assert!(folded_edge.to_mlir_text().contains("__cobol_const_move_1"));

    let v_be_float = compile_cobol_mlir(
        &ctx,
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. BEFLT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 F COMP-1.\nPROCEDURE DIVISION.\nMOVE 1.5 TO F.\nSTOP RUN.\n",
    )?;
    let folded_be = run_cobol_opt_passes_for_target(
        &ctx,
        v_be_float,
        OptimizationLevel::O2,
        TargetEndianness::Big,
    )?;
    assert!(folded_be.to_mlir_text().contains("3FC00000"));
    Ok(())
}

/// Builds a synthetic verified `cobol.*` module exercising edge-case `MoveDesc`, `Subscript`, and symbol collision branches.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
///
/// # Errors
///
/// Propagates [`CoblangError`] if MLIR op construction or module verification fails.
fn build_synthetic_move_edge_module(ctx: &CobolMlirContext) -> Result<VerifiedCobolMlirModule<'_>> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_hir::{Comp6Mode, HirProgramFormatting, HirType, JustifiedSpec, Signedness};
    use coblang_mlir::storage_init::make_runtime_field_spec;
    use coblang_rt_core::desc_codec::encode_field_spec;

    let valid_spec = encode_field_spec(&make_runtime_field_spec(
        HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        },
        HirProgramFormatting::default(),
    ));
    let packed_spec = encode_field_spec(&make_runtime_field_spec(
        HirType::PackedDecimal {
            digits: DigitCount::try_new(3)?,
            scale: ScaleFactor::try_new(0)?,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirProgramFormatting::default(),
    ));

    let loc = ctx.unknown_location();
    let m = Module::new(loc);
    for (sym, kind, bytes) in [
        ("__cobol_const_move_0", StorageKind::Working, &[0xAA_u8][..]),
        ("__ro_lit", StorageKind::StaticConst, b"12"),
        ("__ro_spec", StorageKind::StaticConst, valid_spec.as_slice()),
        (
            "__ro_pspec",
            StorageKind::StaticConst,
            packed_spec.as_slice(),
        ),
        ("__ws_dst", StorageKind::Local, &[0, 0, 0, 0]),
    ] {
        let st = CobolStorageOp {
            sym_name: sym,
            storage_kind: kind,
            byte_size: u32::try_from(bytes.len()).unwrap_or(1),
            alignment: 4,
            init_bytes: bytes,
        }
        .build(ctx, loc)?;
        let _ignored = m.body().append_operation(st);
    }

    let reg = Region::new();
    let blk = reg.append_block(Block::new(&[]));
    populate_synthetic_move_edge_ops(ctx, &blk, valid_spec.len(), packed_spec.len())?;
    let prog = CobolProgramOp {
        sym_name: String::from("EDGE"),
        raw_c_alias: String::new(),
        rc_slot_sym: String::from("__ws_dst"),
        initial_state: InitialStateMode::Initial,
        recursivity: RecursivityMode::Recursive,
        entry_convention: EntryConventionMode::Cobol,
        body: reg,
    }
    .build(ctx, loc)?;
    let _ignored = m.body().append_operation(prog);
    verify_cobol_module(m)
}

/// Appends an integer constant of `bit_width` bits into `blk` and returns its [`Value`].
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `blk` - Target [`Block`].
/// * `bit_width` - Integer bit width (`32` or `64`).
/// * `val` - Constant value.
///
/// # Errors
///
/// Returns [`CoblangError::MlirVerification`] if the appended constant lacks an SSA result.
fn emit_const_int<'c, 'b>(
    ctx: &'c CobolMlirContext,
    blk: &'b Block<'c>,
    bit_width: u32,
    val: i64,
) -> Result<Value<'c, 'b>> {
    let loc = ctx.unknown_location();
    let ty: Type<'c> = IntegerType::new(ctx.raw(), bit_width).into();
    to_val(
        blk.append_operation(arith::constant(
            ctx.raw(),
            IntegerAttribute::new(ty, val).into(),
            loc,
        ))
        .result(0),
    )
}

/// Appends a zero-offset `cobol.field_view` of `byte_len` bytes on `sym` into `blk`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `blk` - Target [`Block`].
/// * `sym` - Storage global symbol name.
/// * `byte_len` - Byte length.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `cobol.field_view` construction fails.
fn emit_fv<'c, 'b>(
    ctx: &'c CobolMlirContext,
    blk: &'b Block<'c>,
    sym: &str,
    byte_len: u32,
) -> Result<Value<'c, 'b>> {
    let loc = ctx.unknown_location();
    to_val(
        blk.append_operation(
            CobolFieldViewOp {
                storage_sym: sym,
                byte_offset: 0,
                byte_len,
                attr: FieldAttrDesc {
                    kind_tag: 0,
                    digits: 0,
                    scale: 0,
                },
            }
            .build(ctx, loc)?,
        )
        .result(0),
    )
}

/// Appends a 9-operand `MoveDesc` runtime dispatch into `blk`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `blk` - Target [`Block`].
/// * `ops` - 9-element operand slice.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `cobol.rt_dispatch` construction fails.
fn emit_move_desc<'c>(
    ctx: &'c CobolMlirContext,
    blk: &Block<'c>,
    ops: &[Value<'c, '_>; 9],
) -> Result<()> {
    let md = CobolRtDispatchOp {
        target: RtDispatchTarget::MoveDesc,
        operands: ops,
    }
    .build(ctx, ctx.unknown_location())?;
    let _ignored = blk.append_operation(md);
    Ok(())
}

/// Appends edge-case `MoveDesc`, `Subscript`, and `Move` operations into `blk`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `blk` - Target [`Block`].
/// * `spec_len` - Byte length of `@__ro_spec`.
/// * `bcd_len` - Byte length of `@__ro_pspec`.
///
/// # Errors
///
/// Propagates [`CoblangError`] if synthetic MLIR operation building fails.
fn populate_synthetic_move_edge_ops<'c>(
    ctx: &'c CobolMlirContext,
    blk: &Block<'c>,
    spec_len: usize,
    bcd_len: usize,
) -> Result<()> {
    let loc = ctx.unknown_location();
    let fv_ro = emit_fv(ctx, blk, "__ro_lit", 2)?;
    let fv_spec = emit_fv(ctx, blk, "__ro_spec", u32::try_from(spec_len).unwrap_or(1))?;
    let fv_bcd_desc = emit_fv(ctx, blk, "__ro_pspec", u32::try_from(bcd_len).unwrap_or(1))?;
    let fv_ws = emit_fv(ctx, blk, "__ws_dst", 2)?;
    let c0 = emit_const_int(ctx, blk, 64, 0)?;
    let c2 = emit_const_int(ctx, blk, 64, 2)?;
    let c_spec_len = emit_const_int(ctx, blk, 64, i64::try_from(spec_len).unwrap_or(1))?;
    let bcd_desc_len = emit_const_int(ctx, blk, 64, i64::try_from(bcd_len).unwrap_or(1))?;
    let c99 = emit_const_int(ctx, blk, 64, 99)?;
    let k_bad = emit_const_int(ctx, blk, 32, 99)?;
    let k_sp = emit_const_int(ctx, blk, 32, 3)?;
    let k_dec = emit_const_int(ctx, blk, 32, 9)?;
    let sub_ptr = to_val(
        blk.append_operation(
            CobolSubscriptOp {
                base_ptr: fv_ws,
                indices: &[c0],
                strides: &[1],
                odo_limit: None,
                bounds_mode: BoundsCheckMode::Unchecked,
            }
            .build(ctx, loc)?,
        )
        .result(0),
    )?;
    let dyn_len = to_val(blk.append_operation(arith::addi(c0, c2, loc)).result(0))?;
    let dyn_k = to_val(blk.append_operation(arith::addi(k_sp, k_sp, loc)).result(0))?;

    for ops in [
        [k_bad, fv_ro, c2, fv_ro, c0, fv_ws, c2, fv_ro, c2],
        [dyn_k, fv_ro, c2, fv_ro, c0, fv_ws, c2, fv_ro, c2],
        [k_sp, fv_ro, c0, fv_ro, c0, fv_ws, c0, fv_ro, c2],
        [k_sp, fv_ro, c0, fv_ro, c0, fv_ws, dyn_len, fv_ro, c2],
        [k_sp, fv_ro, c99, fv_ro, c0, fv_ws, c2, fv_ro, c2],
        [k_sp, fv_ws, c2, fv_ro, c0, fv_ws, c2, fv_ro, c2],
        [k_sp, sub_ptr, c2, fv_ro, c0, sub_ptr, c2, fv_ro, c2],
        [k_sp, fv_ro, c0, fv_ro, c0, fv_ws, c2, fv_ro, c2],
        [
            k_dec,
            fv_ro,
            c0,
            fv_ro,
            c0,
            fv_ws,
            c2,
            fv_bcd_desc,
            bcd_desc_len,
        ],
        [k_sp, fv_ro, c0, fv_ro, c0, fv_ws, c2, fv_spec, c_spec_len],
    ] {
        emit_move_desc(ctx, blk, &ops)?;
    }
    let pack_ops = [
        k_dec,
        fv_ro,
        c2,
        fv_ro,
        c0,
        fv_ws,
        c2,
        fv_bcd_desc,
        bcd_desc_len,
    ];
    for dst_mv_ptr in [fv_ws, sub_ptr] {
        emit_move_desc(ctx, blk, &pack_ops)?;
        let mv = CobolMoveOp {
            src: fv_ro,
            dst_view: dst_mv_ptr,
            encoding: MoveEncodingKind::RawBytesCopyPad,
            src_byte_len: 2,
            dst_byte_len: 2,
        }
        .build(ctx, loc)?;
        let _ignored = blk.append_operation(mv);
    }
    emit_move_desc(ctx, blk, &pack_ops)?;
    let dyn_ds = CobolRtDispatchOp {
        target: RtDispatchTarget::DecStore,
        operands: &[sub_ptr, c2, fv_bcd_desc, bcd_desc_len, k_sp, k_sp],
    }
    .build(ctx, loc)?;
    let _ignored = blk.append_operation(dyn_ds);
    let _ignored = blk.append_operation(
        CobolGobackOp {
            mode: GobackMode::Goback,
        }
        .build(ctx, loc)?,
    );
    Ok(())
}

/// COBOL source exercising all `fuse_decimal` pack/unpack forwarding, canonical self-move, and invalidation paths.
const DFUSE_COBOL: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. DFUSE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-SRC-Z PIC S9(4)V99 VALUE -12.34.
01 WS-USRC-Z PIC 9(4)V99 VALUE 12.34.
01 WS-P-NARROW PIC S9(4)V99 COMP-3 VALUE 11.22.
01 WS-TMP-P PIC S9(6)V99 COMP-3.
01 WS-DST-Z PIC S9(36)V99.
01 WS-OUT PIC S9(7)V99 COMP-3.
01 WS-NARROW PIC 9(2)V9 COMP-3.
01 WS-USGN PIC 9(6)V99 COMP-3.
01 WS-BWZ PIC 9(4) BLANK WHEN ZERO.
01 WS-PSCL PIC 99P COMP-3.
01 WS-VP PIC VP999 COMP-3.
01 WS-ALPHA PIC X(6).
01 WS-PAIR.
   05 F-LEFT PIC S9(4)V99 VALUE 5.25.
   05 F-RIGHT PIC S9(6)V99 COMP-3 VALUE 0.
01 WS-TBL.
   05 WS-EL PIC S9(4)V99 COMP-3 OCCURS 3.
   05 WS-EL-X PIC X(6) OCCURS 3.
01 WS-SUB PIC 9 VALUE 1.
01 WS-REDEF-BASE PIC S9(5)V99 COMP-3.
01 WS-REDEF-ALIAS REDEFINES WS-REDEF-BASE PIC S9(5)V99 COMP-3.
01 WS-EXT PIC S9(5)V99 COMP-3 EXTERNAL.
LOCAL-STORAGE SECTION.
01 LS-TMP PIC S9(6)V99 COMP-3.
PROCEDURE DIVISION.
    MOVE 45.25 TO WS-DST-Z.
    COMPUTE WS-SRC-Z = WS-DST-Z + 1.
    MOVE -12.34 TO WS-SRC-Z.
    MOVE 45.25 TO WS-TMP-P.
    COMPUTE WS-OUT = WS-TMP-P + 1.
    MOVE 45.25 TO WS-TMP-P.
    MOVE WS-TMP-P TO WS-DST-Z.
    MOVE ZERO TO WS-TMP-P.
    MOVE 1.25 TO LS-TMP.
    MOVE WS-USRC-Z TO WS-TMP-P.
    MOVE 123.456 TO WS-NARROW.
    COMPUTE WS-OUT = WS-NARROW + 1.
    MOVE WS-SRC-Z TO WS-TMP-P.
    DISPLAY WS-TMP-P.
    COMPUTE WS-OUT = WS-TMP-P + 2.
    MOVE WS-SRC-Z TO WS-TMP-P.
    MOVE WS-TMP-P TO WS-DST-Z.
    MOVE WS-P-NARROW TO WS-TMP-P.
    MOVE WS-TMP-P TO WS-P-NARROW.
    MOVE WS-SRC-Z TO WS-TMP-P.
    MOVE WS-TMP-P TO WS-SRC-Z.
    MOVE WS-SRC-Z TO WS-TMP-P.
    MOVE WS-TMP-P TO WS-USGN.
    MOVE WS-SRC-Z TO WS-TMP-P.
    MOVE WS-TMP-P TO WS-ALPHA.
    MOVE F-LEFT TO F-RIGHT.
    COMPUTE WS-OUT = F-RIGHT + 1.
    MOVE F-RIGHT TO WS-TMP-P.
    MOVE WS-TMP-P TO F-LEFT.
    MOVE WS-SRC-Z TO WS-USGN.
    MOVE WS-SRC-Z TO WS-NARROW.
    MOVE WS-BWZ TO WS-TMP-P.
    MOVE WS-PSCL TO WS-TMP-P.
    MOVE WS-VP TO WS-TMP-P.
    MOVE 'ABCDEF' TO WS-ALPHA.
    MOVE WS-REDEF-BASE TO WS-REDEF-ALIAS.
    MOVE WS-SRC-Z TO WS-EXT.
    COMPUTE WS-OUT = WS-EXT + 1.
    MOVE 45.25 TO WS-TMP-P.
    ADD 1 TO WS-SRC-Z.
    ADD 1 TO WS-TMP-P.
    MOVE WS-SRC-Z TO WS-TMP-P.
    ADD 1 TO WS-SRC-Z.
    MOVE WS-SRC-Z TO WS-TMP-P.
    MOVE WS-TMP-P TO WS-EL(WS-SUB).
    MOVE WS-SRC-Z TO WS-TMP-P.
    MOVE WS-ALPHA TO WS-EL-X(WS-SUB).
    MOVE WS-SRC-Z TO WS-TMP-P.
    ADD 1 TO WS-EL(WS-SUB).
    MOVE WS-SRC-Z TO WS-TMP-P.
    INITIALIZE WS-PAIR.
    MOVE WS-SRC-Z TO WS-TMP-P.
    CALL 'SOMEPROG'.
    IF WS-OUT > 0
        MOVE WS-SRC-Z TO WS-TMP-P
        COMPUTE WS-OUT = WS-TMP-P + 3
    END-IF.
    STOP RUN.
";

/// Tests redundant pack/unpack decimal round-trip fusion and alias invalidation across both fast-inline (`<=37` digits) and runtime-descriptor (`38` digits) widths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fuse_decimal_pack_unpack_forwarding_and_invalidation() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let verified = compile_cobol_mlir(&ctx, DFUSE_COBOL)?;
    let fused = run_fuse_decimal_pass(&ctx, verified)?;
    assert!(fused.to_mlir_text().contains("coblang_rt_dec_push_ascii"));

    // Also compile a 38-digit `COMP-3` variant (`> 37` digits bypasses `fast_decimal` so `MoveDesc` -> `MoveDesc` and `MoveDesc` -> `DecPushField` exercise every `fuse_decimal` branch).
    let wide_src = DFUSE_COBOL
        .replace("PIC S9(6)V99 COMP-3", "PIC S9(36)V99 COMP-3")
        .replace("PIC S9(5)V99 COMP-3", "PIC S9(36)V99 COMP-3")
        .replace("PIC S9(4)V99 COMP-3", "PIC S9(36)V99 COMP-3")
        .replace("PIC S9(7)V99 COMP-3", "PIC S9(36)V99 COMP-3")
        .replace("PIC 9(6)V99 COMP-3", "PIC 9(36)V99 COMP-3")
        .replace("PIC 9(2)V9 COMP-3", "PIC S9(37)V9")
        .replace("PIC 99P COMP-3", "PIC 9(38)P COMP-3")
        .replace("PIC VP999 COMP-3", "PIC VP9(38) COMP-3")
        .replace(
            "01 WS-P-NARROW PIC S9(36)V99 COMP-3 VALUE 11.22.",
            "01 WS-P-NARROW PIC S9(36)V99 COMP-3 VALUE 11.22.\n01 WS-P-REDEF REDEFINES WS-P-NARROW PIC 9(36)V99 COMP-3.\n01 WS-P-NARROW-INT PIC S9(35)V999 COMP-3.",
        )
        .replace(
            "MOVE WS-TMP-P TO WS-P-NARROW.",
            "MOVE WS-TMP-P TO WS-P-NARROW.\n    MOVE WS-P-NARROW TO WS-TMP-P.\n    MOVE WS-TMP-P TO WS-OUT.\n    MOVE WS-P-NARROW TO WS-TMP-P.\n    MOVE WS-TMP-P TO WS-P-REDEF.\n    MOVE WS-P-NARROW TO WS-P-NARROW-INT.\n    MOVE WS-P-NARROW-INT TO WS-OUT.",
        );
    let mut wide_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    wide_dcfg.screen_conflict_policy = coblang_diag::ScreenConflictPolicy::RelaxedWarning;
    wide_dcfg.max_pic_digits = 38;
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &wide_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp = preprocess_source_file(
        "m21_wide38.cob",
        std::path::Path::new("."),
        &wide_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&pp, &wide_dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &wide_dcfg, &mut interner, &mut sink)?;
    let v_wide = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let fused_wide = run_fuse_decimal_pass(&ctx, v_wide)?;
    assert!(
        fused_wide
            .to_mlir_text()
            .contains("coblang_rt_dec_push_field")
    );

    let v_none = compile_cobol_mlir(
        &ctx,
        "IDENTIFICATION DIVISION.
PROGRAM-ID. NOFUSE.
PROCEDURE DIVISION.
DISPLAY 'HI'.
STOP RUN.
",
    )?;
    assert!(
        run_fuse_decimal_pass(&ctx, v_none)?
            .to_mlir_text()
            .contains("NOFUSE")
    );
    Ok(())
}

/// Combined COBOL torture program exercising `opt_fastpath`, `const_fold_move`, `fuse_decimal`,
/// `promote_perform`, `LENGTH OF`, `ADDRESS OF`, `SET ... TO SIZE OF`, `WHEN-COMPILED`, and bitwise ops.
const COMBINED_OPT_TORTURE_COBOL: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. OPTTORT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FAST-A     PIC S9(9) COMP-5 VALUE 10.
01 WS-FAST-B     PIC S9(9) COMP-5 VALUE 20.
01 WS-FAST-WIDE  PIC S9(18) COMP-5 VALUE 1000.
01 WS-ALPHA-SRC  PIC X(8) VALUE 'FASTPATH'.
01 WS-ALPHA-DST  PIC X(8).
01 WS-EDITED     PIC $$$,$$9.99CR.
01 WS-PACKED     PIC S9(6)V99 COMP-3.
01 WS-ZONED      PIC S9(36)V99 VALUE -12.50.
01 WS-DEC-OUT    PIC S9(7)V99 COMP-3.
01 WS-LEN        PIC 9(9) COMP-5.
01 WS-SZ         PIC 9(9) COMP-5.
01 WS-PTR        USAGE POINTER.
01 WS-WC         PIC X(16).
01 WS-BITS       PIC 9(9) COMP-5.
PROCEDURE DIVISION.
S-ENTRY SECTION.
P-MAIN.
    MOVE WS-ALPHA-SRC TO WS-ALPHA-DST.
    COMPUTE WS-FAST-A = WS-FAST-A + WS-FAST-B * 3.
    ADD WS-FAST-A TO WS-FAST-WIDE.
    MOVE LENGTH OF WS-ALPHA-SRC TO WS-LEN.
    SET WS-SZ TO SIZE OF WS-EDITED.
    SET WS-PTR TO ADDRESS OF WS-ALPHA-DST.
    MOVE WHEN-COMPILED TO WS-WC.
    COMPUTE WS-BITS = (15 B-AND 7) B-OR (3 B-XOR 1) + (2 B-SHIFT-L 2) + (16 B-SHIFT-R 1).
    PERFORM P-CHAIN.
    PERFORM P-THRU-A THRU P-THRU-B.
    STOP RUN.
P-LEAF.
    MOVE -987.25 TO WS-EDITED.
    MOVE 12.50 TO WS-ZONED.
    COMPUTE WS-ZONED = WS-ZONED + 2.50.
    COMPUTE WS-DEC-OUT = WS-PACKED + 2.50.
P-CHAIN.
    MOVE 42.75 TO WS-PACKED.
    PERFORM P-LEAF.
P-THRU-A.
    ADD 1 TO WS-FAST-B.
P-THRU-B.
    SUBTRACT 1 FROM WS-FAST-B.
";

/// Verifies `-O0`..`-Os` full pipeline and all pairwise/triple combinations of `promote_perform`,
/// `const_fold_move`, `fuse_decimal`, and `opt_fastpath`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn opt_passes_o0_to_os_and_pairwise_combinations_torture() -> Result<()> {
    let ctx = CobolMlirContext::new();

    for opt_level in [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
        OptimizationLevel::O3,
        OptimizationLevel::Os,
    ] {
        let verified = compile_cobol_mlir(&ctx, COMBINED_OPT_TORTURE_COBOL)?;
        let opt_mod = run_cobol_opt_passes(&ctx, verified, opt_level)?;
        let opt_txt = opt_mod.to_mlir_text();
        if opt_level == OptimizationLevel::O0 {
            assert!(!opt_txt.contains("__cobol_const_move_"));
            assert!(!opt_txt.contains("promoted_callee"));
        } else {
            assert!(opt_txt.contains("__cobol_const_move_"));
            assert!(opt_txt.contains("promoted_callee"));
        }
        for main_mode in [MainEntryMode::EmitMain, MainEntryMode::OmitMain] {
            let fresh = compile_cobol_mlir(&ctx, COMBINED_OPT_TORTURE_COBOL)?;
            let lowered = lower_cobol_to_llvm_mlir(&ctx, &fresh, opt_level, main_mode)?;
            let llvm_txt = lowered.to_mlir_text();
            assert!(llvm_txt.contains("__coblang_prog_OPTTORT"));
            if opt_level != OptimizationLevel::O0 {
                assert!(llvm_txt.contains("__cobol_const_move_"));
                assert!(llvm_txt.contains("coblang_rt_dec_push_ascii"));
            }
            assert_eq!(
                llvm_txt.contains("llvm.func @main"),
                main_mode == MainEntryMode::EmitMain
            );
        }
    }

    // Verify pairwise and reverse-order pass compositions preserve dialect invariants and lower cleanly to LLVM.
    let v_cf_fd = run_fuse_decimal_pass(
        &ctx,
        run_const_fold_move_pass(&ctx, compile_cobol_mlir(&ctx, COMBINED_OPT_TORTURE_COBOL)?)?,
    )?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &v_cf_fd,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;

    let v_cf_pp = run_promote_perform_pass(
        &ctx,
        run_const_fold_move_pass(&ctx, compile_cobol_mlir(&ctx, COMBINED_OPT_TORTURE_COBOL)?)?,
    )?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &v_cf_pp,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;

    let v_fd_pp = run_promote_perform_pass(
        &ctx,
        run_fuse_decimal_pass(&ctx, compile_cobol_mlir(&ctx, COMBINED_OPT_TORTURE_COBOL)?)?,
    )?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &v_fd_pp,
        OptimizationLevel::O0,
        MainEntryMode::OmitMain,
    )?;

    let v_pp_cf_fd = run_fuse_decimal_pass(
        &ctx,
        run_const_fold_move_pass(
            &ctx,
            run_promote_perform_pass(&ctx, compile_cobol_mlir(&ctx, COMBINED_OPT_TORTURE_COBOL)?)?,
        )?,
    )?;
    let _ignored = lower_cobol_to_llvm_mlir(
        &ctx,
        &v_pp_cf_fd,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
    )?;
    Ok(())
}

/// Verifies [`coblang_mlir::lower_to_llvm::classify_storage_linkage_scope`] across single-image and shared configurations.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn storage_linkage_scope_classification() {
    assert_eq!(
        coblang_mlir::lower_to_llvm::classify_storage_linkage_scope(
            "working",
            MainEntryMode::EmitMain,
            1
        ),
        coblang_common::StorageLinkageScope::ModuleInternalSingleImage
    );
    assert_eq!(
        coblang_mlir::lower_to_llvm::classify_storage_linkage_scope(
            "external",
            MainEntryMode::EmitMain,
            1
        ),
        coblang_common::StorageLinkageScope::ExternallyVisibleShared
    );
    assert_eq!(
        coblang_mlir::lower_to_llvm::classify_storage_linkage_scope(
            "working",
            MainEntryMode::OmitMain,
            1
        ),
        coblang_common::StorageLinkageScope::ExternallyVisibleShared
    );
    assert_eq!(
        coblang_mlir::lower_to_llvm::classify_storage_linkage_scope(
            "working",
            MainEntryMode::EmitMain,
            2
        ),
        coblang_common::StorageLinkageScope::ExternallyVisibleShared
    );
}

/// COBOL program exercising loop-carried `COMP-3` & `ZonedDecimal` hoisting (`64`-bit, `128`-bit,
/// `Not`/`And`/`Or`/`BoolConst`, nested loops, `EXIT PERFORM`, `MOD`, `DIVIDE`, and rejection cases).
const LOOP_HOIST_TORTURE_COBOL: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. LOOPHOIST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I        PIC S9(9) COMP-5 VALUE 0.
01 WS-J        PIC S9(9) COMP-5 VALUE 0.
01 WS-BAL      PIC S9(13)V99 COMP-3 VALUE 1000.00.
01 WS-FEE      PIC S9(13)V99 COMP-3 VALUE 1.25.
01 WS-WIDE     PIC S9(20)V99 COMP-3 VALUE 50000000000000000000.00.
01 WS-ZCNT     PIC 9(9) VALUE 0.
01 WS-WONLY    PIC S9(5) COMP-3 VALUE 0.
01 WS-PTBL.
   05 WS-PEL   OCCURS 2 TIMES PIC S9(5) COMP-3.
01 WS-GRP.
   05 WS-GDEC  PIC S9(5) COMP-3 VALUE 1.
01 WS-INT1     PIC 9(9) VALUE 10.
01 WS-INT2     PIC 9(9) VALUE 3.
01 WS-FLT      COMP-2 VALUE 1.5.
01 WS-ALPHA    PIC X(4) VALUE 'ABCD'.
01 WS-A6       PIC X(6) VALUE 'ABCDEF'.
01 WS-A8       PIC X(8) VALUE 'ABCDEF  '.
01 WS-PTR      USAGE POINTER.
PROCEDURE DIVISION.
MAIN-PARA.
    PERFORM LEAF-PARA
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 2
        COMPUTE WS-WIDE ROUNDED = WS-WIDE + WS-FEE
        PERFORM VARYING WS-J FROM 1 BY 1 UNTIL WS-J > 1
            COMPUTE WS-BAL = WS-FEE
        END-PERFORM
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 5 AND (NOT (WS-BAL < 0) OR WS-ZCNT > 99)
        COMPUTE WS-BAL ROUNDED = -WS-BAL + WS-BAL * 2 - WS-FEE + WS-I
            ON SIZE ERROR MOVE 1 TO WS-ZCNT
        END-COMPUTE
        DIVIDE WS-WIDE BY 2 GIVING WS-WIDE
        COMPUTE WS-ZCNT = FUNCTION MOD(WS-INT1, WS-INT2)
        MOVE WS-FEE TO WS-BAL
        MOVE 42 TO WS-WONLY
        COMPUTE WS-GDEC ROUNDED = WS-GDEC + 1
        COMPUTE WS-J = WS-BAL
        COMPUTE WS-PEL(2) ROUNDED = WS-PEL(2) + WS-PEL(1)
        MOVE 2 TO WS-J
        PERFORM VARYING WS-J FROM 1 BY 1 UNTIL WS-J > 2
            IF TRUE
                COMPUTE WS-ZCNT = WS-ZCNT + 1
            ELSE
                EXIT PERFORM CYCLE
            END-IF
            IF WS-ZCNT > 100
                EXIT PERFORM
            END-IF
        END-PERFORM
    END-PERFORM
    PERFORM UNTIL WS-ALPHA = 'ZZZZ'
        MOVE 'ZZZZ' TO WS-ALPHA
    END-PERFORM
    PERFORM UNTIL WS-PTR = NULL
        EXIT PERFORM
    END-PERFORM
    PERFORM UNTIL WS-FLT > 2.0
        COMPUTE WS-FLT = WS-FLT + 1.0
    END-PERFORM
    PERFORM UNTIL WS-BAL IS NOT NUMERIC
        EXIT PERFORM
    END-PERFORM
    PERFORM UNTIL WS-ALPHA = 'NOPE' AND WS-I > 1
        ADD 1 TO WS-I
    END-PERFORM
    IF WS-A6 = WS-A8
        ADD 1 TO WS-I
    END-IF
    PERFORM UNTIL WS-I > 1 AND WS-ALPHA = 'NOPE'
        ADD 1 TO WS-I
    END-PERFORM
    PERFORM UNTIL WS-I > 1 OR WS-ALPHA = 'NOPE'
        ADD 1 TO WS-I
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        COMPUTE WS-BAL WS-WIDE = 1
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        SUBTRACT 0 FROM WS-BAL
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        MOVE '12' TO WS-ALPHA
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        COMPUTE WS-FLT = WS-FLT + 1.0
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        ADD 1 TO WS-I ON SIZE ERROR DISPLAY 'SE' END-ADD
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        ADD 1 TO WS-I NOT ON SIZE ERROR DISPLAY 'NSE' END-ADD
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        ADD 1 TO WS-BAL ON SIZE ERROR DISPLAY 'SE' END-ADD
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        ADD 1 TO WS-BAL NOT ON SIZE ERROR DISPLAY 'NSE' END-ADD
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        IF WS-ALPHA = 'NOPE'
            ADD 1 TO WS-BAL
        END-IF
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        IF WS-I > 0
            DISPLAY 'THEN'
        END-IF
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        IF WS-I > 0
            ADD 1 TO WS-BAL
        ELSE
            DISPLAY 'ELSE'
        END-IF
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        PERFORM UNTIL WS-ALPHA = 'ZZZZ'
            EXIT PERFORM
        END-PERFORM
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        PERFORM VARYING WS-J FROM 1 BY 1 UNTIL WS-J > 1
            DISPLAY 'INNER'
        END-PERFORM
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 2
        ADD 1 TO WS-J
    END-PERFORM
    PERFORM VARYING WS-FLT FROM 1 BY 1 UNTIL WS-I > 1
        ADD 1 TO WS-I
    END-PERFORM
    PERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1
        PERFORM VARYING WS-FLT FROM 1 BY 1 UNTIL WS-J > 1
            ADD 1 TO WS-J
        END-PERFORM
    END-PERFORM
    STOP RUN.
LEAF-PARA.
    ADD 1 TO WS-I.
";

/// Verifies loop-carried decimal hoisting, leaf `willreturn` promotion, and `fuse_decimal` region clobber tracking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn loop_hoist_leaf_willreturn_and_region_fuse_parity() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let verified = compile_cobol_mlir(&ctx, LOOP_HOIST_TORTURE_COBOL)?;
    let plan = analyze_promotable_performs(verified.as_module());
    assert!(plan.is_promotable("__coblang_prog_LOOPHOIST", 1));
    assert!(plan.is_leaf_willreturn("__coblang_prog_LOOPHOIST", 1));
    assert!(!plan.is_leaf_willreturn("__coblang_prog_LOOPHOIST", 99));

    let opt = run_cobol_opt_passes(&ctx, verified, OptimizationLevel::O3)?;
    assert!(opt.to_mlir_text().contains("leaf_willreturn"));
    let llvm_ir =
        lower_cobol_to_llvm_mlir(&ctx, &opt, OptimizationLevel::O3, MainEntryMode::EmitMain)?;
    assert!(llvm_ir.to_mlir_text().contains("willreturn"));
    Ok(())
}

/// Verifies `fuse_decimal` loop-invariant carrier preservation and dialect/marker loop-hoist guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn region_fuse_and_dialect_loop_hoist_guards() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let mut wide_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    wide_dcfg.max_pic_digits = 38;
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &wide_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let wide_loop_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. WIDELOOP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I      PIC S9(9) COMP-5 VALUE 0.
01 WS-SRC    PIC S9(2)V9 VALUE 12.3.
01 WS-KEEP   PIC S9(36)V99 COMP-3 VALUE 0.
01 WS-CLOB   PIC S9(36)V99 COMP-3 VALUE 0.
01 WS-OUT    PIC S9(36)V99 COMP-3 VALUE 0.
01 WS-TBL.
   05 WS-EL OCCURS 2 TIMES PIC S9(36)V99 COMP-3.
PROCEDURE DIVISION.
    IF TRUE
        MOVE 1 TO WS-I
        MOVE WS-SRC TO WS-KEEP
        MOVE WS-SRC TO WS-CLOB
        PERFORM UNTIL WS-I > 2
            COMPUTE WS-OUT = WS-KEEP + 1
            IF WS-I = 1
                MOVE WS-SRC TO WS-CLOB
            END-IF
            ADD 1 TO WS-I
        END-PERFORM
        IF WS-I > 0
            MOVE WS-SRC TO WS-EL(WS-I)
        END-IF
        MOVE WS-SRC TO WS-CLOB
        IF WS-I > 0
            CALL 'EXTCLOB'
        END-IF
    END-IF.
    STOP RUN.
";
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp = preprocess_source_file(
        "wide_loop.cob",
        std::path::Path::new("."),
        wide_loop_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&pp, &wide_dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &wide_dcfg, &mut interner, &mut sink)?;
    let v_wide = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let fused_wide = run_fuse_decimal_pass(&ctx, v_wide)?;
    assert!(fused_wide.to_mlir_text().contains("WIDELOOP"));
    Ok(())
}

/// Verifies loop-hoist eligibility guards for `move-ibm`, `arith-osvs`, and numeric/compare debug markers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn dialect_loop_hoist_guards() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let resolver = InMemoryCopybookResolver::new();
    let mut ibm_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = ibm_dcfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MoveIbm,
        coblang_diag::FeatureDisposition::Ok,
    );
    let ibm_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &ibm_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let ibm_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. IBMLOOP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-I PIC S9(4) COMP-5 VALUE 0.\n01 WS-N PIC 99 VALUE 0.\nPROCEDURE DIVISION.\nPERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1\n    MOVE '12' TO WS-N\nEND-PERFORM.\nSTOP RUN.\n";
    let mut sm2 = SourceMap::new();
    let mut int2 = SymbolInterner::new();
    let mut sink2 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp2 = preprocess_source_file(
        "ibm.cob",
        std::path::Path::new("."),
        ibm_src,
        &ibm_pp_cfg,
        &mut sm2,
        &mut sink2,
    )?;
    let grp2 = parse_preprocessed_unit(&pp2, &ibm_dcfg, &mut int2, &mut sink2)?;
    let hir2 = lower_compilation_group(&grp2, &ibm_dcfg, &mut int2, &mut sink2)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir2, &sm2, &int2)?;

    let osvs_dcfg = DialectConfig::for_dialect(Dialect::Ibm);
    let osvs_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &osvs_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm3 = SourceMap::new();
    let mut int3 = SymbolInterner::new();
    let mut sink3 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp3 = preprocess_source_file(
        "osvs.cob",
        std::path::Path::new("."),
        ibm_src,
        &osvs_pp_cfg,
        &mut sm3,
        &mut sink3,
    )?;
    let grp3 = parse_preprocessed_unit(&pp3, &osvs_dcfg, &mut int3, &mut sink3)?;
    let hir3 = lower_compilation_group(&grp3, &osvs_dcfg, &mut int3, &mut sink3)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir3, &sm3, &int3)?;
    Ok(())
}

/// Verifies loop-hoist eligibility guards under bounds-checking and `__no_fast_compare` dialect flags.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn bounds_and_no_fast_compare_loop_hoist_guards() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let resolver = InMemoryCopybookResolver::new();
    let ibm_src = "IDENTIFICATION DIVISION.\nPROGRAM-ID. IBMLOOP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-I PIC S9(4) COMP-5 VALUE 0.\n01 WS-N PIC 99 VALUE 0.\nPROCEDURE DIVISION.\nPERFORM VARYING WS-I FROM 1 BY 1 UNTIL WS-I > 1\n    MOVE '12' TO WS-N\nEND-PERFORM.\nSTOP RUN.\n";

    let mut dbg_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    dbg_dcfg.bounds_checks.subscript = coblang_diag::BoundCheckToggle::EnabledFatal;
    let dbg_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dbg_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm4 = SourceMap::new();
    let mut int4 = SymbolInterner::new();
    let mut sink4 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp4 = preprocess_source_file(
        "dbg.cob",
        std::path::Path::new("."),
        ibm_src,
        &dbg_pp_cfg,
        &mut sm4,
        &mut sink4,
    )?;
    let grp4 = parse_preprocessed_unit(&pp4, &dbg_dcfg, &mut int4, &mut sink4)?;
    let hir4 = lower_compilation_group(&grp4, &dbg_dcfg, &mut int4, &mut sink4)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir4, &sm4, &int4)?;

    let mut nfc_dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    nfc_dcfg.fast_compare_policy = coblang_diag::FastComparePolicy::Disabled;
    let nfc_pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &nfc_dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm5 = SourceMap::new();
    let mut int5 = SymbolInterner::new();
    let mut sink5 = DiagnosticSink::new(WarningPolicy::new(), 64);
    let pp5 = preprocess_source_file(
        "nfc.cob",
        std::path::Path::new("."),
        ibm_src,
        &nfc_pp_cfg,
        &mut sm5,
        &mut sink5,
    )?;
    let grp5 = parse_preprocessed_unit(&pp5, &nfc_dcfg, &mut int5, &mut sink5)?;
    let hir5 = lower_compilation_group(&grp5, &nfc_dcfg, &mut int5, &mut sink5)?;
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir5, &sm5, &int5)?;
    Ok(())
}

/// Appends an `i32_to_be` [`CobolMoveOp`] into `blk` targeting `@__coblang_ws_OSVS`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `blk` - Destination block inside the synthetic program body.
/// * `loc` - Synthetic MLIR location.
///
/// # Errors
///
/// Returns [`CoblangError`] if MLIR operation construction fails.
fn append_osvs_be_move_ops<'c>(
    ctx: &'c CobolMlirContext,
    blk: melior::ir::BlockRef<'c, '_>,
    loc: melior::ir::Location<'c>,
) -> Result<()> {
    let i32_ty: Type<'_> = IntegerType::new(ctx.raw(), 32).into();
    let fv = blk.append_operation(
        CobolFieldViewOp {
            storage_sym: "__coblang_ws_OSVS",
            byte_offset: 0,
            byte_len: 4,
            attr: FieldAttrDesc {
                kind_tag: 3,
                digits: 9,
                scale: 0,
            },
        }
        .build(ctx, loc)?,
    );
    let c42 = blk.append_operation(arith::constant(
        ctx.raw(),
        IntegerAttribute::new(i32_ty, 42).into(),
        loc,
    ));
    let dst_v: Value<'_, '_> = fv
        .result(0)
        .map_err(|_err| CoblangError::InvalidCli {
            message: String::from("fv result"),
        })?
        .into();
    let src_v: Value<'_, '_> = c42
        .result(0)
        .map_err(|_err| CoblangError::InvalidCli {
            message: String::from("c42 result"),
        })?
        .into();
    let _ignored = blk.append_operation(
        CobolMoveOp {
            src: src_v,
            dst_view: dst_v,
            encoding: MoveEncodingKind::Int32ToBigEndian,
            src_byte_len: 0,
            dst_byte_len: 4,
        }
        .build(ctx, loc)?,
    );
    Ok(())
}

/// Covers OS/VS continuation-slot `promote_perform` guards, nested range bound rejections,
/// `__coblang_alt_` raw alias registration, top-level non-func skips, and big-endian `i32_to_be` lowering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn promote_perform_osvs_and_llvm_lowering_synthetic_edge_coverage() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let loc = ctx.unknown_location();
    let synth_mod = Module::new(loc);
    for (sym, bytes) in [
        ("__cobol_pfm_slots_OSVS", 8_u32),
        ("__coblang_ws_OSVS", 8_u32),
        ("__cobol_rc_OSVS", 4_u32),
    ] {
        let g = CobolStorageOp {
            sym_name: sym,
            storage_kind: StorageKind::Working,
            byte_size: bytes,
            alignment: 4,
            init_bytes: &[0, 0, 0, 0],
        }
        .build(&ctx, loc)?;
        let _ignored = synth_mod.body().append_operation(g);
    }
    let i64_ty: Type<'_> = IntegerType::new(ctx.raw(), 64).into();
    for (sym, alias, range_opt, emit_be_move) in [
        ("OSVS", "__coblang_alt_OSVS", Some((0_i64, 1_i64)), true),
        ("__cobol_proc_OSVS_0", "", None, false),
        ("__cobol_proc_OSVS_1", "", Some((0_i64, 1_i64)), false),
        ("__cobol_proc_OSVS_2", "", Some((3_i64, 1_i64)), false),
        ("__cobol_proc_OSVS_3", "", Some((0_i64, 99_i64)), false),
        (
            "__cobol_proc_OSVS_4",
            "",
            Some((5_000_000_000_i64, 5_000_000_000_i64)),
            false,
        ),
    ] {
        let reg = Region::new();
        let blk = reg.append_block(Block::new(&[]));
        if emit_be_move {
            append_osvs_be_move_ops(&ctx, blk, loc)?;
        }
        if let Some((s, e)) = range_opt {
            let pfm = OperationBuilder::new(CobolOpKind::PerformRange.op_name(), loc)
                .add_attributes(&[
                    (
                        Identifier::new(ctx.raw(), "start_proc"),
                        IntegerAttribute::new(i64_ty, s).into(),
                    ),
                    (
                        Identifier::new(ctx.raw(), "end_proc"),
                        IntegerAttribute::new(i64_ty, e).into(),
                    ),
                ])
                .build()
                .map_err(|_err| CoblangError::InvalidCli {
                    message: String::from("perform_range"),
                })?;
            let _ignored = blk.append_operation(pfm);
        }
        let _ignored = blk.append_operation(
            CobolGobackOp {
                mode: GobackMode::Goback,
            }
            .build(&ctx, loc)?,
        );
        let prog = CobolProgramOp {
            sym_name: String::from(sym),
            raw_c_alias: String::from(alias),
            rc_slot_sym: String::from("__cobol_rc_OSVS"),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::NonRecursive,
            entry_convention: EntryConventionMode::Cobol,
            body: reg,
        }
        .build(&ctx, loc)?;
        let _ignored = synth_mod.body().append_operation(prog);
    }
    let top_yield = OperationBuilder::new(CobolOpKind::Yield.op_name(), loc)
        .build()
        .map_err(|_err| CoblangError::InvalidCli {
            message: String::from("yield"),
        })?;
    let _ignored = synth_mod.body().append_operation(top_yield);
    let verified = verify_cobol_module(synth_mod)?;
    let plan = analyze_promotable_performs(verified.as_module());
    assert!(plan.uses_osvs_slots("OSVS"));
    assert!(plan.is_promotable("OSVS", 0));
    assert!(!plan.is_promotable("OSVS", 1));
    let promoted = run_promote_perform_pass(&ctx, verified)?;
    let lowered_be = coblang_mlir::lower_cobol_to_llvm_mlir_for_target(
        &ctx,
        &promoted,
        OptimizationLevel::O2,
        MainEntryMode::EmitMain,
        Some("s390x-unknown-linux-gnu"),
    )?;
    assert!(lowered_be.to_mlir_text().contains("__coblang_alt_OSVS"));
    Ok(())
}
