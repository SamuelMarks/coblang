//! Cohesive `mlir_printer` submodule for `ir_showcase`.

use super::hir_to_ir_plan::lower_stmt_list;
use super::llvm_ir_printer::{
    MlirOpEmitLoc, emit_mlir_if_op, emit_mlir_loop_op, emit_mlir_optional_scf_if,
};
use super::native_asm_printer::{
    describe_place, escape_mlir_str, format_mlir_loc, format_target_list, mlir_fast_arith_mnemonic,
    op_loc, resolve_ir_loc, rounding_label,
};
use super::{
    FastArithWidth, IrArithOp, IrJsonGenerateOp, IrLineRange, IrMoveOp, IrOp, IrSourceLoc,
    IrStringManipOp, IrStringVerbKind, LowerCtx, ProgramSlabPlan, ShowcaseIrProgram,
    SlabSectionKind, Split64DivInfo, TrackedTextBuilder, compute_split64_pow10_magic,
    format_hex_preview, sanitize_ir_symbol, split_data_and_bss_tail,
};
use coblang_common::{DataItemId, LineNumber, OptimizationLevel, ProcedureId};
use coblang_hir::{HirInspectAction, HirM20Stmt, HirReturnMode};
use std::collections::{BTreeMap, BTreeSet};

/// Lowers `STRING` into [`IrOp::StringManip`].
///
/// # Arguments
///
/// * `spec` - `STRING` specification.
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_string_verb_stmt(
    spec: &coblang_hir::HirStringSpec,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrOp {
    let loc = resolve_ir_loc(spec.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let (_, target_label, _, _) = describe_place(&spec.into, ctx);
    IrOp::StringManip(IrStringManipOp {
        verb: IrStringVerbKind::StringConcat,
        target_label,
        detail: format!("pieces={}", spec.pieces.len()),
        on_overflow: lower_stmt_list(&spec.on_overflow, ctx, altered),
        not_on_overflow: lower_stmt_list(&spec.not_on_overflow, ctx, altered),
        loc,
    })
}

/// Lowers `UNSTRING` into [`IrOp::StringManip`].
///
/// # Arguments
///
/// * `spec` - `UNSTRING` specification.
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
pub(super) fn lower_unstring_stmt(
    spec: &coblang_hir::HirUnstringSpec,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
) -> IrOp {
    let loc = resolve_ir_loc(spec.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let (_, target_label, _, _) = describe_place(&spec.source, ctx);
    IrOp::StringManip(IrStringManipOp {
        verb: IrStringVerbKind::UnstringSplit,
        target_label,
        detail: format!(
            "delims={}, targets={}",
            spec.delimiters.len(),
            spec.targets.len()
        ),
        on_overflow: lower_stmt_list(&spec.on_overflow, ctx, altered),
        not_on_overflow: lower_stmt_list(&spec.not_on_overflow, ctx, altered),
        loc,
    })
}

/// Lowers `INSPECT` into [`IrOp::StringManip`].
///
/// # Arguments
///
/// * `spec` - `INSPECT` specification.
/// * `ctx` - Lowering context.
pub(super) fn lower_inspect_stmt(spec: &coblang_hir::HirInspectSpec, ctx: &LowerCtx<'_>) -> IrOp {
    let loc = resolve_ir_loc(spec.span, ctx.source_map, &ctx.slabs.program_loc.file);
    let (_, target_label, _, _) = describe_place(&spec.target, ctx);
    let detail = match &spec.action {
        HirInspectAction::TallyAndReplace {
            tallies, replaces, ..
        } => format!("tallies={}, replaces={}", tallies.len(), replaces.len()),
        HirInspectAction::Converting(_) => String::from("converting"),
    };
    IrOp::StringManip(IrStringManipOp {
        verb: IrStringVerbKind::InspectScan,
        target_label,
        detail,
        on_overflow: Vec::new(),
        not_on_overflow: Vec::new(),
        loc,
    })
}

/// Lowers Milestone M20 (`JSON GENERATE`, `JSON PARSE`, `XML`, OO, etc.) statements into [`IrOp`].
///
/// # Arguments
///
/// * `m20` - Source [`HirM20Stmt`].
/// * `ctx` - Lowering context.
/// * `altered` - Accumulator of `ALTER`-mutated `ProcedureId`s.
/// * `out` - Destination operation list.
pub(super) fn lower_m20_stmt(
    m20: &HirM20Stmt,
    ctx: &LowerCtx<'_>,
    altered: &mut BTreeSet<ProcedureId>,
    out: &mut Vec<IrOp>,
) {
    let def_file = &ctx.slabs.program_loc.file;
    if let HirM20Stmt::JsonGenerate(jg) = m20 {
        let loc = resolve_ir_loc(jg.span, ctx.source_map, def_file);
        let (_, dst_label, dst_offset, _) = describe_place(&jg.destination, ctx);
        let (_, src_label, src_offset, _) = describe_place(&jg.source, ctx);
        out.push(IrOp::JsonGenerate(IrJsonGenerateOp {
            dst_label,
            src_label,
            dst_offset,
            src_offset,
            on_exception: lower_stmt_list(&jg.on_exception, ctx, altered),
            not_on_exception: lower_stmt_list(&jg.not_on_exception, ctx, altered),
            loc,
        }));
    } else {
        let loc = resolve_ir_loc(m20.span(), ctx.source_map, def_file);
        out.push(IrOp::RuntimeDispatch {
            mlir_op: "cobol.xml_json",
            rt_symbol: "__coblang_rt_m20_op",
            detail: String::from("m20_extended"),
            loc,
        });
    }
}

/// Runs `-O0`..`-O3` showcase optimization passes over `ir_prog` in place.
///
/// - `-O1` / `-Os` / `-Oz`: Constant `MOVE` folding + `FastDecimal` `i64`/`i128` promotion.
/// - `-O2` / `-O3`: Split-64 `10^k` magic-multiply division + non-overlapping `PERFORM` function promotion.
///
/// # Arguments
///
/// * `ir_prog` - Mutable [`ShowcaseIrProgram`].
/// * `opt_level` - Requested [`OptimizationLevel`].
pub(super) fn run_showcase_opt_passes(
    ir_prog: &mut ShowcaseIrProgram,
    opt_level: OptimizationLevel,
) {
    if opt_level == OptimizationLevel::O0 {
        return;
    }

    let enable_split64_and_perform =
        matches!(opt_level, OptimizationLevel::O2 | OptimizationLevel::O3);

    let mut known_consts: BTreeMap<DataItemId, String> = BTreeMap::new();
    optimize_op_block(
        &mut ir_prog.entry_ops,
        enable_split64_and_perform,
        &mut known_consts,
    );
    for proc_blk in &mut ir_prog.procedures {
        let mut blk_consts = BTreeMap::new();
        optimize_op_block(
            &mut proc_blk.ops,
            enable_split64_and_perform,
            &mut blk_consts,
        );
    }

    if enable_split64_and_perform {
        promote_non_overlapping_performs(ir_prog);
    }
}

/// Applies constant `MOVE` folding, `FastDecimal` `i64`/`i128` promotion, and optional split-64
/// `10^k` magic-multiply division across a contiguous `ops` slice.
///
/// # Arguments
///
/// * `ops` - Mutable slice of [`IrOp`]s.
/// * `enable_split64` - `true` at `-O2` and `-O3`.
/// * `known_display` - Block-local map of `DataItemId -> display_text` from folded constant `MOVE`s.
pub(super) fn optimize_op_block(
    ops: &mut [IrOp],
    enable_split64: bool,
    known_display: &mut BTreeMap<DataItemId, String>,
) {
    for op in ops {
        optimize_single_op(op, enable_split64, known_display);
    }
}

/// Optimizes one [`IrOp`] in place under the active optimization tier.
///
/// # Arguments
///
/// * `op` - Mutable [`IrOp`].
/// * `enable_split64` - `true` at `-O2` and `-O3`.
/// * `known_display` - Block-local map of `DataItemId -> display_text`.
pub(super) fn optimize_single_op(
    op: &mut IrOp,
    enable_split64: bool,
    known_display: &mut BTreeMap<DataItemId, String>,
) {
    match op {
        IrOp::Move(mv) => {
            if let Some(csrc) = &mv.const_src {
                mv.folded_bytes = Some(csrc.encoded_dst.clone());
                known_display.insert(csrc.dst_item, csrc.display_text.clone());
            } else {
                known_display.clear();
            }
        }
        IrOp::Arith(arith) => {
            for t in &arith.targets {
                known_display.remove(&t.item_id);
            }
            arith.fast_width = match arith.max_digits {
                0..=18 => FastArithWidth::I64,
                19..=37 => FastArithWidth::I128,
                _ => FastArithWidth::RuntimeDecimal,
            };
            if enable_split64 && let Some(k) = arith.pow10_divisor {
                let (magic_mul, post_shift) = compute_split64_pow10_magic(k);
                arith.split64 = Some(Split64DivInfo {
                    pow10_exp: k,
                    magic_mul,
                    post_shift,
                });
            }
            optimize_op_block(
                &mut arith.on_size_error,
                enable_split64,
                &mut BTreeMap::new(),
            );
            optimize_op_block(
                &mut arith.not_on_size_error,
                enable_split64,
                &mut BTreeMap::new(),
            );
        }
        IrOp::Display {
            operands,
            folded_text,
            newline,
            ..
        } => {
            try_fold_display_operands(operands, *newline, known_display, folded_text);
        }
        IrOp::If {
            fast_cmp,
            then_ops,
            else_ops,
            ..
        } => {
            *fast_cmp = true;
            optimize_op_block(then_ops, enable_split64, &mut known_display.clone());
            optimize_op_block(else_ops, enable_split64, &mut known_display.clone());
            known_display.clear();
        }
        IrOp::Loop {
            body_ops, step_ops, ..
        } => {
            known_display.clear();
            optimize_op_block(body_ops, enable_split64, &mut BTreeMap::new());
            optimize_op_block(step_ops, enable_split64, &mut BTreeMap::new());
        }
        IrOp::StringManip(sm) => {
            known_display.clear();
            optimize_op_block(&mut sm.on_overflow, enable_split64, &mut BTreeMap::new());
            optimize_op_block(
                &mut sm.not_on_overflow,
                enable_split64,
                &mut BTreeMap::new(),
            );
        }
        IrOp::JsonGenerate(jg) => {
            known_display.clear();
            optimize_op_block(&mut jg.on_exception, enable_split64, &mut BTreeMap::new());
            optimize_op_block(
                &mut jg.not_on_exception,
                enable_split64,
                &mut BTreeMap::new(),
            );
        }
        IrOp::Perform { .. } | IrOp::Return { .. } | IrOp::RuntimeDispatch { .. } => {
            known_display.clear();
        }
    }
}

/// Folds `DISPLAY` operands into a single constant string when all operands are known constants.
///
/// # Arguments
///
/// * `operands` - Lowered `DISPLAY` operand triples.
/// * `newline` - Whether a trailing `\n` is appended.
/// * `known_display` - Known folded field display strings.
/// * `folded_text` - Destination folded display string slot.
pub(super) fn try_fold_display_operands(
    operands: &[(Option<DataItemId>, String, Option<String>)],
    newline: bool,
    known_display: &BTreeMap<DataItemId, String>,
    folded_text: &mut Option<String>,
) {
    let mut combined = String::new();
    for (item_opt, _, lit_opt) in operands {
        if let Some(lit) = lit_opt {
            combined.push_str(lit);
        } else if let Some(val) = item_opt.and_then(|id| known_display.get(&id)) {
            combined.push_str(val);
        } else {
            return;
        }
    }
    if newline {
        combined.push('\n');
    }
    *folded_text = Some(combined);
}

/// Promotes non-overlapping single-paragraph `PERFORM` targets (not mutated by `ALTER` and not
/// overlapped by multi-paragraph `PERFORM ... THRU` ranges) into private functions, marking tail calls.
///
/// # Arguments
///
/// * `ir_prog` - Mutable [`ShowcaseIrProgram`].
pub(super) fn promote_non_overlapping_performs(ir_prog: &mut ShowcaseIrProgram) {
    let mut single_targets = BTreeSet::new();
    let mut range_spans: Vec<(u32, u32)> = Vec::new();
    collect_perform_ranges(&ir_prog.entry_ops, &mut single_targets, &mut range_spans);
    for blk in &ir_prog.procedures {
        collect_perform_ranges(&blk.ops, &mut single_targets, &mut range_spans);
    }

    let mut promoted_map: BTreeMap<ProcedureId, String> = BTreeMap::new();
    for blk in &mut ir_prog.procedures {
        let pid = blk.id.as_u32();
        let in_multi_range = range_spans
            .iter()
            .any(|&(lo, hi)| lo != hi && pid >= lo && pid <= hi);
        if single_targets.contains(&blk.id)
            && !in_multi_range
            && !ir_prog.altered_procs.contains(&blk.id)
        {
            let fn_sym = format!("__perform_{}", blk.sym_name);
            blk.promoted_fn = Some(fn_sym.clone());
            promoted_map.insert(blk.id, fn_sym);
        }
    }

    if promoted_map.is_empty() {
        return;
    }
    rewrite_promoted_calls(&mut ir_prog.entry_ops, &promoted_map, false);
    for blk in &mut ir_prog.procedures {
        let is_promoted_body = blk.promoted_fn.is_some();
        rewrite_promoted_calls(&mut blk.ops, &promoted_map, is_promoted_body);
    }
}

/// Collects all `PERFORM` single-paragraph targets and `(start, end)` ranges across `ops`.
///
/// # Arguments
///
/// * `ops` - Operation slice to inspect.
/// * `singles` - Accumulator of `start == end` `ProcedureId`s.
/// * `ranges` - Accumulator of `(start_u32, end_u32)` pairs.
pub(super) fn collect_perform_ranges(
    ops: &[IrOp],
    singles: &mut BTreeSet<ProcedureId>,
    ranges: &mut Vec<(u32, u32)>,
) {
    for op in ops {
        match op {
            IrOp::Perform {
                start_id, end_id, ..
            } => {
                if start_id == end_id {
                    singles.insert(*start_id);
                }
                ranges.push((start_id.as_u32(), end_id.as_u32()));
            }
            IrOp::If {
                then_ops, else_ops, ..
            } => {
                collect_perform_ranges(then_ops, singles, ranges);
                collect_perform_ranges(else_ops, singles, ranges);
            }
            IrOp::Loop {
                body_ops, step_ops, ..
            } => {
                collect_perform_ranges(body_ops, singles, ranges);
                collect_perform_ranges(step_ops, singles, ranges);
            }
            IrOp::Arith(arith) => {
                collect_perform_ranges(&arith.on_size_error, singles, ranges);
                collect_perform_ranges(&arith.not_on_size_error, singles, ranges);
            }
            IrOp::StringManip(sm) => {
                collect_perform_ranges(&sm.on_overflow, singles, ranges);
                collect_perform_ranges(&sm.not_on_overflow, singles, ranges);
            }
            IrOp::JsonGenerate(jg) => {
                collect_perform_ranges(&jg.on_exception, singles, ranges);
                collect_perform_ranges(&jg.not_on_exception, singles, ranges);
            }
            IrOp::Move(_)
            | IrOp::Display { .. }
            | IrOp::Return { .. }
            | IrOp::RuntimeDispatch { .. } => {}
        }
    }
}

/// Rewrites eligible `IrOp::Perform` nodes to direct promoted function calls, flagging tail calls.
///
/// # Arguments
///
/// * `ops` - Mutable operation slice.
/// * `promoted_map` - Mapping of promoted `ProcedureId -> fn_symbol`.
/// * `allow_tail` - Whether the final operation in `ops` sits in function-return tail position.
pub(super) fn rewrite_promoted_calls(
    ops: &mut [IrOp],
    promoted_map: &BTreeMap<ProcedureId, String>,
    allow_tail: bool,
) {
    let len = ops.len();
    for (idx, op) in ops.iter_mut().enumerate() {
        let is_last = allow_tail && (idx + 1 == len);
        match op {
            IrOp::Perform {
                start_id,
                end_id,
                promoted_fn,
                is_tail_call,
                ..
            } => {
                if start_id == end_id
                    && let Some(sym) = promoted_map.get(start_id)
                {
                    *promoted_fn = Some(sym.clone());
                    *is_tail_call = is_last;
                }
            }
            IrOp::If {
                then_ops, else_ops, ..
            } => {
                rewrite_promoted_calls(then_ops, promoted_map, is_last);
                rewrite_promoted_calls(else_ops, promoted_map, is_last);
            }
            IrOp::Loop {
                body_ops, step_ops, ..
            } => {
                rewrite_promoted_calls(body_ops, promoted_map, false);
                rewrite_promoted_calls(step_ops, promoted_map, false);
            }
            IrOp::Arith(arith) => {
                rewrite_promoted_calls(&mut arith.on_size_error, promoted_map, is_last);
                rewrite_promoted_calls(&mut arith.not_on_size_error, promoted_map, is_last);
            }
            IrOp::StringManip(sm) => {
                rewrite_promoted_calls(&mut sm.on_overflow, promoted_map, is_last);
                rewrite_promoted_calls(&mut sm.not_on_overflow, promoted_map, is_last);
            }
            IrOp::JsonGenerate(jg) => {
                rewrite_promoted_calls(&mut jg.on_exception, promoted_map, is_last);
                rewrite_promoted_calls(&mut jg.not_on_exception, promoted_map, is_last);
            }
            IrOp::Move(_)
            | IrOp::Display { .. }
            | IrOp::Return { .. }
            | IrOp::RuntimeDispatch { .. } => {}
        }
    }
}

/// Formats `ir_prog` and `slabs` into canonical `cobol.*`, `scf.*`, `arith.*`, and `func.*` MLIR text.
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `opt_level` - Active [`OptimizationLevel`].
pub(super) fn emit_mlir_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    opt_level: OptimizationLevel,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    tb.push_untracked(&format!(
        "module attributes {{cobol.program_id = \"{}\", cobol.opt_level = \"{}\"}} {{",
        escape_mlir_str(&ir_prog.program_name),
        opt_level.as_flag()
    ));

    for slab in [
        SlabSectionKind::WorkingStorage,
        SlabSectionKind::LocalStorage,
        SlabSectionKind::Linkage,
    ] {
        let bytes = slabs.initial_bytes(slab);
        if !bytes.is_empty() {
            let (data_prefix, bss_tail) = split_data_and_bss_tail(bytes);
            let hex_preview = format_hex_preview(data_prefix, 32);
            tb.push_tracked(
                &slabs.program_loc,
                &format!(
                    "  cobol.global_storage @{}_{} {{section = \"{}\", total_bytes = {} : i64, init_prefix_bytes = {} : i64, bss_zero_tail = {} : i64, init_hex = \"{}\"}} {}",
                    slab.symbol_prefix(),
                    slabs.symbol_stem,
                    slab.section_label(),
                    bytes.len(),
                    data_prefix.len(),
                    bss_tail,
                    hex_preview,
                    format_mlir_loc(&slabs.program_loc)
                ),
            );
        }
    }

    for field in &slabs.fields {
        if field.is_special_register {
            continue;
        }
        tb.push_tracked(
            &field.loc,
            &format!(
                "  cobol.field_decl @{} {{section = \"{}\", level = {} : i8, offset = {} : i64, size = {} : i64, usage = \"{}\", pic = \"{}\"}} {}",
                sanitize_ir_symbol(&field.name),
                field.slab.section_label(),
                field.level,
                field.slab_offset,
                field.total_byte_size,
                field.usage_label,
                escape_mlir_str(&field.pic_summary),
                format_mlir_loc(&field.loc)
            ),
        );
    }

    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(
                &blk.loc,
                &format!(
                    "  func.func private @{fn_sym}() attributes {{cobol.promoted_paragraph = \"{}\"}} {{",
                    escape_mlir_str(&blk.cobol_name)
                ),
            );
            emit_mlir_ops(&mut tb, &blk.ops, 4);
            tb.push_tracked(
                &blk.loc,
                &format!("    func.return {}", format_mlir_loc(&blk.loc)),
            );
            tb.push_untracked("  }");
        }
    }

    tb.push_tracked(
        &ir_prog.loc,
        &format!("  func.func @{}() -> i32 {{", ir_prog.symbol_stem),
    );
    emit_mlir_ops(&mut tb, &ir_prog.entry_ops, 4);
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(
                &blk.loc,
                &format!(
                    "    // paragraph {} {}",
                    blk.cobol_name,
                    format_mlir_loc(&blk.loc)
                ),
            );
            emit_mlir_ops(&mut tb, &blk.ops, 4);
        }
    }
    tb.push_untracked("    %c0_i32 = arith.constant 0 : i32");
    tb.push_untracked("    func.return %c0_i32 : i32");
    tb.push_untracked("  }");
    tb.push_untracked("}");
    tb.finish()
}

