//! Cohesive `llvm_ir_printer` submodule for `ir_showcase`.

use super::mlir_printer::emit_mlir_ops;
use super::native_asm_printer::{
    escape_mlir_str, format_llvm_byte_string, format_wat_byte_string, llvm_fast_arith_mnemonic,
    op_loc, pack_first_u64_le,
};
use super::{
    FastArithWidth, IrArithOp, IrJsonGenerateOp, IrLineRange, IrMoveOp, IrOp, IrSourceLoc,
    ProgramSlabPlan, ShowcaseAsmTarget, ShowcaseIrProgram, SlabSectionKind, TrackedTextBuilder,
    WASM_WS_BASE_OFFSET, split_data_and_bss_tail,
};
use coblang_common::{ColumnNumber, LineNumber, OptimizationLevel};
use coblang_hir::HirReturnMode;
use std::collections::BTreeMap;

/// Source provenance and indentation context for emitting one showcase MLIR operation.
#[derive(Clone, Copy)]
pub(super) struct MlirOpEmitLoc<'a> {
    /// Source location attached to emitted lines.
    pub(super) loc: &'a IrSourceLoc,
    /// Leading indentation spaces string.
    pub(super) pad: &'a str,
    /// Leading indentation space count.
    pub(super) indent: usize,
    /// Formatted MLIR `loc(...)` suffix tag.
    pub(super) loc_s: &'a str,
}

/// Mutable SSA counter and `!dbg` metadata state for emitting one showcase LLVM IR operation.
pub(super) struct LlvmOpEmitState<'a> {
    /// Base `WORKING-STORAGE` pointer expression.
    pub(super) ws_base: &'a str,
    /// Monotonic SSA register counter.
    pub(super) ssa: &'a mut u32,
    /// Metadata node ID for `!dbg`.
    pub(super) dbg_id: u32,
    /// Accumulated `!DILocation` metadata entries.
    pub(super) dbg_nodes: &'a mut Vec<(u32, LineNumber, ColumnNumber)>,
}

impl<'a> LlvmOpEmitState<'a> {
    /// Packs SSA counter and `!dbg` metadata state for one LLVM IR emitter call.
    ///
    /// # Arguments
    ///
    /// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
    /// * `ssa` - Monotonic SSA register counter.
    /// * `dbg_id` - Metadata node ID for `!dbg`.
    /// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
    pub(super) const fn new(
        ws_base: &'a str,
        ssa: &'a mut u32,
        dbg_id: u32,
        dbg_nodes: &'a mut Vec<(u32, LineNumber, ColumnNumber)>,
    ) -> Self {
        Self {
            ws_base,
            ssa,
            dbg_id,
            dbg_nodes,
        }
    }
}

/// Emits `IrOp::If` as `arith.cmpi` / `cobol.cmp` + `scf.if` MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `cond_label` - Formatted predicate label.
/// * `fast_cmp` - Whether promoted to `arith.cmpi`.
/// * `then_ops` - `THEN` operations.
/// * `else_ops` - `ELSE` operations.
/// * `mloc` - Source location and indentation context.
pub(super) fn emit_mlir_if_op(
    tb: &mut TrackedTextBuilder,
    cond_label: &str,
    fast_cmp: bool,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    mloc: MlirOpEmitLoc<'_>,
) {
    let MlirOpEmitLoc {
        loc,
        pad,
        indent,
        loc_s,
    } = mloc;
    let cmp_op = if fast_cmp { "arith.cmpi" } else { "cobol.cmp" };
    tb.push_tracked(
        loc,
        &format!(
            "{pad}%cond = {cmp_op} {{predicate = \"{}\"}} : i1 {loc_s}",
            escape_mlir_str(cond_label)
        ),
    );
    tb.push_tracked(loc, &format!("{pad}scf.if %cond {{"));
    emit_mlir_ops(tb, then_ops, indent + 2);
    if !else_ops.is_empty() {
        tb.push_tracked(loc, &format!("{pad}}} else {{"));
        emit_mlir_ops(tb, else_ops, indent + 2);
    }
    tb.push_tracked(loc, &format!("{pad}}} {loc_s}"));
}

