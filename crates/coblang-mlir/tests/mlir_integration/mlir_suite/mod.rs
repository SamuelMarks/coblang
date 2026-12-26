//! Modularized integration tests for `mlir_suite`.

use coblang_common::{
    ByteLength, ByteOffset, CoblangError, Dialect, ExpansionId, FileId, OptimizationLevel, Result,
    SourceFormat, SourceSpan,
};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_hir::ResolvedHirModule;
use coblang_mlir::ops::{
    AcceptSourceKind, ArithKind, BoundsCheckMode, CallDispatchKind, CharByteWidth,
    ClassConditionKind, CobolAcceptOp, CobolAlterOp, CobolArithOp, CobolCallOp, CobolCancelOp,
    CobolClassCheckOp, CobolCmpOp, CobolDisplayOp, CobolDivRemOp, CobolFieldViewOp, CobolFileOp,
    CobolGetReturnCodeOp, CobolGobackOp, CobolInitOp, CobolInspectOp, CobolMoveOp, CobolOpKind,
    CobolPerformRangeOp, CobolProgramOp, CobolRefModOp, CobolReportOp, CobolScreenOp,
    CobolSetReturnCodeOp, CobolSignCheckOp, CobolSortMergeOp, CobolStopRunOp, CobolStorageOp,
    CobolStringOp, CobolSubscriptOp, CobolTrimOp, CobolUnstringOp, CobolXmlJsonOp, CollatingSeqId,
    EntryConventionMode, ExceptionBranches, FieldAttrDesc, FileVerbKind, GobackMode, InitPolicy,
    InitialStateMode, MoveEncodingKind, RecursivityMode, RelOp, RoundingMode, SignConditionKind,
    SizeErrorBranch, StorageKind, decode_hex_bytes, encode_hex_bytes, finish_op_build,
    is_cobol_dialect_name, llvm_ptr_type,
};
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
    verify_cobol_module,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_rt_core::{LineAdvancing, OutputDevice, TrimDirection};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;
use melior::dialect::{arith, llvm};
use melior::ir::attribute::{IntegerAttribute, StringAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Identifier, Module, Region, RegionLike};

/// Shared helper slice `helpers_ext`.
mod helpers_ext;
use self::helpers_ext::*;
/// Child test slice `mlir_fast_int_and_figurative`.
mod mlir_fast_int_and_figurative;
/// Child test slice `mlir_odoslide_and_synthetic_edges`.
mod mlir_odoslide_and_synthetic_edges;

/// Compiles inline COBOL source text into `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `src` - COBOL source text.
/// * `dialect` - Base dialect preset.
///
/// # Errors
///
/// Propagates [`CoblangError`] if preprocessing, parsing, or semantic lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_to_hir(
    src: &str,
    dialect: Dialect,
) -> Result<(SourceMap, SymbolInterner, ResolvedHirModule)> {
    let mut dcfg = DialectConfig::for_dialect(dialect);
    dcfg.screen_conflict_policy = coblang_diag::ScreenConflictPolicy::RelaxedWarning;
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
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        "test.cob",
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let group = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &dcfg, &mut interner, &mut sink)?;
    assert!(!sink.has_errors());
    Ok((sm, interner, hir))
}

/// Verifies `as_str` methods on every policy enum in `coblang_mlir::ops`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_enum_string_tags() {
    assert_eq!(InitialStateMode::Initial.as_str(), "initial");
    assert_eq!(RecursivityMode::Recursive.as_str(), "recursive");
    assert_eq!(EntryConventionMode::C.as_str(), "c");
    assert_eq!(EntryConventionMode::Static.as_str(), "static");
    assert_eq!(EntryConventionMode::Stdcall.as_str(), "stdcall");
    assert_eq!(StorageKind::Local.as_str(), "local");
    assert_eq!(StorageKind::External.as_str(), "external");
    assert_eq!(BoundsCheckMode::Unchecked.as_str(), "unchecked");
    assert_eq!(BoundsCheckMode::Checked.as_str(), "checked");
    assert_eq!(CharByteWidth::SingleByte.as_str(), "1");
    assert_eq!(CharByteWidth::Utf16TwoByte.as_str(), "2");
    assert_eq!(CharByteWidth::Utf8Variable.as_str(), "utf8");
    assert_eq!(InitPolicy::DefinedValue.as_str(), "defined_value");
    assert_eq!(ArithKind::Pow.as_str(), "pow");
    assert_eq!(
        RoundingMode::NearestAwayFromZero.as_str(),
        "nearest_away_from_zero"
    );
    assert_eq!(SizeErrorBranch::CheckOverflow.as_str(), "check");
    for (c, s) in [
        (ClassConditionKind::Numeric, "numeric"),
        (ClassConditionKind::Alphabetic, "alphabetic"),
        (ClassConditionKind::AlphabeticLower, "alphabetic_lower"),
        (ClassConditionKind::AlphabeticUpper, "alphabetic_upper"),
    ] {
        assert_eq!(c.as_str(), s);
    }
    for (sg, s) in [
        (SignConditionKind::Positive, "positive"),
        (SignConditionKind::Negative, "negative"),
        (SignConditionKind::Zero, "zero"),
    ] {
        assert_eq!(sg.as_str(), s);
    }
    assert_eq!(CallDispatchKind::DynamicValue.as_str(), "dynamic_val");
    assert_eq!(ExceptionBranches::Handled.as_str(), "handled");
    for (ac, s) in [
        (AcceptSourceKind::Console, "console"),
        (AcceptSourceKind::Date, "date"),
        (AcceptSourceKind::Day, "day"),
        (AcceptSourceKind::DayOfWeek, "day_of_week"),
        (AcceptSourceKind::Time, "time"),
        (AcceptSourceKind::CommandLine, "command_line"),
        (AcceptSourceKind::Environment, "environment"),
    ] {
        assert_eq!(ac.as_str(), s);
    }
    for (fv, s) in [
        (FileVerbKind::Open, "open"),
        (FileVerbKind::Close, "close"),
        (FileVerbKind::Read, "read"),
        (FileVerbKind::Write, "write"),
        (FileVerbKind::Rewrite, "rewrite"),
        (FileVerbKind::Delete, "delete"),
        (FileVerbKind::Start, "start"),
    ] {
        assert_eq!(fv.as_str(), s);
    }
}