/// Emits a slice of [`IrOp`]s as indented MLIR text lines into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Slice of lowered operations.
/// * `indent` - Leading space count.
pub(super) fn emit_mlir_ops(tb: &mut TrackedTextBuilder, ops: &[IrOp], indent: usize) {
    let pad = " ".repeat(indent);
    for op in ops {
        emit_single_mlir_op(tb, op, &pad, indent);
    }
}

/// Emits one [`IrOp`] as indented MLIR text into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `op` - Lowered [`IrOp`].
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
pub(super) fn emit_single_mlir_op(
    tb: &mut TrackedTextBuilder,
    op: &IrOp,
    pad: &str,
    indent: usize,
) {
    let loc = op_loc(op);
    let loc_s = format_mlir_loc(loc);
    let mloc = MlirOpEmitLoc {
        loc,
        pad,
        indent,
        loc_s: &loc_s,
    };
    match op {
        IrOp::Move(mv) => emit_mlir_move_op(tb, mv, pad, &loc_s),
        IrOp::Arith(arith) => emit_mlir_arith_op(tb, arith, pad, indent, &loc_s),
        IrOp::If {
            cond_label,
            fast_cmp,
            then_ops,
            else_ops,
            ..
        } => emit_mlir_if_op(tb, cond_label, *fast_cmp, then_ops, else_ops, mloc),
        IrOp::Loop {
            test_before,
            until_label,
            body_ops,
            step_ops,
            ..
        } => emit_mlir_loop_op(tb, *test_before, until_label, body_ops, step_ops, mloc),
        IrOp::Perform {
            start_name,
            end_name,
            promoted_fn,
            is_tail_call,
            ..
        } => emit_mlir_perform_op(
            tb,
            start_name,
            end_name,
            promoted_fn.as_deref(),
            *is_tail_call,
            mloc,
        ),
        IrOp::StringManip(sm) => emit_mlir_string_op(tb, sm, pad, indent, &loc_s),
        IrOp::Display {
            operands,
            folded_text,
            device_code,
            newline,
            ..
        } => emit_mlir_display_op(
            tb,
            operands,
            folded_text.as_deref(),
            *device_code,
            *newline,
            mloc,
        ),
        IrOp::JsonGenerate(jg) => emit_mlir_json_gen_op(tb, jg, pad, indent, &loc_s),
        IrOp::Return {
            mode,
            code_label,
            loc,
        } => emit_mlir_return_op(tb, *mode, code_label.as_deref(), loc, pad, &loc_s),
        IrOp::RuntimeDispatch {
            mlir_op,
            detail,
            loc,
            ..
        } => {
            tb.push_tracked(
                loc,
                &format!(
                    "{pad}{mlir_op} {{detail = \"{}\"}} {loc_s}",
                    escape_mlir_str(detail)
                ),
            );
        }
    }
}