/// Emits `IrOp::Loop` as structured `scf.while` MLIR text.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `test_before` - `true` for `WITH TEST BEFORE`.
/// * `until_label` - Formatted termination condition.
/// * `body_ops` - Loop body operations.
/// * `step_ops` - Cycle step operations.
/// * `mloc` - Source location and indentation context.
pub(super) fn emit_mlir_loop_op(
    tb: &mut TrackedTextBuilder,
    test_before: bool,
    until_label: &str,
    body_ops: &[IrOp],
    step_ops: &[IrOp],
    mloc: MlirOpEmitLoc<'_>,
) {
    let MlirOpEmitLoc {
        loc,
        pad,
        indent,
        loc_s,
    } = mloc;
    let mode_s = if test_before { "before" } else { "after" };
    tb.push_tracked(
        loc,
        &format!(
            "{pad}scf.while : () -> () attributes {{cobol.test = \"{mode_s}\", cobol.until = \"{}\"}} {{",
            escape_mlir_str(until_label)
        ),
    );
    tb.push_tracked(loc, &format!("{pad}  scf.condition(%keep_going)"));
    tb.push_tracked(loc, &format!("{pad}}} do {{"));
    emit_mlir_ops(tb, body_ops, indent + 2);
    emit_mlir_ops(tb, step_ops, indent + 2);
    tb.push_tracked(loc, &format!("{pad}  scf.yield"));
    tb.push_tracked(loc, &format!("{pad}}} {loc_s}"));
}

/// Emits an optional `scf.if <cond_ssa> { ... } else { ... }` handler block when `then_ops` or `else_ops` is non-empty.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `cond_ssa` - Condition SSA token (`"%size_error"`, `"%overflow"`, `"%json_exc"`).
/// * `then_ops` - Handler operations for `true`.
/// * `else_ops` - Handler operations for `false`.
/// * `mloc` - Enclosing source location and indentation context.
pub(super) fn emit_mlir_optional_scf_if(
    tb: &mut TrackedTextBuilder,
    cond_ssa: &str,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    mloc: MlirOpEmitLoc<'_>,
) {
    let MlirOpEmitLoc {
        loc,
        pad,
        indent,
        loc_s,
    } = mloc;
    if !then_ops.is_empty() || !else_ops.is_empty() {
        tb.push_tracked(loc, &format!("{pad}scf.if {cond_ssa} {{"));
        emit_mlir_ops(tb, then_ops, indent + 2);
        if !else_ops.is_empty() {
            tb.push_tracked(loc, &format!("{pad}}} else {{"));
            emit_mlir_ops(tb, else_ops, indent + 2);
        }
        tb.push_tracked(loc, &format!("{pad}}} {loc_s}"));
    }
}

/// Translates `ir_prog` and `slabs` into target-configured opaque-pointer LLVM IR (`.ll`).
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `asm_target` - Target architecture configuring `target triple` and `target datalayout`.
/// * `opt_level` - Active [`OptimizationLevel`].
pub(super) fn emit_llvm_ir_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    asm_target: ShowcaseAsmTarget,
    opt_level: OptimizationLevel,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    emit_llvm_header_and_globals(&mut tb, ir_prog, slabs, asm_target, opt_level);

    let ws_sym = format!("@ws_{}", slabs.symbol_stem);
    let mut ssa_id = 0_u32;
    let mut dbg_nodes: Vec<(u32, LineNumber, ColumnNumber)> = Vec::new();

    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(
                &blk.loc,
                &format!("define internal void @{fn_sym}(ptr nonnull %ws) {{"),
            );
            tb.push_untracked("entry:");
            emit_llvm_ops(&mut tb, &blk.ops, "%ws", &mut ssa_id, &mut dbg_nodes);
            tb.push_tracked(&blk.loc, "  ret void");
            tb.push_untracked("}");
            tb.push_untracked("");
        }
    }

    tb.push_tracked(
        &ir_prog.loc,
        &format!("define i32 @{}() {{", ir_prog.symbol_stem),
    );
    tb.push_untracked("entry:");
    emit_llvm_ops(
        &mut tb,
        &ir_prog.entry_ops,
        &ws_sym,
        &mut ssa_id,
        &mut dbg_nodes,
    );
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(&blk.loc, &format!("; paragraph {}", blk.cobol_name));
            emit_llvm_ops(&mut tb, &blk.ops, &ws_sym, &mut ssa_id, &mut dbg_nodes);
        }
    }
    tb.push_untracked("  ret i32 0");
    tb.push_untracked("}");

    emit_llvm_debug_metadata(&mut tb, ir_prog, &dbg_nodes);
    tb.finish()
}