/// Builds a synthetic `cobol` MLIR module exercising every single `Cobol*Op` builder and runs `verify_cobol_module`.
///
/// # Errors
///
/// Propagates [`CoblangError`] if synthetic operation building, verification, or LLVM lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn build_and_verify_kitchen_sink_cobol_module() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let loc = ctx.unknown_location();
    let module = Module::new(loc);

    let st = CobolStorageOp {
        sym_name: "__ws_test",
        storage_kind: StorageKind::Working,
        byte_size: 8,
        alignment: 4,
        init_bytes: &[0; 8],
    }
    .build(&ctx, loc)?;
    let _ignored = module.body().append_operation(st);

    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    let i32_ty = IntegerType::new(ctx.raw(), 32).into();
    let i64_ty = IntegerType::new(ctx.raw(), 64).into();
    let c0 = blk
        .append_operation(arith::constant(
            ctx.raw(),
            IntegerAttribute::new(i32_ty, 0).into(),
            loc,
        ))
        .result(0)
        .map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::new(),
        })?
        .into();
    let c1_64 = blk
        .append_operation(arith::constant(
            ctx.raw(),
            IntegerAttribute::new(i64_ty, 1).into(),
            loc,
        ))
        .result(0)
        .map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::new(),
        })?
        .into();

    let fv = blk.append_operation(
        CobolFieldViewOp {
            storage_sym: "__ws_test",
            byte_offset: 2,
            byte_len: 4,
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 4,
                scale: 0,
            },
        }
        .build(&ctx, loc)?,
    );
    let ptr = fv
        .result(0)
        .map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::new(),
        })?
        .into();

    append_remaining_ops_part1(&ctx, &blk, ptr, c0, c1_64, loc)?;
    append_remaining_ops_part2(&ctx, &blk, ptr, c0, c1_64, loc)?;

    let prog = CobolProgramOp {
        sym_name: String::from("__coblang_prog_SINK"),
        raw_c_alias: String::from("sink"),
        rc_slot_sym: String::from("__ws_test"),
        initial_state: InitialStateMode::Retained,
        recursivity: RecursivityMode::NonRecursive,
        entry_convention: EntryConventionMode::Cobol,
        body: region,
    }
    .build(&ctx, loc)?;
    let _ignored = module.body().append_operation(prog);

    let verified = verify_cobol_module(module)?;
    assert!(verified.to_mlir_text().contains("cobol.program"));
    let lowered = lower_cobol_to_llvm_mlir(
        &ctx,
        &verified,
        OptimizationLevel::O1,
        MainEntryMode::EmitMain,
    )?;
    assert!(lowered.to_mlir_text().contains("llvm.func @main"));
    Ok(())
}