/// Emits an [`IrStringManipOp`] (`STRING`, `UNSTRING`, `INSPECT`) operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `sm` - String manipulation payload.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
pub(super) fn emit_mlir_string_op(
    tb: &mut TrackedTextBuilder,
    sm: &IrStringManipOp,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    let (mlir_op, _) = sm.verb.ir_names();
    tb.push_tracked(
        &sm.loc,
        &format!(
            "{pad}{mlir_op} {{target = \"{}\", {}}} {loc_s}",
            escape_mlir_str(&sm.target_label),
            sm.detail
        ),
    );
    emit_mlir_optional_scf_if(
        tb,
        "%overflow",
        &sm.on_overflow,
        &sm.not_on_overflow,
        MlirOpEmitLoc {
            loc: &sm.loc,
            pad,
            indent,
            loc_s,
        },
    );
}

/// Emits an [`IrJsonGenerateOp`] operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `jg` - `JSON GENERATE` payload.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
pub(super) fn emit_mlir_json_gen_op(
    tb: &mut TrackedTextBuilder,
    jg: &IrJsonGenerateOp,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    tb.push_tracked(
        &jg.loc,
        &format!(
            "{pad}cobol.json_generate {{dst = \"{}\", src = \"{}\"}} {loc_s}",
            escape_mlir_str(&jg.dst_label),
            escape_mlir_str(&jg.src_label)
        ),
    );
    emit_mlir_optional_scf_if(
        tb,
        "%json_exc",
        &jg.on_exception,
        &jg.not_on_exception,
        MlirOpEmitLoc {
            loc: &jg.loc,
            pad,
            indent,
            loc_s,
        },
    );
}

