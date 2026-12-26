//! Cohesive `xml_lowering` submodule for `lower_m20`.

use super::json_lowering::{
    emit_m20_exception_branch, emit_optional_count_staging, emit_subtree_odo_pushes,
    encode_json_gen_plan, encode_json_parse_plan, encode_xml_gen_plan, eval_byte_slice_expr,
    eval_opt_slice_expr, resolve_file_and_line,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit, lower_place_view,
    lower_place_view_ok,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::{CobolLoopOp, CobolPerformRangeOp, CobolYieldOp, RtDispatchTarget};
use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_hir::{
    BinaryEndianness, HirJsonGenerateStmt, HirJsonParseStmt, HirType, HirXmlGenerateStmt,
    HirXmlParseStmt, HirXmlStreamMode, HirXmlValidationSource, Signedness, TruncationPolicy,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, scf};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

/// Resolves canonical M20 special register names to `coblang_rt_m20_reg_*` IDs (`0..=10`).
///
/// # Arguments
///
/// * `canon_name` - Uppercase canonical special register name.
pub(super) fn m20_special_reg_id(canon_name: &str) -> Option<i32> {
    match canon_name {
        "XML-CODE" => Some(0),
        "XML-INFORMATION" => Some(1),
        "XML-EVENT" => Some(2),
        "XML-TEXT" => Some(3),
        "XML-NTEXT" => Some(4),
        "XML-NAMESPACE" => Some(5),
        "XML-NNAMESPACE" => Some(6),
        "XML-NAMESPACE-PREFIX" => Some(7),
        "XML-NNAMESPACE-PREFIX" => Some(8),
        "JSON-CODE" => Some(9),
        "JSON-STATUS" => Some(10),
        "EXCEPTION-OBJECT" => Some(11),
        "MCS-STATUS" => Some(12),
        _ => None,
    }
}

/// Constructs an 8-byte signed native `BinaryInt` [`HirType`].
pub(super) fn i64_binary_hir_type() -> HirType {
    HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    }
}