/// Appends subscript, refmod, move, init, arith, `div_rem`, cmp, `class_check`, and `sign_check` ops.
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `blk` - Target block.
/// * `ptr` - Pointer SSA value.
/// * `c0` - `i32` zero SSA value.
/// * `c1_64` - `i64` one SSA value.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if any `cobol.*` operation builder fails.
fn append_remaining_ops_part1<'c, 'b>(
    ctx: &'c CobolMlirContext,
    blk: &'b Block<'c>,
    ptr: melior::ir::Value<'c, 'b>,
    c0: melior::ir::Value<'c, 'b>,
    c1_64: melior::ir::Value<'c, 'b>,
    loc: melior::ir::Location<'c>,
) -> Result<()> {
    let _ignored = blk.append_operation(
        CobolSubscriptOp {
            base_ptr: ptr,
            indices: &[c1_64],
            strides: &[4],
            odo_limit: Some(c1_64),
            bounds_mode: BoundsCheckMode::Checked,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolSubscriptOp {
            base_ptr: ptr,
            indices: &[c0],
            strides: &[4],
            odo_limit: None,
            bounds_mode: BoundsCheckMode::Unchecked,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolRefModOp {
            view_ptr: ptr,
            base_len: c1_64,
            one_based_offset: c1_64,
            opt_char_len: Some(c1_64),
            char_width: CharByteWidth::SingleByte,
            bounds_mode: BoundsCheckMode::Checked,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolRefModOp {
            view_ptr: ptr,
            base_len: c1_64,
            one_based_offset: c1_64,
            opt_char_len: None,
            char_width: CharByteWidth::SingleByte,
            bounds_mode: BoundsCheckMode::Unchecked,
        }
        .build(ctx, loc)?,
    );
    for (encoding, dst_byte_len) in [
        (MoveEncodingKind::Int32ToNativeEndian, 4),
        (MoveEncodingKind::Int32ToNativeEndian, 2),
        (MoveEncodingKind::Int32ToBigEndian, 4),
        (MoveEncodingKind::Int32ToBigEndian, 1),
    ] {
        let _ignored = blk.append_operation(
            CobolMoveOp {
                src: c0,
                dst_view: ptr,
                encoding,
                src_byte_len: 0,
                dst_byte_len,
            }
            .build(ctx, loc)?,
        );
    }
    let _ignored = blk.append_operation(
        CobolInitOp {
            dst_view: ptr,
            policy: InitPolicy::DefaultCategory,
            byte_len: 4,
            fill_byte: 0,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolDivRemOp {
            dividend: c0,
            divisor: c0,
            quotient_dst: ptr,
            remainder_dst: ptr,
            rounding: RoundingMode::Truncate,
            size_error: SizeErrorBranch::Ignore,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolClassCheckOp {
            class_kind: ClassConditionKind::Numeric,
            view: ptr,
            byte_len: 4,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolSignCheckOp {
            sign_kind: SignConditionKind::Positive,
            view: c0,
        }
        .build(ctx, loc)?,
    );
    Ok(())
}

/// Appends perform, alter, cancel, accept, string/unstring/inspect, file, sort, report, screen, and xml/json ops.
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `blk` - Target block.
/// * `ptr` - Pointer SSA value.
/// * `c0` - `i32` zero SSA value.
/// * `c1_64` - `i64` one SSA value.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if any `cobol.*` operation builder fails.
fn append_remaining_ops_part2<'c, 'b>(
    ctx: &'c CobolMlirContext,
    blk: &'b Block<'c>,
    ptr: melior::ir::Value<'c, 'b>,
    c0: melior::ir::Value<'c, 'b>,
    c1_64: melior::ir::Value<'c, 'b>,
    loc: melior::ir::Location<'c>,
) -> Result<()> {
    let _ignored = blk.append_operation(
        CobolPerformRangeOp {
            start_proc: 0,
            end_proc: 1,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolAlterOp {
            altered_para: 0,
            new_target: 1,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(CobolCancelOp { target: ptr }.build(ctx, loc)?);
    let _ignored = blk.append_operation(
        CobolAcceptOp {
            dst: ptr,
            source: AcceptSourceKind::Date,
            exception_branches: ExceptionBranches::None,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(CobolStringOp { operands: &[ptr] }.build(ctx, loc)?);
    let _ignored = blk.append_operation(CobolUnstringOp { operands: &[ptr] }.build(ctx, loc)?);
    let _ignored = blk.append_operation(CobolInspectOp { operands: &[ptr] }.build(ctx, loc)?);
    let _ignored = blk.append_operation(
        CobolFileOp {
            verb: FileVerbKind::Open,
            connector_id: 0,
            operands: &[ptr],
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolSortMergeOp {
            connector_id: 0,
            operands: &[ptr],
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolReportOp {
            report_id: 0,
            action: "initiate",
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolScreenOp {
            action: "display",
            operands: &[ptr],
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolXmlJsonOp {
            action: "json_parse",
            operands: &[ptr],
        }
        .build(ctx, loc)?,
    );
    append_remaining_ops_part3(ctx, blk, ptr, c0, c1_64, loc)
}

/// Appends trim, display, return-code, arith, cmp, call, goback, and `stop_run` ops.
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `blk` - Target block.
/// * `ptr` - Pointer SSA value.
/// * `c0` - `i32` zero SSA value.
/// * `c1_64` - `i64` one SSA value.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if any `cobol.*` operation builder fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn append_remaining_ops_part3<'c, 'b>(
    ctx: &'c CobolMlirContext,
    blk: &'b Block<'c>,
    ptr: melior::ir::Value<'c, 'b>,
    c0: melior::ir::Value<'c, 'b>,
    c1_64: melior::ir::Value<'c, 'b>,
    loc: melior::ir::Location<'c>,
) -> Result<()> {
    let _ignored = blk.append_operation(
        CobolTrimOp {
            src_ptr: ptr,
            src_len: c1_64,
            direction: TrimDirection::Both,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolDisplayOp {
            ptr_len_pairs: &[ptr, c1_64],
            item_kinds: &[0],
            item_scales: &[0],
            device: OutputDevice::Stdout,
            advancing: LineAdvancing::AdvanceLine,
        }
        .build(ctx, loc)?,
    );
    assert_eq!(MoveEncodingKind::RawBytesCopyPad.as_str(), "bytes_copy_pad");
    assert_eq!(
        coblang_mlir::ops::RtDispatchTarget::CmpAlpha.symbol_name(),
        "coblang_rt_cmp_alpha"
    );
    let _ignored = blk.append_operation(CobolSetReturnCodeOp { code: c0 }.build(ctx, loc)?);
    let _ignored = blk.append_operation(CobolGetReturnCodeOp.build(ctx, loc)?);
    for kind in [
        ArithKind::Add,
        ArithKind::Sub,
        ArithKind::Mul,
        ArithKind::Div,
        ArithKind::Pow,
    ] {
        let _ignored = blk.append_operation(
            CobolArithOp {
                kind,
                lhs: c0,
                rhs: c0,
                rounding: RoundingMode::Truncate,
                size_error: SizeErrorBranch::Ignore,
            }
            .build(ctx, loc)?,
        );
    }
    for rel_op in [
        RelOp::Eq,
        RelOp::Ne,
        RelOp::Lt,
        RelOp::Le,
        RelOp::Gt,
        RelOp::Ge,
    ] {
        let _ignored = blk.append_operation(
            CobolCmpOp {
                rel_op,
                lhs: c0,
                rhs: c0,
                collating_seq: CollatingSeqId::default(),
            }
            .build(ctx, loc)?,
        );
    }
    let _ignored = blk.append_operation(
        CobolCallOp {
            dispatch: CallDispatchKind::DynamicLiteral,
            callee: "",
            args: &[],
            exception_branches: ExceptionBranches::None,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(
        CobolGobackOp {
            mode: GobackMode::Goback,
        }
        .build(ctx, loc)?,
    );
    let _ignored = blk.append_operation(CobolStopRunOp { status: c0 }.build(ctx, loc)?);
    Ok(())
}

/// Exercises negative arity/region/hex checks on `subscript`, `refmod`, `display`, `program`, and `storage`.
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `ptr_ty` - `!llvm.ptr` type.
/// * `loc` - Unknown location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if synthetic operation construction fails unexpectedly.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_special_op_arity_errors<'c>(
    ctx: &'c CobolMlirContext,
    ptr_ty: melior::ir::Type<'c>,
    loc: melior::ir::Location<'c>,
) -> Result<()> {
    // `cobol.subscript` with 0 operands (< 2).
    let m_sub = Module::new(loc);
    let sub_bad = finish_op_build(
        OperationBuilder::new("cobol.subscript", loc).add_results(&[ptr_ty]),
        "sub",
    )?;
    let _ignored = m_sub.body().append_operation(sub_bad);
    assert!(verify_cobol_module(m_sub).is_err());

    // `cobol.refmod` with 0 operands (< 3) and 5 operands (> 4).
    let m_ref0 = Module::new(loc);
    let ref_bad0 = finish_op_build(OperationBuilder::new("cobol.refmod", loc), "refmod")?;
    let _ignored = m_ref0.body().append_operation(ref_bad0);
    assert!(verify_cobol_module(m_ref0).is_err());

    let m_ref5 = Module::new(loc);
    let z = m_ref5.body().append_operation(llvm::zero(ptr_ty, loc));
    let zv: melior::ir::Value<'_, '_> = z
        .result(0)
        .map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::new(),
        })?
        .into();
    let ref_bad5 = finish_op_build(
        OperationBuilder::new("cobol.refmod", loc).add_operands(&[zv, zv, zv, zv, zv]),
        "refmod",
    )?;
    let _ignored = m_ref5.body().append_operation(ref_bad5);
    assert!(verify_cobol_module(m_ref5).is_err());

    // `cobol.display` with odd (1) operand count.
    let m_disp = Module::new(loc);
    let z2 = m_disp.body().append_operation(llvm::zero(ptr_ty, loc));
    let zv2: melior::ir::Value<'_, '_> = z2
        .result(0)
        .map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::new(),
        })?
        .into();
    let disp_bad = finish_op_build(
        OperationBuilder::new("cobol.display", loc).add_operands(&[zv2]),
        "disp",
    )?;
    let _ignored = m_disp.body().append_operation(disp_bad);
    assert!(verify_cobol_module(m_disp).is_err());

    // `cobol.rt_dispatch` with 2 results (`result_count() > 1`).
    let m_rtd = Module::new(loc);
    let rtd_bad = finish_op_build(
        OperationBuilder::new("cobol.rt_dispatch", loc)
            .add_attributes(&[(
                Identifier::new(ctx.raw(), "target"),
                StringAttribute::new(ctx.raw(), "coblang_rt_disp_begin").into(),
            )])
            .add_results(&[ptr_ty, ptr_ty]),
        "rt_dispatch",
    )?;
    let _ignored = m_rtd.body().append_operation(rtd_bad);
    assert!(verify_cobol_module(m_rtd).is_err());

    verify_program_and_storage_errors(ctx, loc)
}

/// Exercises `cobol.program` missing/empty region/block and `cobol.storage` invalid `init_hex` errors.
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `loc` - Unknown location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if synthetic operation construction fails unexpectedly.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_program_and_storage_errors<'c>(
    ctx: &'c CobolMlirContext,
    loc: melior::ir::Location<'c>,
) -> Result<()> {
    let prog_attrs = || {
        [
            (
                Identifier::new(ctx.raw(), "sym_name"),
                StringAttribute::new(ctx.raw(), "p").into(),
            ),
            (
                Identifier::new(ctx.raw(), "raw_c_alias"),
                StringAttribute::new(ctx.raw(), "").into(),
            ),
            (
                Identifier::new(ctx.raw(), "rc_slot_sym"),
                StringAttribute::new(ctx.raw(), "rc").into(),
            ),
            (
                Identifier::new(ctx.raw(), "initial_state"),
                StringAttribute::new(ctx.raw(), "retained").into(),
            ),
            (
                Identifier::new(ctx.raw(), "recursivity"),
                StringAttribute::new(ctx.raw(), "non_recursive").into(),
            ),
            (
                Identifier::new(ctx.raw(), "entry_convention"),
                StringAttribute::new(ctx.raw(), "cobol").into(),
            ),
        ]
    };

    // Program with 0 regions.
    let m_p0 = Module::new(loc);
    let p0 = finish_op_build(
        OperationBuilder::new("cobol.program", loc).add_attributes(&prog_attrs()),
        "p0",
    )?;
    let _ignored = m_p0.body().append_operation(p0);
    assert!(verify_cobol_module(m_p0).is_err());

    // Program with 0 blocks in region.
    let m_p1 = Module::new(loc);
    let p1 = finish_op_build(
        OperationBuilder::new("cobol.program", loc)
            .add_attributes(&prog_attrs())
            .add_regions([Region::new()]),
        "p1",
    )?;
    let _ignored = m_p1.body().append_operation(p1);
    assert!(verify_cobol_module(m_p1).is_err());

    // Program with empty entry block.
    let m_p2 = Module::new(loc);
    let empty_reg = Region::new();
    let _ignored = empty_reg.append_block(Block::new(&[]));
    let p2 = finish_op_build(
        OperationBuilder::new("cobol.program", loc)
            .add_attributes(&prog_attrs())
            .add_regions([empty_reg]),
        "p2",
    )?;
    let _ignored = m_p2.body().append_operation(p2);
    assert!(verify_cobol_module(m_p2).is_err());

    // Storage with empty `init_hex` (`""`) and non-string `init_hex`.
    let m_st_empty = Module::new(loc);
    let st_empty = CobolStorageOp {
        sym_name: "s",
        storage_kind: StorageKind::Working,
        byte_size: 0,
        alignment: 1,
        init_bytes: &[],
    }
    .build(ctx, loc)?;
    let _ignored = m_st_empty.body().append_operation(st_empty);
    assert!(verify_cobol_module(m_st_empty).is_err());

    let i64_ty = IntegerType::new(ctx.raw(), 64).into();
    let m_st_int = Module::new(loc);
    let st_int = finish_op_build(
        OperationBuilder::new("cobol.storage", loc).add_attributes(&[
            (
                Identifier::new(ctx.raw(), "sym_name"),
                StringAttribute::new(ctx.raw(), "s").into(),
            ),
            (
                Identifier::new(ctx.raw(), "storage_kind"),
                StringAttribute::new(ctx.raw(), "working").into(),
            ),
            (
                Identifier::new(ctx.raw(), "byte_size"),
                IntegerAttribute::new(i64_ty, 1).into(),
            ),
            (
                Identifier::new(ctx.raw(), "alignment"),
                IntegerAttribute::new(i64_ty, 1).into(),
            ),
            (
                Identifier::new(ctx.raw(), "init_hex"),
                IntegerAttribute::new(i64_ty, 0).into(),
            ),
        ]),
        "st_int",
    )?;
    let _ignored = m_st_int.body().append_operation(st_int);
    assert!(verify_cobol_module(m_st_int).is_err());
    Ok(())
}

/// Returns remaining unimplemented ISO 2023 Data Division COBOL test snippets.
const fn unimplemented_data_snippets() -> &'static [&'static str] {
    &[]
}

/// Returns remaining unimplemented Procedure Division COBOL test snippets.
const fn unimplemented_proc_snippets() -> &'static [&'static str] {
    &[]
}

/// Wraps a single `HirProgram` in a `ResolvedHirModule`.
///
/// # Arguments
///
/// * `prog` - Program unit.
fn single_prog_mod(prog: coblang_hir::HirProgram) -> ResolvedHirModule {
    ResolvedHirModule(coblang_hir::HirModule {
        programs: vec![prog],
        ..coblang_hir::HirModule::default()
    })
}

/// Exercises synthetic HIR branches unreachable from surface syntax (`ReportId`, invalid span fallback, negative `ScaleFactor`, subscripted `HirPlace`, remaining `HighLevelOp` tags).
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `sm` - Empty `SourceMap` (triggering `format_span_loc` `Err` fallback).
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Propagates [`CoblangError`] if symbol interning or valid synthetic lowering fails.
/// Builds a minimal empty [`coblang_hir::HirProgram`] stamped with `name` and `span`.
///
/// # Arguments
///
/// * `name` - Program name [`SymbolId`].
/// * `span` - Program [`SourceSpan`].
fn build_empty_synth_program(
    name: coblang_common::SymbolId,
    span: SourceSpan,
) -> coblang_hir::HirProgram {
    coblang_hir::HirProgram {
        id: coblang_common::ProgramUnitId::new(0),
        scope: coblang_common::ScopeId::new(0),
        name,
        formatting: coblang_hir::HirProgramFormatting::default(),
        arithmetic_mode: coblang_hir::HirArithmeticMode::Native,
        perform_style: coblang_hir::HirPerformStyle::IsoStack,
        segment_limit: 50,
        odo_slide: coblang_hir::HirOdoSlideMode::FixedOffsets,
        recursivity: coblang_hir::HirRecursivity::NonRecursive,
        initial_state: coblang_hir::HirInitialState::RetainStorage,
        alphabets: Vec::new(),
        collating_sequence: None,
        custom_classes: Vec::new(),
        switches: Vec::new(),
        files: Vec::new(),
        data_items: Vec::new(),
        table_init_values: std::collections::BTreeMap::new(),
        pic_l_depending: std::collections::BTreeMap::new(),
        conditions_88: Vec::new(),
        reports: Vec::new(),
        comm_cds: Vec::new(),
        report_plans: Vec::new(),
        screen_plans: Vec::new(),
        screen_special_regs: coblang_hir::HirScreenSpecialRegs::default(),
        using_params: Vec::new(),
        returning_item: None,
        entry_statements: Vec::new(),
        procedures: Vec::new(),
        fallthrough_limit_pid: None,
        declaratives: Vec::new(),
        nested: Vec::new(),
        span,
    }
}

/// Exercises synthetic HIR program, report, and negative-scale decimal constant lowering edges.
///
/// # Arguments
///
/// * `ctx` - Active [`CobolMlirContext`].
/// * `sm` - Empty [`SourceMap`] used to verify out-of-bounds file-ID diagnostics.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Propagates [`CoblangError`] if symbol interning or valid synthetic HIR lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn synthetic_hir_remaining_unimpl_edges(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &mut SymbolInterner,
) -> Result<()> {
    use coblang_common::{ReportId, ScaleFactor};
    use coblang_hir::{
        HirAdvancing, HirConstValue, HirDecimalSign, HirDisplayDevice, HirExpr, HirStmt,
    };

    let bad_span = SourceSpan::new(
        FileId::new(42),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut sm_real = SourceMap::new();
    let fid = sm_real.add_file(String::from("s.cob"), String::from("X\u{000a}"))?;
    let ok_span = SourceSpan::new(fid, ByteOffset::ZERO, ByteLength::new(1), ExpansionId::ROOT);

    let p_sym = interner.intern("SYNTH")?;
    let neg_num = interner.intern("50")?;
    let bad_prog = build_empty_synth_program(p_sym, bad_span);
    assert!(
        lower_hir_to_cobol_mlir(ctx, &single_prog_mod(bad_prog.clone()), sm, interner).is_err()
    );

    let mut base_prog = bad_prog;
    base_prog.span = ok_span;

    let mut p_rep = base_prog.clone();
    p_rep.reports.push((ReportId::new(0), p_sym));
    assert!(lower_hir_to_cobol_mlir(ctx, &single_prog_mod(p_rep), &sm_real, interner).is_ok());

    let zero_sym = interner.intern("0")?;
    let mut p_scale = base_prog.clone();
    p_scale.entry_statements = vec![
        HirStmt::Display {
            operands: vec![HirExpr::Neg(Box::new(HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: neg_num,
                    scale: ScaleFactor::try_new(-2)?,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: ok_span,
            }))],
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: ok_span,
        },
        HirStmt::Return {
            mode: coblang_hir::HirReturnMode::StopRun,
            code: Some(HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: neg_num,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::Negative,
                },
                span: ok_span,
            }),
            span: ok_span,
        },
        HirStmt::Return {
            mode: coblang_hir::HirReturnMode::StopRun,
            code: Some(HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: zero_sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::Negative,
                },
                span: ok_span,
            }),
            span: ok_span,
        },
    ];
    let _ignored = lower_hir_to_cobol_mlir(ctx, &single_prog_mod(p_scale), &sm_real, interner)?;

    synthetic_hir_data_item_edges(ctx, &sm_real, interner, &base_prog, ok_span)?;
    synthetic_hir_place_and_verb_edges(ctx, &sm_real, interner, &base_prog, (ok_span, bad_span))
}

/// Exercises synthetic `HirDataItem` branches (`FileSection`, `parent.is_some()`, `HasDynamicOdo`, non-string `Alphanumeric` init, non-int `BinaryInt` init).
///
/// # Arguments
///
/// * `ctx` - MLIR context.
/// * `sm` - Populated `SourceMap`.
/// * `interner` - Symbol interner.
/// * `base_prog` - Template `HirProgram`.
/// * `ok_span` - Valid source span.
///
/// # Errors
///
/// Propagates [`CoblangError`] if bounded type creation or valid synthetic lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn synthetic_hir_data_item_edges(
    ctx: &CobolMlirContext,
    sm: &SourceMap,
    interner: &mut SymbolInterner,
    base_prog: &coblang_hir::HirProgram,
    ok_span: SourceSpan,
) -> Result<()> {
    use coblang_common::{DataItemId, DigitCount, LevelNumber, ScaleFactor, ScopeId};
    use coblang_hir::{
        BinaryEndianness, HirConstValue, HirDataItem, HirStorageSection, HirType, JustifiedSpec,
        Signedness, TruncationPolicy,
    };

    let flt_sym = interner.intern("1.5")?;
    let base_item = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: None,
        level: LevelNumber::parse(1)?,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        },
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 2,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: Some(HirConstValue::Float(flt_sym)),
        span: ok_span,
    };

    // Valid lowering with non-bytes `Alphanumeric` init and non-int `BinaryInt` init (`_ => None` in `eval_const_i64`).
    let mut bin_item = base_item.clone();
    bin_item.id = DataItemId::new(1);
    bin_item.ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    bin_item.initial_value = Some(HirConstValue::Bytes(vec![b'4', b'2']));
    let mut const_item = base_item.clone();
    const_item.id = DataItemId::new(2);
    const_item.section = HirStorageSection::CompileTimeConstant;
    let mut ok_prog = base_prog.clone();
    ok_prog.data_items = vec![base_item.clone(), bin_item.clone(), const_item];
    let _ignored = lower_hir_to_cobol_mlir(ctx, &single_prog_mod(ok_prog.clone()), sm, interner)?;

    // Malformed non-numeric `VALUE "X"` on `BinaryInt` -> `PictureCodec` error.
    let mut bad_val_item = bin_item;
    bad_val_item.id = DataItemId::new(0);
    bad_val_item.initial_value = Some(HirConstValue::Bytes(vec![b'X']));
    let mut bad_val_prog = base_prog.clone();
    bad_val_prog.data_items = vec![bad_val_item];
    assert!(lower_hir_to_cobol_mlir(ctx, &single_prog_mod(bad_val_prog), sm, interner).is_err());

    // `AssignArith` targeting unknown `DataItemId(99)` -> `UnimplementedFeature`.
    let z_sym = interner.intern("0")?;
    ok_prog.entry_statements = vec![coblang_hir::HirStmt::AssignArith {
        targets: vec![(
            coblang_hir::HirPlace {
                item: DataItemId::new(99),
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: base_item.ty.clone(),
                check_mask: coblang_hir::ExceptionCheckMask::default(),
                span: ok_span,
            },
            coblang_hir::HirRounding::Truncate,
        )],
        expr: coblang_hir::HirExpr::Const {
            value: HirConstValue::Decimal {
                text: z_sym,
                scale: ScaleFactor::ZERO,
                sign: coblang_hir::HirDecimalSign::UnsignedOrEmbedded,
            },
            span: ok_span,
        },
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span: ok_span,
    }];
    assert!(lower_hir_to_cobol_mlir(ctx, &single_prog_mod(ok_prog), sm, interner).is_err());

    assert_synthetic_sections(ctx, sm, interner, base_prog, &base_item);
    Ok(())
}

/// Builds a native/big-endian `BinaryInt` `HirPlace` for `opt_fastpath` unit tests.
///
/// # Arguments
///
/// * `spec` - `(byte_width, digits, scale)` tuple.
/// * `flags` - `(sign, endian, trunc)` tuple.
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `DigitCount` or `ScaleFactor` validation fails.
fn mk_fast_bin_place(
    spec: (u8, u8, i16),
    flags: (
        coblang_hir::Signedness,
        coblang_hir::BinaryEndianness,
        coblang_hir::TruncationPolicy,
    ),
    sp: SourceSpan,
) -> Result<coblang_hir::HirPlace> {
    use coblang_common::{DataItemId, DigitCount, ScaleFactor};
    let (bw, dig, sc) = spec;
    let (sign, endian, trunc) = flags;
    Ok(coblang_hir::HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: coblang_hir::HirType::BinaryInt {
            byte_width: bw,
            digits: DigitCount::try_new(dig)?,
            scale: ScaleFactor::try_new(sc)?,
            sign,
            endian,
            trunc,
        },
        check_mask: coblang_hir::ExceptionCheckMask::default(),
        span: sp,
    })
}