/// Emits the LLVM IR module header, `@ws_*`/`@ls_*`/`@lk_*` globals (with `.bss` splits), and `@__coblang_rt_*` declarations.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `asm_target` - Target architecture.
/// * `opt_level` - Active [`OptimizationLevel`].
pub(super) fn emit_llvm_header_and_globals(
    tb: &mut TrackedTextBuilder,
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    asm_target: ShowcaseAsmTarget,
    opt_level: OptimizationLevel,
) {
    let (triple, datalayout) = asm_target.llvm_triple_and_datalayout();
    tb.push_untracked(&format!(
        "; ModuleID = '{}' ({})",
        ir_prog.program_name,
        opt_level.as_flag()
    ));
    tb.push_untracked(&format!(
        "source_filename = \"{}\"",
        escape_mlir_str(&ir_prog.loc.file)
    ));
    tb.push_untracked(&format!("target datalayout = \"{datalayout}\""));
    tb.push_untracked(&format!("target triple = \"{triple}\""));
    tb.push_untracked("");

    for slab in [
        SlabSectionKind::WorkingStorage,
        SlabSectionKind::LocalStorage,
        SlabSectionKind::Linkage,
    ] {
        let bytes = slabs.initial_bytes(slab);
        if !bytes.is_empty() {
            let (data_prefix, bss_tail) = split_data_and_bss_tail(bytes);
            if !data_prefix.is_empty() {
                tb.push_tracked(
                    &slabs.program_loc,
                    &format!(
                        "@{}_{} = internal global [{} x i8] c\"{}\", align 8",
                        slab.symbol_prefix(),
                        slabs.symbol_stem,
                        data_prefix.len(),
                        format_llvm_byte_string(data_prefix)
                    ),
                );
            }
            if bss_tail > 0 {
                tb.push_tracked(
                    &slabs.program_loc,
                    &format!(
                        "@{}_{}_bss = internal global [{} x i8] zeroinitializer, align 8",
                        slab.symbol_prefix(),
                        slabs.symbol_stem,
                        bss_tail
                    ),
                );
            }
        }
    }

    tb.push_untracked("");
    for decl in [
        "declare void @__coblang_rt_move(ptr, i64, ptr, i64)",
        "declare void @__coblang_rt_arith(ptr, i64, i32)",
        "declare void @__coblang_rt_display(ptr, i64, i32, i32)",
        "declare void @__coblang_rt_string(ptr, i64)",
        "declare void @__coblang_rt_unstring(ptr, i64)",
        "declare void @__coblang_rt_inspect(ptr, i64)",
        "declare void @__coblang_rt_json_generate(ptr, i64, ptr, i64)",
        "declare void @__coblang_rt_stop_run(i32)",
    ] {
        tb.push_untracked(decl);
    }
    tb.push_untracked("");
}

/// Emits `!DIFile`, `!DISubprogram`, and `!DILocation` metadata nodes at the end of an LLVM IR module.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ir_prog` - Lowered [`ShowcaseIrProgram`].
/// * `dbg_nodes` - Collected `(node_id, line, column)` entries.
pub(super) fn emit_llvm_debug_metadata(
    tb: &mut TrackedTextBuilder,
    ir_prog: &ShowcaseIrProgram,
    dbg_nodes: &[(u32, LineNumber, ColumnNumber)],
) {
    if !dbg_nodes.is_empty() {
        tb.push_untracked("");
        tb.push_untracked(&format!(
            "!0 = !DIFile(filename: \"{}\", directory: \".\")",
            escape_mlir_str(&ir_prog.loc.file)
        ));
        tb.push_untracked(&format!(
            "!1 = distinct !DISubprogram(name: \"{}\", file: !0, line: {})",
            escape_mlir_str(&ir_prog.program_name),
            ir_prog.loc.line.get()
        ));
        for &(id, ln, col) in dbg_nodes {
            tb.push_untracked(&format!(
                "!{id} = !DILocation(line: {}, column: {}, scope: !1)",
                ln.get(),
                col.get()
            ));
        }
    }
}

/// Allocates a `!dbg !<id>` metadata index for `loc`.
///
/// # Arguments
///
/// * `loc` - Operation [`IrSourceLoc`].
/// * `dbg_nodes` - Metadata table `(node_id, line, col)`.
pub(super) fn alloc_dbg_tag(
    loc: &IrSourceLoc,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) -> u32 {
    let id = u32::try_from(dbg_nodes.len())
        .unwrap_or(0)
        .saturating_add(2);
    dbg_nodes.push((id, loc.line, loc.column));
    id
}

