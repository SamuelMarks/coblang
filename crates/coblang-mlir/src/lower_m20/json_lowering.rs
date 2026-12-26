//! Cohesive `json_lowering` submodule for `lower_m20`.

use super::oo_lowering::{classify_leaf_cat_tag, item_orig_name, push_str16, push_u32};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, eval_expr_as_i64_ok, finish_ok, lower_move_source_args_ok,
    lower_place_view_ok, lower_stmt_ok,
};
use crate::lower_m14::emit_null_ptr;
use crate::ops::RtDispatchTarget;
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DataItemId, LevelNumber, Result, SourceSpan};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    HirConstValue, HirDataItem, HirDecimalCommaMode, HirExpr, HirGenericSuppressRule,
    HirJsonDetailMode, HirJsonGenerateStmt, HirJsonParseStmt, HirMarkupNameOverride, HirPlace,
    HirProgram, HirStmt, HirType, HirXmlAttrMode, HirXmlDeclMode, HirXmlGenerateStmt,
    HirXmlNodeType,
};
use coblang_rt_core::desc_codec::encode_field_spec;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, scf};
use melior::ir::block::BlockLike;
use melior::ir::{Block, Location, Region, RegionLike, Value};
use std::collections::BTreeSet;

/// Resolves `(display_filename, 1-based_line)` from `span` for runtime XML warnings.
///
/// # Arguments
///
/// * `span` - Statement source span.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `span` cannot be resolved in `state.source_map`.
pub(super) fn resolve_file_and_line(
    span: SourceSpan,
    state: &ModuleLowerState<'_, '_>,
) -> Result<(String, i32)> {
    let (file_path, raw_line) =
        crate::lower_from_hir::resolve_span_or_unknown(span, state.source_map);
    let fname = std::path::Path::new(&file_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_path)
        .to_owned();
    let line = i32::try_from(raw_line).unwrap_or(1);
    finish_ok((fname, line), state)
}