/// Verifies `CobolMlirContext::default`, `span_to_location` success/error, and hex codec helpers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn context_locations_and_hex_helpers() -> Result<()> {
    let ctx = CobolMlirContext::default();
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("demo.cob"),
        String::from("IDENTIFICATION DIVISION.\u{000a}"),
    )?;
    let valid_span = SourceSpan::new(fid, ByteOffset::ZERO, ByteLength::new(5), ExpansionId::ROOT);
    let _loc = ctx.span_to_location(&sm, valid_span)?;

    let bad_span = SourceSpan::new(
        FileId::new(999),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    assert!(ctx.span_to_location(&sm, bad_span).is_err());

    assert_eq!(encode_hex_bytes(&[0x00, 0xAB, 0xFF]), "00ABFF");
    assert_eq!(decode_hex_bytes("00ABFF")?, vec![0x00, 0xAB, 0xFF]);
    assert!(matches!(
        decode_hex_bytes("ABC"),
        Err(CoblangError::MlirVerification { .. })
    ));
    assert!(matches!(
        decode_hex_bytes("GG"),
        Err(CoblangError::MlirVerification { .. })
    ));

    let infer_fail = finish_op_build(
        OperationBuilder::new("arith.addi", ctx.unknown_location()).enable_result_type_inference(),
        "arith.addi",
    );
    assert!(matches!(
        infer_fail,
        Err(CoblangError::MlirVerification { .. })
    ));
    Ok(())
}