/// Emits an `IrOp::Return` (`STOP RUN` / `GOBACK`) operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `mode` - Return mode.
/// * `code_label` - Optional return-code expression text.
/// * `loc` - Source location.
/// * `pad` - Leading spaces string.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
pub(super) fn emit_mlir_return_op(
    tb: &mut TrackedTextBuilder,
    mode: HirReturnMode,
    code_label: Option<&str>,
    loc: &IrSourceLoc,
    pad: &str,
    loc_s: &str,
) {
    let op_name = match mode {
        HirReturnMode::StopRun => "cobol.stop_run",
        HirReturnMode::Goback | HirReturnMode::ExitProgram => "cobol.goback",
    };
    let code_attr = code_label.map_or_else(String::new, |c| {
        format!(" {{code = \"{}\"}}", escape_mlir_str(c))
    });
    tb.push_tracked(loc, &format!("{pad}{op_name}{code_attr} {loc_s}"));
}

/// Emits an [`IrMoveOp`] operation (`cobol.move` or folded `cobol.const_store`) as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `mv` - `MOVE` payload.
/// * `pad` - Leading spaces string.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
pub(super) fn emit_mlir_move_op(
    tb: &mut TrackedTextBuilder,
    mv: &IrMoveOp,
    pad: &str,
    loc_s: &str,
) {
    let line = mv.folded_bytes.as_deref().map_or_else(
        || {
            format!(
                "{pad}cobol.move {{src = \"{}\", dst = \"{}\", offset = {} : i64, len = {} : i64}} {loc_s}",
                escape_mlir_str(&mv.src_label),
                escape_mlir_str(&mv.dst_label),
                mv.dst_offset,
                mv.dst_len
            )
        },
        |bytes| {
            format!(
                "{pad}cobol.const_store {{dst = \"{}\", offset = {} : i64, len = {} : i64, hex = \"{}\"}} {loc_s}",
                escape_mlir_str(&mv.dst_label),
                mv.dst_offset,
                mv.dst_len,
                format_hex_preview(bytes, 32)
            )
        },
    );
    tb.push_tracked(&mv.loc, &line);
}