/// Emits `scf.if (exc != 0)` for `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
///
/// # Arguments
///
/// * `exc_i32` - Runtime exception status (`0` = success).
/// * `on_exc` - `ON EXCEPTION` handler statements.
/// * `not_on_exc` - `NOT ON EXCEPTION` handler statements.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if lowering handler statements fails.
pub(super) fn emit_m20_exception_branch<'ctx, 'b, 'e: 'b>(
    exc_i32: Value<'ctx, 'b>,
    on_exc: &[HirStmt],
    not_on_exc: &[HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if on_exc.is_empty() && not_on_exc.is_empty() {
        return Ok(());
    }
    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let is_exc = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, exc_i32, zero_32, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for st in on_exc {
        lower_stmt_ok(st, &then_blk, prog_ctx, state);
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    for st in not_on_exc {
        lower_stmt_ok(st, &else_blk, prog_ctx, state);
    }
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    state.last_emitted_stmt_trace = None;
    let _ignored = block.append_operation(scf::r#if(is_exc, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Evaluates an expression as `(ptr, byte_len_i64)` in memory.
///
/// # Arguments
///
/// * `expr` - HIR expression to materialize as a byte slice.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression lowering fails.
pub(super) fn eval_byte_slice_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match expr {
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            Ok((pv.ptr, pv.len_i64))
        }
        HirExpr::Const {
            value: HirConstValue::Bytes(b),
            ..
        } => Ok(emit_const_slice(b, block, prog_ctx, state, loc)),
        other => {
            let (_, ptr, len, _, _) = lower_move_source_args_ok(other, block, prog_ctx, state, loc);
            finish_ok((ptr, len), state)
        }
    }
}

/// Evaluates an `Option<&HirExpr>` into `(ptr, len)` where `None` yields `(null, -1)`.
///
/// # Arguments
///
/// * `opt` - Optional HIR expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if expression lowering fails.
pub(super) fn eval_opt_slice_expr<'ctx, 'b, 'e: 'b>(
    opt: Option<&HirExpr>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    if let Some(e) = opt {
        eval_byte_slice_expr(e, block, prog_ctx, state, loc)
    } else {
        let null_p = emit_null_ptr(block, prog_ctx, state, loc);
        let neg1 = emit_i64(-1, block, prog_ctx, state, loc);
        finish_ok((null_p, neg1), state)
    }
}

/// Stages optional `COUNT IN` target via `M20SetCountDst`.
///
/// # Arguments
///
/// * `count_in` - Optional `COUNT IN` target place.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place or runtime call emission fails.
pub(super) fn emit_optional_count_staging<'ctx, 'b, 'e: 'b>(
    count_in: Option<&HirPlace>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if let Some(cnt_pl) = count_in {
        let cv = lower_place_view_ok(cnt_pl, block, prog_ctx, state);
        let (sp_ptr, sp_len) = emit_spec_slice(&cv.spec, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M20SetCountDst,
            &[cv.ptr, cv.len_i64, sp_ptr, sp_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let null_p = emit_null_ptr(block, prog_ctx, state, loc);
        let z = emit_i64(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M20SetCountDst,
            &[null_p, z, null_p, z],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Evaluates and pushes all dynamic ODO counts referenced under `root_item` via `M20PushOdo`.
///
/// # Arguments
///
/// * `root_item` - Root group/record [`DataItemId`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if evaluating an ODO count expression fails.
pub(super) fn emit_subtree_odo_pushes<'ctx, 'b, 'e: 'b>(
    root_item: DataItemId,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let mut odo_ids = BTreeSet::new();
    collect_odo_ids_rec(root_item, prog_ctx.prog, &mut odo_ids);
    for oid in odo_ids {
        let Some(odo_item) = prog_ctx.prog.data_items.get(oid.as_u32() as usize) else {
            continue;
        };
        let odo_pl = HirPlace {
            item: oid,
            subscripts: Vec::new(),
            refmod: None,
            static_offset: odo_item.byte_offset,
            effective_ty: odo_item.ty.clone(),
            check_mask: coblang_hir::ExceptionCheckMask::NONE,
            span: odo_item.span,
        };
        let cnt_val = eval_expr_as_i64_ok(&HirExpr::Place(odo_pl), block, prog_ctx, state);
        let id_i32 = emit_i32(
            i32::try_from(oid.as_u32()).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::M20PushOdo,
            &[id_i32, cnt_val],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Collects `DataItemId`s referenced by dynamic `OCCURS DEPENDING ON` dimensions under `item_id`.
///
/// # Arguments
///
/// * `item_id` - Subtree root [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `out` - Output set of ODO target item IDs.
pub(super) fn collect_odo_ids_rec(
    item_id: DataItemId,
    prog: &HirProgram,
    out: &mut BTreeSet<DataItemId>,
) {
    let Some(item) = prog.data_items.get(item_id.as_u32() as usize) else {
        return;
    };
    for dim in &item.dimensions {
        if let Some(dep) = dim.depending_on {
            let _ignored = out.insert(dep);
        }
    }
    for child in &prog.data_items {
        if child.parent == Some(item_id) {
            collect_odo_ids_rec(child.id, prog, out);
        }
    }
}

/// Encodes binary plan for `XML GENERATE`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirXmlGenerateStmt`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for original field names.
pub(super) fn encode_xml_gen_plan(
    spec: &HirXmlGenerateStmt,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut flags = 0_u8;
    if spec.xml_decl == HirXmlDeclMode::Include {
        flags |= 1;
    }
    if spec.attr_mode == HirXmlAttrMode::WithAttributes {
        flags |= 2;
    }
    if spec.dpc_comma == HirDecimalCommaMode::Comma {
        flags |= 4;
    }
    out.push(flags);
    let src_total = prog
        .data_items
        .get(spec.source.item.as_u32() as usize)
        .map_or(1, |i| i.total_byte_size.max(1));
    push_u32(&mut out, src_total);
    encode_common_gen_rules(
        &spec.name_overrides,
        &spec.field_suppress,
        &spec.generic_suppress,
        &mut out,
    );
    push_u32(
        &mut out,
        u32::try_from(spec.type_overrides.len()).unwrap_or(0),
    );
    for &(fid, nt) in &spec.type_overrides {
        push_u32(&mut out, fid.as_u32());
        out.push(match nt {
            HirXmlNodeType::Attribute => 0,
            HirXmlNodeType::Element => 1,
            HirXmlNodeType::Content => 2,
        });
    }
    encode_schema_node(spec.source.item, 0, 0, true, prog, interner, &mut out);
    out
}

/// Encodes binary plan for `JSON GENERATE`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonGenerateStmt`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for original field names.
pub(super) fn encode_json_gen_plan(
    spec: &HirJsonGenerateStmt,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(u8::from(spec.dpc_comma == HirDecimalCommaMode::Comma));
    let src_total = prog
        .data_items
        .get(spec.source.item.as_u32() as usize)
        .map_or(1, |i| i.total_byte_size.max(1));
    push_u32(&mut out, src_total);
    encode_common_gen_rules(
        &spec.name_overrides,
        &spec.field_suppress,
        &spec.generic_suppress,
        &mut out,
    );
    push_u32(&mut out, u32::try_from(spec.bool_fields.len()).unwrap_or(0));
    for (fid, lit) in &spec.bool_fields {
        push_u32(&mut out, fid.as_u32());
        push_str16(&mut out, lit);
    }
    encode_schema_node(spec.source.item, 0, 0, true, prog, interner, &mut out);
    out
}

/// Encodes binary plan for `JSON PARSE`.
///
/// # Arguments
///
/// * `spec` - Lowered [`HirJsonParseStmt`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for original field names.
pub(super) fn encode_json_parse_plan(
    spec: &HirJsonParseStmt,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(u8::from(spec.detail == HirJsonDetailMode::WithDetail));
    let dst_total = prog
        .data_items
        .get(spec.destination.item.as_u32() as usize)
        .map_or(1, |i| i.total_byte_size.max(1));
    push_u32(&mut out, dst_total);

    push_u32(
        &mut out,
        u32::try_from(spec.name_overrides.len()).unwrap_or(0),
    );
    for (fid, ov) in &spec.name_overrides {
        push_str16(&mut out, &item_orig_name(*fid, prog, interner));
        match ov {
            HirMarkupNameOverride::Omitted => {
                out.push(0);
                push_str16(&mut out, "");
            }
            HirMarkupNameOverride::Rename(s) => {
                out.push(1);
                push_str16(&mut out, s);
            }
        }
    }
    push_u32(
        &mut out,
        u32::try_from(spec.suppressed_fields.len()).unwrap_or(0),
    );
    for &fid in &spec.suppressed_fields {
        push_str16(&mut out, &item_orig_name(fid, prog, interner));
    }
    push_u32(&mut out, u32::try_from(spec.bool_fields.len()).unwrap_or(0));
    for (fid, t_lit, f_lit) in &spec.bool_fields {
        push_str16(&mut out, &item_orig_name(*fid, prog, interner));
        push_str16(&mut out, t_lit);
        push_str16(&mut out, f_lit);
    }
    encode_schema_node(spec.destination.item, 0, 0, true, prog, interner, &mut out);
    out
}

/// Encodes shared `(name_overrides, field_suppress, generic_suppress)` sections.
///
/// # Arguments
///
/// * `name_overrides` - Per-field rename or `OMITTED` tag rules.
/// * `field_suppress` - Per-field conditional suppression masks.
/// * `generic_suppress` - Category-wide generic `SUPPRESS` rules.
/// * `out` - Output binary plan buffer.
pub(super) fn encode_common_gen_rules(
    name_overrides: &[(DataItemId, HirMarkupNameOverride)],
    field_suppress: &[(DataItemId, u8)],
    generic_suppress: &[HirGenericSuppressRule],
    out: &mut Vec<u8>,
) {
    push_u32(out, u32::try_from(name_overrides.len()).unwrap_or(0));
    for (fid, ov) in name_overrides {
        push_u32(out, fid.as_u32());
        match ov {
            HirMarkupNameOverride::Omitted => {
                out.push(0);
                push_str16(out, "");
            }
            HirMarkupNameOverride::Rename(s) => {
                out.push(1);
                push_str16(out, s);
            }
        }
    }
    push_u32(out, u32::try_from(field_suppress.len()).unwrap_or(0));
    for &(fid, mask) in field_suppress {
        push_u32(out, fid.as_u32());
        out.push(mask);
    }
    push_u32(out, u32::try_from(generic_suppress.len()).unwrap_or(0));
    for g in generic_suppress {
        out.push(g.category_code);
        out.push(g.placement_code);
        out.push(g.cond_mask);
    }
}

/// Encodes a recursive `SchemaNode` for `item_id` into `out`.
///
/// # Arguments
///
/// * `item_id` - Current [`DataItemId`].
/// * `parent_abs_off` - Enclosing parent item's absolute byte offset.
/// * `parent_dims_len` - Number of `OCCURS` dimensions inherited from ancestors.
/// * `is_root` - `true` when `item_id` is the root operand of `XML`/`JSON`.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `out` - Output binary plan buffer.
pub(super) fn encode_schema_node(
    item_id: DataItemId,
    parent_abs_off: u32,
    parent_dims_len: usize,
    is_root: bool,
    prog: &HirProgram,
    interner: &SymbolInterner,
    out: &mut Vec<u8>,
) {
    let Some(item) = prog.data_items.get(item_id.as_u32() as usize) else {
        return;
    };
    let name = item_orig_name(item_id, prog, interner);
    let abs_off = item.byte_offset.as_u32();
    let rel_off = if is_root {
        0
    } else {
        abs_off.saturating_sub(parent_abs_off)
    };
    let cur_dims_len = item.dimensions.len();
    let own_dim = if !is_root && cur_dims_len > parent_dims_len {
        item.dimensions.last()
    } else {
        None
    };
    let (max_occurs, odo_i32, elem_len) = own_dim.map_or_else(
        || (0_u32, -1_i32, item.total_byte_size.max(1)),
        |d| {
            let dep_i32 = d
                .depending_on
                .and_then(|oid| i32::try_from(oid.as_u32()).ok())
                .unwrap_or(-1);
            (d.max, dep_i32, d.element_byte_stride.max(1))
        },
    );

    push_u32(out, item_id.as_u32());
    push_str16(out, &name);
    push_u32(out, rel_off);
    push_u32(out, elem_len);
    push_u32(out, max_occurs);
    out.extend_from_slice(&odo_i32.to_le_bytes());

    let children: Vec<&HirDataItem> = prog
        .data_items
        .iter()
        .filter(|ch| {
            ch.parent == Some(item_id)
                && ch.redefines.is_none()
                && !matches!(
                    ch.level,
                    LevelNumber::Renames66 | LevelNumber::Condition88 | LevelNumber::Constant78
                )
        })
        .collect();

    if matches!(item.ty, HirType::Group { .. }) && !children.is_empty() {
        out.push(1);
        push_u32(out, u32::try_from(children.len()).unwrap_or(0));
        for ch in children {
            encode_schema_node(ch.id, abs_off, cur_dims_len, false, prog, interner, out);
        }
    } else {
        out.push(0);
        let cat_tag = classify_leaf_cat_tag(&item.ty);
        out.push(cat_tag);
        let spec = make_runtime_field_spec(item.ty.clone(), prog.formatting);
        let spec_bytes = encode_field_spec(&spec);
        push_u32(out, u32::try_from(spec_bytes.len()).unwrap_or(0));
        out.extend_from_slice(&spec_bytes);
    }
}