/// Exercises all enum string mappings and all 31 `Cobol*Op` builders inside a verified `cobol.program`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn all_thirty_one_cobol_op_builders_and_verifier_pass() -> Result<()> {
    let all_kinds = [
        CobolOpKind::Program,
        CobolOpKind::Storage,
        CobolOpKind::FieldView,
        CobolOpKind::Subscript,
        CobolOpKind::RefMod,
        CobolOpKind::Move,
        CobolOpKind::Init,
        CobolOpKind::Arith,
        CobolOpKind::DivRem,
        CobolOpKind::Cmp,
        CobolOpKind::ClassCheck,
        CobolOpKind::SignCheck,
        CobolOpKind::PerformRange,
        CobolOpKind::Alter,
        CobolOpKind::Call,
        CobolOpKind::Cancel,
        CobolOpKind::Display,
        CobolOpKind::Accept,
        CobolOpKind::StringVerb,
        CobolOpKind::UnstringVerb,
        CobolOpKind::Inspect,
        CobolOpKind::FileOp,
        CobolOpKind::SortMerge,
        CobolOpKind::Report,
        CobolOpKind::Screen,
        CobolOpKind::XmlJson,
        CobolOpKind::SetReturnCode,
        CobolOpKind::GetReturnCode,
        CobolOpKind::StopRun,
        CobolOpKind::Goback,
        CobolOpKind::Trim,
    ];
    for kind in all_kinds {
        assert!(is_cobol_dialect_name(kind.op_name()));
        assert_eq!(CobolOpKind::from_op_name(kind.op_name()), Some(kind));
    }
    assert_eq!(CobolOpKind::from_op_name("cobol.bogus"), None);
    assert!(!is_cobol_dialect_name("arith.addi"));

    check_enum_string_tags();
    build_and_verify_kitchen_sink_cobol_module()
}