/// Lowers `HirM20Stmt::XmlGenerate`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlGenerateStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
pub(super) fn lower_xml_gen_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlGenerateStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let dst_view = lower_place_view_ok(&spec.destination, block, prog_ctx, state);
    let src_view = lower_place_view(&spec.source, block, prog_ctx, state)?;

    let (ns_ptr, ns_len) = keep_ok(
        eval_opt_slice_expr(spec.namespace.as_ref(), block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let (pfx_ptr, pfx_len) = keep_ok(
        eval_opt_slice_expr(spec.namespace_prefix.as_ref(), block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20SetNs,
        &[ns_ptr, ns_len, pfx_ptr, pfx_len],
        block,
        prog_ctx,
        state,
        loc,
    );

    keep_unit(
        emit_optional_count_staging(spec.count_in.as_ref(), block, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_subtree_odo_pushes(spec.source.item, block, prog_ctx, state, loc),
        state,
    );

    let plan_bytes = encode_xml_gen_plan(spec, prog_ctx.prog, state.interner);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let exc = emit_rt_call(
        RtDispatchTarget::M20XmlGen,
        &[
            dst_view.ptr,
            dst_view.len_i64,
            src_view.ptr,
            plan_ptr,
            plan_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirM20Stmt::JsonGenerate`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonGenerateStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
pub(super) fn lower_json_gen_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirJsonGenerateStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let dst_view = lower_place_view_ok(&spec.destination, block, prog_ctx, state);
    let src_view = lower_place_view_ok(&spec.source, block, prog_ctx, state);

    keep_unit(
        emit_optional_count_staging(spec.count_in.as_ref(), block, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_subtree_odo_pushes(spec.source.item, block, prog_ctx, state, loc),
        state,
    );

    let plan_bytes = encode_json_gen_plan(spec, prog_ctx.prog, state.interner);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let exc = emit_rt_call(
        RtDispatchTarget::M20JsonGen,
        &[
            dst_view.ptr,
            dst_view.len_i64,
            src_view.ptr,
            plan_ptr,
            plan_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirM20Stmt::JsonParse`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonParseStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
pub(super) fn lower_json_parse_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirJsonParseStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (src_ptr, src_len) = keep_ok(
        eval_byte_slice_expr(&spec.source, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let dst_view = lower_place_view_ok(&spec.destination, block, prog_ctx, state);
    keep_unit(
        emit_subtree_odo_pushes(spec.destination.item, block, prog_ctx, state, loc),
        state,
    );

    let plan_bytes = encode_json_parse_plan(spec, prog_ctx.prog, state.interner);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let exc = emit_rt_call(
        RtDispatchTarget::M20JsonParse,
        &[src_ptr, src_len, dst_view.ptr, plan_ptr, plan_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Builds the loop condition `Region` polling `M20XmlParseNext` for `XML PARSE`.
///
/// # Arguments
///
/// * `sid` - Active XML parser session ID SSA value.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn build_xml_parse_cond_region<'ctx, 'b, 'e: 'b>(
    sid: Value<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Region<'ctx> {
    let cond_region = Region::new();
    let cond_blk = cond_region.append_block(Block::new(&[]));
    let ready = emit_rt_call(
        RtDispatchTarget::M20XmlParseNext,
        &[sid],
        &cond_blk,
        prog_ctx,
        state,
        loc,
    );
    let zero_32 = emit_i32(0, &cond_blk, prog_ctx, state, loc);
    let done_cmp = append_val(
        &cond_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, ready, zero_32, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = cond_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(done_cmp),
        }
        .build(state.ctx, loc),
        loc,
    ));
    cond_region
}

/// Lowers `HirM20Stmt::XmlParse` with streaming push-parser continuation (`END-OF-INPUT` + `XML-CODE = 1`).
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlParseStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR emission fails.
pub(super) fn lower_xml_parse_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlParseStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (fname, line_no) = keep_ok(
        resolve_file_and_line(spec.span, state),
        (String::new(), 0),
        state,
    );
    let (f_ptr, f_len) = emit_const_slice(fname.as_bytes(), block, prog_ctx, state, loc);
    let line_val = emit_i32(line_no, block, prog_ctx, state, loc);
    let mode_val = emit_i32(
        match spec.stream_mode {
            HirXmlStreamMode::Xmlss => 0,
            HirXmlStreamMode::Compat => 1,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    let sid = emit_rt_call(
        RtDispatchTarget::M20XmlParseBegin,
        &[f_ptr, f_len, line_val, mode_val],
        block,
        prog_ctx,
        state,
        loc,
    );
    if spec.encoding_ccsid.is_some() || spec.validating_schema.is_some() {
        keep_unit(
            emit_xml_parse_validated_config(spec, sid, block, prog_ctx, state, loc),
            state,
        );
    }
    let (init_ptr, init_len) = keep_ok(
        eval_byte_slice_expr(&spec.source, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20XmlParseFeed,
        &[sid, init_ptr, init_len],
        block,
        prog_ctx,
        state,
        loc,
    );

    let cond_region = build_xml_parse_cond_region(sid, prog_ctx, state, loc);

    let body_region = keep_ok(
        build_xml_parse_body_region(spec, sid, prog_ctx, state, loc),
        Region::new(),
        state,
    );
    let step_region = Region::new();
    let step_blk = step_region.append_block(Block::new(&[]));
    let _ignored = step_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let loop_op = crate::ops::unwrap_built_op(
        CobolLoopOp {
            loop_kind: "after_tier",
            test_pos: "before",
            cond_region,
            body_region,
            step_region,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(loop_op);

    let exc = emit_rt_call(
        RtDispatchTarget::M20XmlParseEnd,
        &[sid],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_m20_exception_branch(
        exc,
        &spec.on_exception,
        &spec.not_on_exception,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Builds the loop body region performing `PROCESSING PROCEDURE` and feeding continuation chunks.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlParseStmt`].
/// * `sid` - Active XML parser session handle SSA value.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(super) fn build_xml_parse_body_region<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlParseStmt,
    sid: Value<'ctx, 'b>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Region<'ctx>> {
    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    let pr_op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc: spec.proc_start.as_u32(),
            end_proc: spec.proc_end.as_u32(),
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = body_blk.append_operation(pr_op);
    let post = emit_rt_call(
        RtDispatchTarget::M20XmlParseAfter,
        &[sid],
        &body_blk,
        prog_ctx,
        state,
        loc,
    );
    let two_32 = emit_i32(2, &body_blk, prog_ctx, state, loc);
    let need_more = append_val(
        &body_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, post, two_32, loc),
        prog_ctx.fallback_val,
    );
    let feed_then = Region::new();
    let feed_blk = feed_then.append_block(Block::new(&[]));
    let (next_ptr, next_len) = keep_ok(
        eval_byte_slice_expr(&spec.source, &feed_blk, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20XmlParseFeed,
        &[sid, next_ptr, next_len],
        &feed_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = feed_blk.append_operation(scf::r#yield(&[], loc));
    let feed_else = Region::new();
    let else_blk = feed_else.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = body_blk.append_operation(scf::r#if(need_more, &[], feed_then, feed_else, loc));
    let _ignored = body_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));
    finish_ok(body_region, state)
}

/// Emits `@coblang_rt_xml_parse_validated` configuring `WITH ENCODING` and `VALIDATING WITH` on `sid`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlParseStmt`].
/// * `sid` - Active XML parser session handle SSA value.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if operand evaluation or dispatch emission fails.
pub(super) fn emit_xml_parse_validated_config<'ctx, 'b, 'e: 'b>(
    spec: &HirXmlParseStmt,
    sid: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let ccsid_i32 = if let Some(enc) = &spec.encoding_ccsid {
        let v64 = eval_expr_as_i64_ok(enc, block, prog_ctx, state);
        let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
        append_val(
            block,
            arith::trunci(v64, i32_ty, loc),
            prog_ctx.fallback_val,
        )
    } else {
        emit_i32(0, block, prog_ctx, state, loc)
    };
    let (kind_i32, sch_ptr, sch_len) = match &spec.validating_schema {
        None => (
            emit_i32(0, block, prog_ctx, state, loc),
            emit_null_ptr(block, prog_ctx, state, loc),
            emit_i64(0, block, prog_ctx, state, loc),
        ),
        Some(HirXmlValidationSource::InMemoryBuffer(expr)) => {
            let (p, l) = keep_ok(
                eval_byte_slice_expr(expr, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            (emit_i32(1, block, prog_ctx, state, loc), p, l)
        }
        Some(HirXmlValidationSource::ExternalFile(sym)) => {
            let raw = state.interner.resolve_original(*sym).unwrap_or("");
            let (p, l) = emit_const_slice(raw.as_bytes(), block, prog_ctx, state, loc);
            (emit_i32(2, block, prog_ctx, state, loc), p, l)
        }
        Some(HirXmlValidationSource::ExternalFilePath(expr)) => {
            let (p, l) = keep_ok(
                eval_byte_slice_expr(expr, block, prog_ctx, state, loc),
                (prog_ctx.fallback_val, prog_ctx.fallback_val),
                state,
            );
            (emit_i32(2, block, prog_ctx, state, loc), p, l)
        }
    };
    let _ignored = emit_rt_call(
        RtDispatchTarget::M20XmlParseValidated,
        &[sid, ccsid_i32, kind_i32, sch_ptr, sch_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}