/// Emits LLVM IR instructions for `ops` using opaque `ptr`, `i64`, and `i128` types.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Slice of lowered operations.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression (`"@ws_..."` or `"%ws"`).
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
pub(super) fn emit_llvm_ops(
    tb: &mut TrackedTextBuilder,
    ops: &[IrOp],
    ws_base: &str,
    ssa: &mut u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    for op in ops {
        emit_single_llvm_op(tb, op, ws_base, ssa, dbg_nodes);
    }
}

/// Emits one [`IrOp`] into LLVM IR instructions.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `op` - Lowered [`IrOp`].
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
pub(super) fn emit_single_llvm_op(
    tb: &mut TrackedTextBuilder,
    op: &IrOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    let loc = op_loc(op);
    let dbg_id = alloc_dbg_tag(loc, dbg_nodes);
    match op {
        IrOp::Move(mv) => emit_llvm_move_op(tb, mv, ws_base, ssa, dbg_id),
        IrOp::Arith(arith) => emit_llvm_arith_op(tb, arith, ws_base, ssa, dbg_id, dbg_nodes),
        IrOp::If {
            cond_label,
            then_ops,
            else_ops,
            ..
        } => emit_llvm_if_op(
            tb,
            loc,
            cond_label,
            then_ops,
            else_ops,
            LlvmOpEmitState::new(ws_base, ssa, dbg_id, dbg_nodes),
        ),
        IrOp::Loop {
            until_label,
            body_ops,
            step_ops,
            ..
        } => emit_llvm_loop_op(
            tb,
            loc,
            until_label,
            body_ops,
            step_ops,
            LlvmOpEmitState::new(ws_base, ssa, dbg_id, dbg_nodes),
        ),
        IrOp::Perform {
            start_name,
            end_name,
            promoted_fn,
            is_tail_call,
            ..
        } => {
            let line = promoted_fn.as_deref().map_or_else(
                || format!("  ; perform_range {start_name} thru {end_name} (!dbg !{dbg_id})"),
                |fn_sym| {
                    let prefix = if *is_tail_call { "tail call" } else { "call" };
                    format!("  {prefix} void @{fn_sym}(ptr {ws_base}), !dbg !{dbg_id}")
                },
            );
            tb.push_tracked(loc, &line);
        }
        IrOp::StringManip(sm) => {
            let (_, rt_fn) = sm.verb.ir_names();
            tb.push_tracked(
                loc,
                &format!("  call void @{rt_fn}(ptr {ws_base}, i64 0), !dbg !{dbg_id}"),
            );
            emit_llvm_ops(tb, &sm.on_overflow, ws_base, ssa, dbg_nodes);
            emit_llvm_ops(tb, &sm.not_on_overflow, ws_base, ssa, dbg_nodes);
        }
        IrOp::Display {
            device_code,
            newline,
            folded_text,
            ..
        } => {
            let adv = i32::from(*newline);
            let len = folded_text.as_ref().map_or(0, String::len);
            tb.push_tracked(
                loc,
                &format!(
                    "  call void @__coblang_rt_display(ptr {ws_base}, i64 {len}, i32 {device_code}, i32 {adv}), !dbg !{dbg_id}"
                ),
            );
        }
        IrOp::JsonGenerate(jg) => emit_llvm_json_gen_op(tb, jg, ws_base, ssa, dbg_id, dbg_nodes),
        IrOp::Return { mode, .. } => {
            let line = match mode {
                HirReturnMode::StopRun => {
                    format!("  call void @__coblang_rt_stop_run(i32 0), !dbg !{dbg_id}")
                }
                HirReturnMode::Goback | HirReturnMode::ExitProgram => {
                    format!("  ret i32 0, !dbg !{dbg_id}")
                }
            };
            tb.push_tracked(loc, &line);
        }
        IrOp::RuntimeDispatch {
            rt_symbol, detail, ..
        } => {
            tb.push_tracked(
                loc,
                &format!("  ; call @{rt_symbol} ({detail}) !dbg !{dbg_id}"),
            );
        }
    }
}

/// Emits an LLVM IR `MOVE` (`store i64` immediate or `@__coblang_rt_move` call).
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `mv` - `MOVE` payload.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - `!dbg` metadata ID.
pub(super) fn emit_llvm_move_op(
    tb: &mut TrackedTextBuilder,
    mv: &IrMoveOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
) {
    *ssa += 1;
    let ptr_reg = *ssa;
    tb.push_tracked(
        &mv.loc,
        &format!(
            "  %p{ptr_reg} = getelementptr inbounds i8, ptr {ws_base}, i64 {}, !dbg !{dbg_id}",
            mv.dst_offset
        ),
    );
    let store_line = mv.folded_bytes.as_deref().map_or_else(
        || {
            format!(
                "  call void @__coblang_rt_move(ptr {ws_base}, i64 0, ptr %p{ptr_reg}, i64 {}), !dbg !{dbg_id}",
                mv.dst_len
            )
        },
        |bytes| {
            let imm = pack_first_u64_le(bytes);
            format!(
                "  store i64 {imm}, ptr %p{ptr_reg}, align 1, !dbg !{dbg_id} ; folded {}B",
                mv.dst_len
            )
        },
    );
    tb.push_tracked(&mv.loc, &store_line);
}