/// Exercises every negative rejection branch in `verifier.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn verifier_rejects_malformed_cobol_and_builtin_ops() -> Result<()> {
    let ctx = CobolMlirContext::new();
    let loc = ctx.unknown_location();
    let ptr_ty = llvm_ptr_type(&ctx);
    let i64_ty = IntegerType::new(ctx.raw(), 64).into();

    // 1. Builtin MLIR verifier failure (`arith.addi` with 0 operands).
    let m_builtin = Module::new(loc);
    let bad_builtin = finish_op_build(OperationBuilder::new("arith.addi", loc), "arith.addi")?;
    let _ignored = m_builtin.body().append_operation(bad_builtin);
    assert!(verify_cobol_module(m_builtin).is_err());

    // 2. Unknown `cobol.*` op name.
    let m_unk = Module::new(loc);
    let unk_op = finish_op_build(OperationBuilder::new("cobol.no_such_op", loc), "unk")?;
    let _ignored = m_unk.body().append_operation(unk_op);
    assert!(verify_cobol_module(m_unk).is_err());

    // 3. Missing attribute on `cobol.goback`.
    let m_attr = Module::new(loc);
    let no_attr = finish_op_build(OperationBuilder::new("cobol.goback", loc), "goback")?;
    let _ignored = m_attr.body().append_operation(no_attr);
    assert!(verify_cobol_module(m_attr).is_err());

    // 4. Wrong operand count + wrong result count on `cobol.get_return_code`.
    let m_res = Module::new(loc);
    let bad_res = finish_op_build(
        OperationBuilder::new("cobol.get_return_code", loc),
        "get_rc",
    )?;
    let _ignored = m_res.body().append_operation(bad_res);
    assert!(verify_cobol_module(m_res).is_err());

    let m_ops = Module::new(loc);
    let c0_op = arith::constant(ctx.raw(), IntegerAttribute::new(i64_ty, 0).into(), loc);
    let c0_val = m_ops
        .body()
        .append_operation(c0_op)
        .result(0)
        .map_err(|_err| CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::PassInvariant,
            ir_snippet: String::new(),
            message: String::new(),
        })?
        .into();
    let bad_ops = finish_op_build(
        OperationBuilder::new("cobol.get_return_code", loc)
            .add_operands(&[c0_val])
            .add_results(&[i64_ty]),
        "get_rc",
    )?;
    let _ignored = m_ops.body().append_operation(bad_ops);
    assert!(verify_cobol_module(m_ops).is_err());

    verify_special_op_arity_errors(&ctx, ptr_ty, loc)
}