/// Emits an `IrOp::Perform` operation (`cobol.perform_range` or promoted `func.call`) as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `start_name` - Start paragraph name.
/// * `end_name` - End paragraph name.
/// * `promoted_fn` - Optional promoted function symbol.
/// * `is_tail_call` - Whether promoted call sits in tail position.
/// * `mloc` - Source location and indentation context.
pub(super) fn emit_mlir_perform_op(
    tb: &mut TrackedTextBuilder,
    start_name: &str,
    end_name: &str,
    promoted_fn: Option<&str>,
    is_tail_call: bool,
    mloc: MlirOpEmitLoc<'_>,
) {
    let MlirOpEmitLoc {
        loc, pad, loc_s, ..
    } = mloc;
    let line = promoted_fn.map_or_else(
        || {
            format!(
                "{pad}cobol.perform_range {{start = \"{}\", thru = \"{}\"}} {loc_s}",
                escape_mlir_str(start_name),
                escape_mlir_str(end_name)
            )
        },
        |fn_sym| {
            let tail_attr = if is_tail_call {
                " {cobol.tail_call = true}"
            } else {
                ""
            };
            format!("{pad}func.call @{fn_sym}(){tail_attr} : () -> () {loc_s}")
        },
    );
    tb.push_tracked(loc, &line);
}