/// Emits `IrOp::If` into LLVM IR basic blocks.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Source location.
/// * `cond_label` - Formatted predicate label.
/// * `then_ops` - `THEN` operations.
/// * `else_ops` - `ELSE` operations.
/// * `st` - Mutable SSA register and `!dbg` metadata state.
pub(super) fn emit_llvm_if_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    cond_label: &str,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    st: LlvmOpEmitState<'_>,
) {
    let LlvmOpEmitState {
        ws_base,
        ssa,
        dbg_id,
        dbg_nodes,
    } = st;
    *ssa += 1;
    let lbl = *ssa;
    tb.push_tracked(
        loc,
        &format!("  %cmp{lbl} = icmp ne i64 1, 0, !dbg !{dbg_id} ; {cond_label}"),
    );
    tb.push_tracked(
        loc,
        &format!("  br i1 %cmp{lbl}, label %then{lbl}, label %else{lbl}, !dbg !{dbg_id}"),
    );
    tb.push_tracked(loc, &format!("then{lbl}:"));
    emit_llvm_ops(tb, then_ops, ws_base, ssa, dbg_nodes);
    tb.push_tracked(loc, &format!("  br label %endif{lbl}"));
    tb.push_tracked(loc, &format!("else{lbl}:"));
    emit_llvm_ops(tb, else_ops, ws_base, ssa, dbg_nodes);
    tb.push_tracked(loc, &format!("  br label %endif{lbl}"));
    tb.push_tracked(loc, &format!("endif{lbl}:"));
}

/// Emits `IrOp::Loop` into LLVM IR basic blocks.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Source location.
/// * `until_label` - Formatted termination condition.
/// * `body_ops` - Loop body operations.
/// * `step_ops` - Cycle step operations.
/// * `st` - Mutable SSA register and `!dbg` metadata state.
pub(super) fn emit_llvm_loop_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    until_label: &str,
    body_ops: &[IrOp],
    step_ops: &[IrOp],
    st: LlvmOpEmitState<'_>,
) {
    let LlvmOpEmitState {
        ws_base,
        ssa,
        dbg_id,
        dbg_nodes,
    } = st;
    *ssa += 1;
    let lbl = *ssa;
    tb.push_tracked(loc, &format!("  br label %loop_hdr{lbl}, !dbg !{dbg_id}"));
    tb.push_tracked(loc, &format!("loop_hdr{lbl}: ; until {until_label}"));
    emit_llvm_ops(tb, body_ops, ws_base, ssa, dbg_nodes);
    emit_llvm_ops(tb, step_ops, ws_base, ssa, dbg_nodes);
    tb.push_tracked(loc, &format!("  br label %loop_exit{lbl}, !dbg !{dbg_id}"));
    tb.push_tracked(loc, &format!("loop_exit{lbl}:"));
}

/// Emits [`IrJsonGenerateOp`] into LLVM IR instructions.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `jg` - `JSON GENERATE` payload.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - Metadata node ID for `!dbg`.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
pub(super) fn emit_llvm_json_gen_op(
    tb: &mut TrackedTextBuilder,
    jg: &IrJsonGenerateOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    *ssa += 1;
    let r = *ssa;
    tb.push_tracked(
        &jg.loc,
        &format!(
            "  %jdst{r} = getelementptr inbounds i8, ptr {ws_base}, i64 {}, !dbg !{dbg_id}",
            jg.dst_offset
        ),
    );
    tb.push_tracked(
        &jg.loc,
        &format!(
            "  %jsrc{r} = getelementptr inbounds i8, ptr {ws_base}, i64 {}, !dbg !{dbg_id}",
            jg.src_offset
        ),
    );
    tb.push_tracked(
        &jg.loc,
        &format!(
            "  call void @__coblang_rt_json_generate(ptr %jdst{r}, i64 0, ptr %jsrc{r}, i64 0), !dbg !{dbg_id}"
        ),
    );
    emit_llvm_ops(tb, &jg.on_exception, ws_base, ssa, dbg_nodes);
    emit_llvm_ops(tb, &jg.not_on_exception, ws_base, ssa, dbg_nodes);
}

/// Emits LLVM IR SSA or runtime instructions for [`IrArithOp`].
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `ws_base` - Base `WORKING-STORAGE` pointer expression.
/// * `ssa` - Monotonic SSA register counter.
/// * `dbg_id` - Metadata node ID for `!dbg`.
/// * `dbg_nodes` - Accumulated `!DILocation` metadata entries.
pub(super) fn emit_llvm_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    ws_base: &str,
    ssa: &mut u32,
    dbg_id: u32,
    dbg_nodes: &mut Vec<(u32, LineNumber, ColumnNumber)>,
) {
    let dst_off = arith.targets.first().map_or(0, |t| t.offset);
    *ssa += 1;
    let r = *ssa;
    tb.push_tracked(
        &arith.loc,
        &format!(
            "  %p{r} = getelementptr inbounds i8, ptr {ws_base}, i64 {dst_off}, !dbg !{dbg_id}"
        ),
    );
    match arith.fast_width {
        FastArithWidth::I64 | FastArithWidth::I128 => {
            let ty_s = if arith.fast_width == FastArithWidth::I64 {
                "i64"
            } else {
                "i128"
            };
            let ll_op = llvm_fast_arith_mnemonic(arith.op_kind);
            tb.push_tracked(
                &arith.loc,
                &format!("  %v{r} = load {ty_s}, ptr %p{r}, align 1, !dbg !{dbg_id}"),
            );
            tb.push_tracked(
                &arith.loc,
                &format!("  %res{r} = {ll_op} {ty_s} %v{r}, 1, !dbg !{dbg_id}"),
            );
            if let Some(sp) = &arith.split64 {
                tb.push_tracked(
                    &arith.loc,
                    &format!(
                        "  %mul{r} = mul i128 sext ({ty_s} %res{r} to i128), {}, !dbg !{dbg_id} ; 10^{}",
                        sp.magic_mul, sp.pow10_exp
                    ),
                );
                tb.push_tracked(
                    &arith.loc,
                    &format!(
                        "  %q{r} = lshr i128 %mul{r}, {}, !dbg !{dbg_id}",
                        64_u16 + u16::from(sp.post_shift)
                    ),
                );
            }
            tb.push_tracked(
                &arith.loc,
                &format!("  store {ty_s} %res{r}, ptr %p{r}, align 1, !dbg !{dbg_id}"),
            );
        }
        FastArithWidth::RuntimeDecimal => {
            tb.push_tracked(
                &arith.loc,
                &format!(
                    "  call void @__coblang_rt_arith(ptr %p{r}, i64 {dst_off}, i32 0), !dbg !{dbg_id}"
                ),
            );
        }
    }
    emit_llvm_ops(tb, &arith.on_size_error, ws_base, ssa, dbg_nodes);
    emit_llvm_ops(tb, &arith.not_on_size_error, ws_base, ssa, dbg_nodes);
}