/// Emits a `DISPLAY` [`IrOp::Display`] operation as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `operands` - Lowered operand triples.
/// * `folded_text` - Optional constant-folded string.
/// * `device_code` - Output device selector (`0..=3`).
/// * `newline` - Whether advancing appends `\n`.
/// * `mloc` - Source location and indentation context.
pub(super) fn emit_mlir_display_op(
    tb: &mut TrackedTextBuilder,
    operands: &[(Option<DataItemId>, String, Option<String>)],
    folded_text: Option<&str>,
    device_code: i32,
    newline: bool,
    mloc: MlirOpEmitLoc<'_>,
) {
    let MlirOpEmitLoc {
        loc, pad, loc_s, ..
    } = mloc;
    let line = folded_text.map_or_else(
        || {
            let joined: Vec<&str> = operands.iter().map(|(_, s, _)| s.as_str()).collect();
            format!(
                "{pad}cobol.display {{operands = \"{}\", device = {device_code} : i32, newline = {newline}}} {loc_s}",
                escape_mlir_str(&joined.join(", "))
            )
        },
        |txt| {
            format!(
                "{pad}cobol.display {{const_text = \"{}\", device = {device_code} : i32}} {loc_s}",
                escape_mlir_str(txt)
            )
        },
    );
    tb.push_tracked(loc, &line);
}

/// Emits an [`IrArithOp`] node (including `FastDecimal` and `split64` ops) as MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `pad` - Leading spaces string.
/// * `indent` - Leading space count.
/// * `loc_s` - Formatted MLIR `loc(...)` tag.
pub(super) fn emit_mlir_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    pad: &str,
    indent: usize,
    loc_s: &str,
) {
    let dst_summary = format_target_list(&arith.targets);
    let rnd = arith
        .targets
        .first()
        .map_or("truncate", |t| rounding_label(t.rounding));
    match arith.fast_width {
        FastArithWidth::I64 | FastArithWidth::I128 => {
            let ty_s = if arith.fast_width == FastArithWidth::I64 {
                "i64"
            } else {
                "i128"
            };
            let arith_op = mlir_fast_arith_mnemonic(arith.op_kind);
            tb.push_tracked(
                &arith.loc,
                &format!(
                    "{pad}%fast_val = {arith_op} %lhs, %rhs {{cobol.expr = \"{}\", cobol.dst = \"{}\", cobol.rounded = \"{rnd}\"}} : {ty_s} {loc_s}",
                    escape_mlir_str(&arith.expr_label),
                    escape_mlir_str(&dst_summary)
                ),
            );
        }
        FastArithWidth::RuntimeDecimal => {
            tb.push_tracked(
                &arith.loc,
                &format!(
                    "{pad}cobol.arith {{op = \"{}\", expr = \"{}\", dst = \"{}\", rounded = \"{rnd}\"}} {loc_s}",
                    arith.op_kind,
                    escape_mlir_str(&arith.expr_label),
                    escape_mlir_str(&dst_summary)
                ),
            );
        }
    }
    if let Some(sp) = &arith.split64 {
        tb.push_tracked(
            &arith.loc,
            &format!(
                "{pad}%scaled_q = cobol.fast_div_pow10_split64 %fast_val {{pow10 = {} : i8, magic_mul = {:#x} : ui64, shift = {} : i8}} {loc_s}",
                sp.pow10_exp, sp.magic_mul, sp.post_shift
            ),
        );
    }
    emit_mlir_optional_scf_if(
        tb,
        "%size_error",
        &arith.on_size_error,
        &arith.not_on_size_error,
        MlirOpEmitLoc {
            loc: &arith.loc,
            pad,
            indent,
            loc_s,
        },
    );
}