/// Formats `ir_prog` and `slabs` as a WebAssembly Text Format (`.wat`) module with `simd128`
/// BCD/zoned helpers, `return_call` promoted `PERFORM` functions, and WASI `fd_write` `DISPLAY`.
///
/// # Arguments
///
/// * `ir_prog` - Optimized [`ShowcaseIrProgram`].
/// * `slabs` - Data Division [`ProgramSlabPlan`].
/// * `stdout_payload` - Deterministic `DISPLAY` bytes emitted via `wasi_snapshot_preview1::fd_write`.
/// * `exit_code` - Program `RETURN-CODE`.
pub(super) fn emit_wat_showcase(
    ir_prog: &ShowcaseIrProgram,
    slabs: &ProgramSlabPlan,
    stdout_payload: &[u8],
    exit_code: i32,
) -> (String, BTreeMap<LineNumber, IrLineRange>) {
    let mut tb = TrackedTextBuilder::new();
    tb.push_untracked(&format!("(module ${}", ir_prog.symbol_stem));
    tb.push_untracked(
        "  (import \"wasi_snapshot_preview1\" \"fd_write\" (func $fd_write (param i32 i32 i32 i32) (result i32)))",
    );
    tb.push_untracked("  (memory (export \"memory\") 1 4)");

    let (ws_data, bss_tail) = split_data_and_bss_tail(&slabs.working_init);
    if !ws_data.is_empty() {
        tb.push_tracked(
            &slabs.program_loc,
            &format!(
                "  (data (i32.const {WASM_WS_BASE_OFFSET}) \"{}\") ;; WORKING-STORAGE (.bss tail = {bss_tail}B)",
                format_wat_byte_string(ws_data)
            ),
        );
    }
    let stdout_offset =
        WASM_WS_BASE_OFFSET.saturating_add(u32::try_from(ws_data.len()).unwrap_or(0));
    if !stdout_payload.is_empty() {
        tb.push_untracked(&format!(
            "  (data (i32.const {stdout_offset}) \"{}\")",
            format_wat_byte_string(stdout_payload)
        ));
    }

    tb.push_untracked("  (func $__cobol_simd128_zoned_to_bcd (param $ptr i32) (result v128)");
    tb.push_untracked("    (v128.and (v128.load (local.get $ptr)) (v128.const i8x16 15 15 15 15 15 15 15 15 15 15 15 15 15 15 15 15)))");

    for blk in &ir_prog.procedures {
        if let Some(fn_sym) = &blk.promoted_fn {
            tb.push_tracked(&blk.loc, &format!("  (func ${fn_sym}"));
            emit_wat_ops(&mut tb, &blk.ops, stdout_offset, stdout_payload.len());
            tb.push_tracked(&blk.loc, "  )");
        }
    }

    tb.push_tracked(
        &ir_prog.loc,
        &format!(
            "  (func ${} (export \"{}\") (result i32)",
            ir_prog.symbol_stem,
            escape_mlir_str(&ir_prog.program_name)
        ),
    );
    emit_wat_ops(
        &mut tb,
        &ir_prog.entry_ops,
        stdout_offset,
        stdout_payload.len(),
    );
    for blk in &ir_prog.procedures {
        if blk.promoted_fn.is_none() {
            tb.push_tracked(&blk.loc, &format!("    ;; paragraph {}", blk.cobol_name));
            emit_wat_ops(&mut tb, &blk.ops, stdout_offset, stdout_payload.len());
        }
    }
    tb.push_untracked(&format!("    (i32.const {exit_code})"));
    tb.push_untracked("  )");
    tb.push_untracked(&format!(
        "  (func $_start (export \"_start\") (drop (call ${})))",
        ir_prog.symbol_stem
    ));
    tb.push_untracked(")");
    tb.finish()
}

/// Emits indented `.wat` instructions for `ops` into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `ops` - Slice of lowered operations.
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
pub(super) fn emit_wat_ops(
    tb: &mut TrackedTextBuilder,
    ops: &[IrOp],
    stdout_off: u32,
    stdout_len: usize,
) {
    for op in ops {
        emit_single_wat_op(tb, op, stdout_off, stdout_len);
    }
}

/// Emits one [`IrOp`] as indented `.wat` S-expressions into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `op` - Lowered [`IrOp`].
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
pub(super) fn emit_single_wat_op(
    tb: &mut TrackedTextBuilder,
    op: &IrOp,
    stdout_off: u32,
    stdout_len: usize,
) {
    let loc = op_loc(op);
    match op {
        IrOp::Move(mv) => {
            let addr =
                WASM_WS_BASE_OFFSET.saturating_add(u32::try_from(mv.dst_offset).unwrap_or(0));
            let imm = mv.folded_bytes.as_deref().map_or(0, pack_first_u64_le);
            tb.push_tracked(
                loc,
                &format!(
                    "    (i64.store align=1 (i32.const {addr}) (i64.const {imm})) ;; MOVE -> {}",
                    mv.dst_label
                ),
            );
        }
        IrOp::Arith(arith) => emit_wat_arith_op(tb, arith, stdout_off, stdout_len),
        IrOp::If {
            cond_label,
            then_ops,
            else_ops,
            ..
        } => emit_wat_if_op(
            tb, loc, cond_label, then_ops, else_ops, stdout_off, stdout_len,
        ),
        IrOp::Loop {
            until_label,
            body_ops,
            step_ops,
            ..
        } => {
            tb.push_tracked(
                loc,
                &format!("    (block $exit (loop $lp ;; until {until_label}"),
            );
            emit_wat_ops(tb, body_ops, stdout_off, stdout_len);
            emit_wat_ops(tb, step_ops, stdout_off, stdout_len);
            tb.push_tracked(loc, "      (br $exit)))");
        }
        IrOp::Perform {
            start_name,
            end_name,
            promoted_fn,
            is_tail_call,
            ..
        } => {
            let line = promoted_fn.as_deref().map_or_else(
                || format!("    (nop) ;; perform {start_name} thru {end_name}"),
                |fn_sym| {
                    let call_kw = if *is_tail_call { "return_call" } else { "call" };
                    format!("    ({call_kw} ${fn_sym})")
                },
            );
            tb.push_tracked(loc, &line);
        }
        IrOp::Display { .. } => {
            tb.push_tracked(
                loc,
                &format!(
                    "    (i32.store (i32.const 0) (i32.const {stdout_off})) (i32.store (i32.const 4) (i32.const {stdout_len}))"
                ),
            );
            tb.push_tracked(
                loc,
                "    (drop (call $fd_write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)))",
            );
        }
        IrOp::StringManip(sm) => {
            let (mlir_op, _) = sm.verb.ir_names();
            tb.push_tracked(loc, &format!("    (nop) ;; {mlir_op}"));
            emit_wat_ops(tb, &sm.on_overflow, stdout_off, stdout_len);
            emit_wat_ops(tb, &sm.not_on_overflow, stdout_off, stdout_len);
        }
        IrOp::JsonGenerate(jg) => {
            tb.push_tracked(
                loc,
                &format!(
                    "    (nop) ;; json_generate {} -> {}",
                    jg.src_label, jg.dst_label
                ),
            );
            emit_wat_ops(tb, &jg.on_exception, stdout_off, stdout_len);
            emit_wat_ops(tb, &jg.not_on_exception, stdout_off, stdout_len);
        }
        IrOp::Return { .. } => tb.push_tracked(loc, "    (nop) ;; return"),
        IrOp::RuntimeDispatch { mlir_op, .. } => {
            tb.push_tracked(loc, &format!("    (nop) ;; {mlir_op}"));
        }
    }
}

/// Emits an `IrOp::If` as a `.wat` `(if ... (then ...) (else ...))` block.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `loc` - Source location.
/// * `cond_label` - Formatted predicate label.
/// * `then_ops` - `THEN` operations.
/// * `else_ops` - `ELSE` operations.
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
pub(super) fn emit_wat_if_op(
    tb: &mut TrackedTextBuilder,
    loc: &IrSourceLoc,
    cond_label: &str,
    then_ops: &[IrOp],
    else_ops: &[IrOp],
    stdout_off: u32,
    stdout_len: usize,
) {
    tb.push_tracked(loc, &format!("    (if (i32.const 1) ;; {cond_label}"));
    tb.push_tracked(loc, "      (then");
    emit_wat_ops(tb, then_ops, stdout_off, stdout_len);
    tb.push_tracked(loc, "      )");
    if !else_ops.is_empty() {
        tb.push_tracked(loc, "      (else");
        emit_wat_ops(tb, else_ops, stdout_off, stdout_len);
        tb.push_tracked(loc, "      )");
    }
    tb.push_tracked(loc, "    )");
}

/// Emits an [`IrArithOp`] as `.wat` S-expressions into `tb`.
///
/// # Arguments
///
/// * `tb` - Destination [`TrackedTextBuilder`].
/// * `arith` - Arithmetic payload.
/// * `stdout_off` - Linear-memory offset of pre-baked stdout data segment.
/// * `stdout_len` - Byte length of `stdout_off`.
pub(super) fn emit_wat_arith_op(
    tb: &mut TrackedTextBuilder,
    arith: &IrArithOp,
    stdout_off: u32,
    stdout_len: usize,
) {
    let dst_off = arith.targets.first().map_or(0, |t| t.offset);
    let addr = WASM_WS_BASE_OFFSET.saturating_add(u32::try_from(dst_off).unwrap_or(0));
    let wat_op = match arith.op_kind {
        "sub" => "i64.sub",
        "mul" => "i64.mul",
        "div" | "div_rem" => "i64.div_s",
        _ => "i64.add",
    };
    tb.push_tracked(
        &arith.loc,
        &format!(
            "    (i64.store align=1 (i32.const {addr}) ({wat_op} (i64.load align=1 (i32.const {addr})) (i64.const 1)))"
        ),
    );
    if let Some(sp) = &arith.split64 {
        tb.push_tracked(
            &arith.loc,
            &format!(
                "    ;; split64 pow10={} magic={:#x} shift={}",
                sp.pow10_exp, sp.magic_mul, sp.post_shift
            ),
        );
    }
    emit_wat_ops(tb, &arith.on_size_error, stdout_off, stdout_len);
    emit_wat_ops(tb, &arith.not_on_size_error, stdout_off, stdout_len);
}
