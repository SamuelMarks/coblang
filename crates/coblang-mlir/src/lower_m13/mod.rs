//! Milestone M13 (`>>TURN` directives, `SET LAST EXCEPTION TO OFF`, `RAISE`, `RESUME`,
//! `USE [GLOBAL] AFTER EXCEPTION CONDITION` declarative dispatch, NIST CCVS-85 `DB`
//! `DEBUG-ITEM` / `USE FOR DEBUGGING` hooks, and recursive frame save/restore) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

/// Submodule `exceptions_and_declaratives` of `lower_m13`.
mod exceptions_and_declaratives;
/// Submodule `profiling_and_trace` of `lower_m13`.
mod profiling_and_trace;

use crate::cfg_perform::PERFORM_STACK_STORAGE_BYTES;
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, finish_ok, keep_ok, keep_unit,
};
use crate::ops::{CobolFlowExitOp, RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::RootBackingKind;
use coblang_common::Result;
use coblang_hir::{
    HirCheckExceptionStmt, HirDebugCompileMode, HirDebugTraceStmt, HirEcDeclarativeRule,
    HirM13UnitSpec, HirRaiseStmt, HirRaiseTarget, HirRecursivity, HirResumeStmt, HirResumeTarget,
    HirSetTurnStmt, HirStorageSection, HirTurnMode, HirTurnTarget,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use self::exceptions_and_declaratives::{
    emit_debug_prepare_call, emit_debug_section_dispatch, emit_declarative_rule_chain,
    emit_post_check_resume_dispatch, lower_m13_rt_control_hook, resolve_span_file_and_line,
};
use self::profiling_and_trace::emit_m13_rt_op_call;

/// Emits recursive-frame state snapshots (`LOCAL-STORAGE`, `LINKAGE` pointer slots, and `@__cobol_pfm_stk_*`)
/// when `prog.recursivity == HirRecursivity::Recursive` (`RECURSIVE` programs and `FUNCTION-ID` UDFs).
///
/// # Arguments
///
/// * `canon_sym` - Canonical mangled symbol of the enclosing unit.
/// * `block` - Entry block of `ProgramEntry`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn emit_m13_recursive_prologue<'ctx, 'b, 'e: 'b>(
    canon_sym: &str,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if prog_ctx.prog.recursivity != HirRecursivity::Recursive {
        return Ok(());
    }
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13RecFrameBegin,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );

    for root in &prog_ctx.storage.roots {
        let sec = prog_ctx
            .prog
            .data_items
            .get(root.root_id.as_u32() as usize)
            .map(|it| it.section);
        if root.backing == RootBackingKind::IndirectBasePointer {
            let ptr = emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc);
            let eight = emit_i64(8, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M13RecFrameSave,
                &[ptr, eight],
                block,
                prog_ctx,
                state,
                loc,
            );
            if sec == Some(HirStorageSection::LocalStorage) {
                let raw = state.ctx.raw();
                let ptr_ty = llvm_ptr_type(state.ctx);
                let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
                let sz_i64 = emit_i64(
                    i64::from(root.byte_size.max(1)),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                let fresh_buf = append_val(
                    prog_ctx.entry_block,
                    llvm::alloca(
                        raw,
                        sz_i64,
                        ptr_ty,
                        loc,
                        llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                    ),
                    prog_ctx.fallback_val,
                );
                let _ignored = block.append_operation(llvm::store(
                    raw,
                    fresh_buf,
                    ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
                keep_unit(
                    crate::lower_m11::apply_based_root_value_image(
                        fresh_buf, root, block, prog_ctx, state, loc,
                    ),
                    state,
                );
            }
        }
    }

    if !prog_ctx.prog.procedures.is_empty() {
        let (pfm_sym, pfm_bytes) = match prog_ctx.prog.perform_style {
            coblang_hir::HirPerformStyle::IsoStack => (
                format!("__cobol_pfm_stk_{canon_sym}"),
                PERFORM_STACK_STORAGE_BYTES,
            ),
            coblang_hir::HirPerformStyle::OsVsContinuation => {
                let n = u32::try_from(prog_ctx.prog.procedures.len())
                    .unwrap_or(1)
                    .max(1);
                (
                    format!("__cobol_pfm_slots_{canon_sym}"),
                    n.saturating_mul(4),
                )
            }
        };
        let pfm_ptr = emit_storage_ptr(&pfm_sym, 0, pfm_bytes, block, prog_ctx, state, loc);
        let pfm_len = emit_i64(i64::from(pfm_bytes), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13RecFrameSave,
            &[pfm_ptr, pfm_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }

    finish_ok((), state)
}

/// Arms the current statement's ISO `"<unit>; <proc>; <line>"` location before an `ON SIZE ERROR`
/// arithmetic statement so `FUNCTION EXCEPTION-LOCATION` inside the `ON SIZE ERROR` handler sees it.
///
/// # Arguments
///
/// * `verb` - COBOL verb name (`"COMPUTE"`, `"DIVIDE"`, etc.).
/// * `span` - Statement source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_arm_stmt_location<'ctx, 'b, 'e: 'b>(
    verb: &str,
    span: coblang_common::SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let unit_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let (file_base, line_no) =
        state
            .source_map
            .resolve_span(span)
            .map_or((String::new(), 1), |r| {
                let base = std::path::Path::new(&r.file_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&r.file_path)
                    .to_owned();
                (base, r.line.get())
            });
    let proc_lbl = prog_ctx.active_proc_label.as_deref().unwrap_or("");
    let iso_loc = format!("{unit_orig}; {proc_lbl}; {line_no}\t{file_base}");
    let (lp, ll) = emit_const_slice(iso_loc.as_bytes(), block, prog_ctx, state, loc);
    let (vp, vl) = emit_const_slice(verb.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13SetStmtLoc,
        &[lp, ll, vp, vl],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Lowers `HirStmt::SetTurn` (`>>TURN ec-name ... CHECKING {ON [WITH LOCATION] | OFF}`).
///
/// # Arguments
///
/// * `spec` - `>>TURN` statement payload.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_set_turn_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirSetTurnStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let mode_code = match spec.mode {
        HirTurnMode::Off => 0,
        HirTurnMode::On => 1,
        HirTurnMode::OnWithLocation => 2,
    };
    let mode_v = emit_i32(mode_code, block, prog_ctx, state, loc);
    match &spec.target {
        HirTurnTarget::All => {
            let zero = emit_i32(0, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::M13SetTurn,
                &[zero, mode_v],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        HirTurnTarget::Codes(codes) => {
            for &c in codes {
                let cv = emit_i32(i32::from(c), block, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::M13SetTurn,
                    &[cv, mode_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
        }
        HirTurnTarget::FileScoped { codes, file_names } => {
            let mut joined = file_names.join("\t").into_bytes();
            joined.push(0);
            let (fn_ptr, _) = emit_const_slice(&joined, block, prog_ctx, state, loc);
            let sel_stage = emit_i64(-11, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::GetCallParam,
                &[sel_stage, fn_ptr],
                block,
                prog_ctx,
                state,
                loc,
            );
            for &c in codes {
                let cv = emit_i32(i32::from(c), block, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::M13SetTurn,
                    &[cv, mode_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            let null_ptr = crate::lower_m14::emit_null_ptr(block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::GetCallParam,
                &[sel_stage, null_ptr],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    finish_ok((), state)
}

/// Lowers `HirStmt::SetLastExceptionOff` (`SET LAST EXCEPTION TO OFF`).
///
/// # Arguments
///
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_set_last_exception_off<'ctx, 'b, 'e: 'b>(
    span: coblang_common::SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13LastExceptionOff,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirStmt::Raise` (`RAISE [EXCEPTION ec-name]`).
///
/// # Arguments
///
/// * `spec` - `RAISE` statement payload.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_raise_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirRaiseStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let abi_id = match spec.target {
        HirRaiseTarget::LastException => 0,
        HirRaiseTarget::EcCode(c) => i32::from(c),
    };
    let id_v = emit_i32(abi_id, block, prog_ctx, state, loc);
    let loc_txt = state
        .interner
        .resolve_original(spec.location_sym)
        .unwrap_or("");
    let stmt_txt = state
        .interner
        .resolve_original(spec.statement_sym)
        .unwrap_or("RAISE");
    let (lp, ll) = emit_const_slice(loc_txt.as_bytes(), block, prog_ctx, state, loc);
    let (sp, sl) = emit_const_slice(stmt_txt.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13Raise,
        &[id_v, lp, ll, sp, sl],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirStmt::Resume` (`RESUME [AT NEXT STATEMENT | AT proc-name]`), recording the target
/// and immediately exiting the enclosing declarative section via `cobol.flow_exit("section")`.
///
/// # Arguments
///
/// * `spec` - `RESUME` statement payload.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_resume_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirResumeStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (kind, pid) = match spec.target {
        HirResumeTarget::NextStatement => (0, -1),
        HirResumeTarget::Procedure(p) => (1, i32::try_from(p.as_u32()).unwrap_or(0)),
    };
    let kv = emit_i32(kind, block, prog_ctx, state, loc);
    let pv = emit_i32(pid, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13SetResume,
        &[kv, pv],
        block,
        prog_ctx,
        state,
        loc,
    );
    let section_end = match prog_ctx.body_ctx {
        crate::lower_from_hir::BodyExecContext::Paragraph { section_end, .. } => section_end,
        crate::lower_from_hir::BodyExecContext::ProgramEntry
        | crate::lower_from_hir::BodyExecContext::EntryHelper => 0,
    };
    let exit_op = crate::ops::unwrap_built_op(
        CobolFlowExitOp {
            exit_kind: "section",
            section_end,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(exit_op);
    finish_ok((), state)
}

/// Lowers `HirStmt::CheckException` by polling `coblang_rt_m13_take_pending_ec`.
///
/// Routes any raised enabled `EC-*` condition to the highest-priority `USE [GLOBAL] AFTER EXCEPTION`
/// declarative (with `RESUME NEXT STATEMENT` / `RESUME AT proc-name` / fatal unhandled check).
///
/// # Arguments
///
/// * `spec` - Post-statement exception check payload.
/// * `m13_unit` - Optional unit-level M13 declarative & debug metadata.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_check_exception_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirCheckExceptionStmt,
    m13_unit: Option<&HirM13UnitSpec>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();

    let loc_txt = state
        .interner
        .resolve_original(spec.location_sym)
        .unwrap_or("");
    let stmt_txt = state
        .interner
        .resolve_original(spec.statement_sym)
        .unwrap_or("");
    let (lp, ll) = emit_const_slice(loc_txt.as_bytes(), block, prog_ctx, state, loc);
    let (sp, sl) = emit_const_slice(stmt_txt.as_bytes(), block, prog_ctx, state, loc);
    let ec_id = emit_rt_call(
        RtDispatchTarget::M13TakePendingEc,
        &[lp, ll, sp, sl],
        block,
        prog_ctx,
        state,
        loc,
    );

    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let has_ec = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, ec_id, zero_32, loc),
        prog_ctx.fallback_val,
    );

    // Allocate a `resume_sel: i32` slot (`0` = continue, `-1` = fatal exit(1), `>= 1` = `pid + 1`).
    let ptr_ty = llvm_ptr_type(state.ctx);
    let one_64 = emit_i64(1, prog_ctx.entry_block, prog_ctx, state, loc);
    let resume_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i32_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ignored = block.append_operation(llvm::store(
        raw,
        zero_32,
        resume_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let rules = m13_unit.map_or(&[][..], |u| u.ec_declaratives.as_slice());
    let chain = DeclChainSpec {
        rules,
        ec_id,
        resume_slot,
    };
    keep_unit(
        emit_declarative_rule_chain(0, &chain, &then_blk, prog_ctx, state, loc),
        state,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(has_ec, &[], then_reg, else_reg, loc));

    emit_post_check_resume_dispatch(resume_slot, zero_32, block, prog_ctx, state, loc);
    finish_ok((), state)
}

/// Shared declarative-dispatch inputs carried across a recursive `scf.if` rule chain.
struct DeclChainSpec<'a, 'ctx, 'v> {
    /// Ordered `HirEcDeclarativeRule` candidates for the active unit.
    rules: &'a [HirEcDeclarativeRule],
    /// Raised `ExceptionCode::to_abi_id()` SSA value.
    ec_id: Value<'ctx, 'v>,
    /// Stack slot storing post-declarative `RESUME` disposition.
    resume_slot: Value<'ctx, 'v>,
}

/// Builds an `i1` predicate testing whether `ec_id` matches `rule.ec_codes` (`0` = `EC-ALL`)
/// or any `USE AFTER EXCEPTION OBJECT class-name` entry in `rule.oo_exception_classes`.
///
/// # Arguments
///
/// * `rule` - Lowered [`coblang_hir::HirEcDeclarativeRule`].
/// * `ec_id` - Raised `ExceptionCode::to_abi_id()` SSA value.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if class-name slice interning or OO hierarchy query emission fails.
pub(crate) fn emit_rule_ec_match<'ctx, 'b, 'e: 'b>(
    rule: &HirEcDeclarativeRule,
    ec_id: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    if rule.ec_codes.contains(&0) {
        return Ok(append_val(
            block,
            arith::constant(
                raw,
                melior::ir::attribute::IntegerAttribute::new(i1_ty, 1).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        ));
    }
    let mut acc = append_val(
        block,
        arith::constant(
            raw,
            melior::ir::attribute::IntegerAttribute::new(i1_ty, 0).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    for &c in &rule.ec_codes {
        let cv = emit_i32(i32::from(c), block, prog_ctx, state, loc);
        let eq = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Eq, ec_id, cv, loc),
            prog_ctx.fallback_val,
        );
        acc = append_val(block, arith::ori(acc, eq, loc), prog_ctx.fallback_val);
    }
    if !rule.oo_exception_classes.is_empty() {
        let oo_ec_v = emit_i32(
            i32::from(coblang_rt_core::exceptions::ExceptionCode::EcOoException.to_abi_id()),
            block,
            prog_ctx,
            state,
            loc,
        );
        let is_oo_ec = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Eq, ec_id, oo_ec_v, loc),
            prog_ctx.fallback_val,
        );
        let neg_one = emit_i32(-1, block, prog_ctx, state, loc);
        let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let (empty_ptr, empty_len) = emit_const_slice(&[], block, prog_ctx, state, loc);
        for cls_ext in &rule.oo_exception_classes {
            let (cls_ptr, cls_len) =
                emit_const_slice(cls_ext.as_bytes(), block, prog_ctx, state, loc);
            let rc = emit_rt_call(
                RtDispatchTarget::M20OoInvoke,
                &[neg_one, zero_64, cls_ptr, cls_len, empty_ptr, empty_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            let cls_ok = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Ne, rc, zero_32, loc),
                prog_ctx.fallback_val,
            );
            let both = append_val(
                block,
                arith::andi(is_oo_ec, cls_ok, loc),
                prog_ctx.fallback_val,
            );
            acc = append_val(block, arith::ori(acc, both, loc), prog_ctx.fallback_val);
        }
    }
    finish_ok(acc, state)
}

/// Lowers `HirStmt::DebugTrace` (NIST CCVS-85 `DB` `DEBUG-ITEM` population & `USE FOR DEBUGGING` dispatch).
///
/// # Arguments
///
/// * `spec` - Debug trace payload.
/// * `m13_unit` - Optional unit-level M13 metadata.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_debug_trace_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirDebugTraceStmt,
    m13_unit: Option<&HirM13UnitSpec>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    if let Some(rt_cmd) = spec.line_text.strip_prefix("__M13_RT__:") {
        return lower_m13_rt_control_hook(rt_cmd, spec, block, prog_ctx, state);
    }
    let Some(unit) = m13_unit else {
        return Ok(());
    };
    if unit.debugging_mode != HirDebugCompileMode::WithDebuggingMode {
        return Ok(());
    }
    let loc = state.loc_or_unknown(spec.span);

    if spec.name_text == "__SET_GOTO_LINE__" {
        let goto_ln = state
            .source_map
            .resolve_span(spec.span)
            .map_or(0, |sl| i32::try_from(sl.line.get()).unwrap_or(0));
        let flag = (goto_ln << 4) | 2;
        let flag_v = emit_i32(flag, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[flag_v],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }

    let Some(dbg_item_id) = unit.debug_item else {
        return Ok(());
    };
    let Some(Some(dbg_loc)) = prog_ctx.storage.items.get(dbg_item_id.as_u32() as usize) else {
        return Ok(());
    };

    let dbg_ptr = emit_storage_ptr(
        &dbg_loc.root_storage_sym,
        dbg_loc.base_byte_offset,
        dbg_loc.elem_byte_len.max(57),
        block,
        prog_ctx,
        state,
        loc,
    );
    let dbg_len = emit_i64(
        i64::from(dbg_loc.elem_byte_len.max(57)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let should_fire =
        emit_debug_prepare_call(spec, (dbg_ptr, dbg_len), block, prog_ctx, state, loc);
    emit_debug_section_dispatch(spec, should_fire, block, prog_ctx, state, loc);
    finish_ok((), state)
}

/// Resolved source origin and originating statement metadata for `__M13_RT__:*` hook lowering.
struct RtHookCtx<'a, 'ctx> {
    /// Originating `HirDebugTraceStmt` carrying `name_text`, `span`, and `contents`.
    spec: &'a HirDebugTraceStmt,
    /// Resolved source file basename.
    file_base: &'a str,
    /// Resolved 1-based source line number.
    line_num: i32,
    /// MLIR source location derived from `spec.span`.
    loc: Location<'ctx>,
}

/// Emits an inline `NOTE_EC` (`0x101`) runtime notification for `EC-ARGUMENT-FUNCTION` on zero-divisor `MOD`/`REM`.
///
/// # Arguments
///
/// * `location_sym` - Interned ISO `"<unit>; <proc>; <line>"` location symbol from `HirM12FunctionCall`.
/// * `span` - Call-site source span.
/// * `block` - Target insertion block (inside the `divisor == 0` guard branch).
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if source span resolution or MLIR op construction fails.
pub(crate) fn emit_note_ec_argument_function<'ctx, 'b, 'e: 'b>(
    location_sym: coblang_common::SymbolId,
    span: coblang_common::SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (file_base, line_num) = keep_ok(
        resolve_span_file_and_line(span, state),
        (String::new(), 0),
        state,
    );
    let loc_txt = state.interner.resolve_original(location_sym).unwrap_or("");
    let loc_payload = format!("{loc_txt}\tFUNCTION");
    let ec_id =
        i64::from(coblang_rt_core::exceptions::ExceptionCode::EcArgumentFunction.to_abi_id());
    emit_m13_rt_op_call(
        &RtOpCallSpec {
            op_code: 0x101,
            line_num,
            name_str: &file_base,
            regs: [ec_id, 0, 0],
            cont_str: &loc_payload,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits cold-branch `ON SIZE ERROR` exception metadata (`EC-SIZE-ZERO-DIVIDE`, `EC-SIZE-TRUNCATION`,
///
/// or `EC-SIZE-OVERFLOW` + ISO `"<unit>; <proc>; <line>"` location) when an inline fast-path arithmetic
/// statement triggers its `ON SIZE ERROR` handler.
///
/// # Arguments
///
/// * `ec_flags` - `(div_zero_i1, proh_err_i1)` boolean cause flags evaluated prior to `scf.if`.
/// * `span` - Arithmetic statement source span.
/// * `block` - Cold `then_blk` (`SIZE ERROR` active) insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if source span resolution or MLIR op construction fails.
pub(crate) fn emit_note_ec_size_error<'ctx, 'b, 'e: 'b>(
    ec_flags: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    span: coblang_common::SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (div_zero_i1, proh_err_i1) = ec_flags;
    let ptr_ty = llvm_ptr_type(state.ctx);
    let unit_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("MAIN");
    let (file_base, line_num) = keep_ok(
        resolve_span_file_and_line(span, state),
        (String::new(), 0),
        state,
    );
    let proc_lbl = prog_ctx.active_proc_label.as_deref().unwrap_or("");
    let loc_payload = format!("{unit_orig}; {proc_lbl}; {line_num}\tCOMPUTE");

    let ov_id = emit_i64(
        i64::from(coblang_rt_core::exceptions::ExceptionCode::EcSizeOverflow.to_abi_id()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let tr_id = emit_i64(
        i64::from(coblang_rt_core::exceptions::ExceptionCode::EcSizeTruncation.to_abi_id()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let zd_id = emit_i64(
        i64::from(coblang_rt_core::exceptions::ExceptionCode::EcSizeZeroDivide.to_abi_id()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let tr_or_ov = append_val(
        block,
        arith::select(proh_err_i1, tr_id, ov_id, loc),
        prog_ctx.fallback_val,
    );
    let ec_id = append_val(
        block,
        arith::select(div_zero_i1, zd_id, tr_or_ov, loc),
        prog_ctx.fallback_val,
    );

    let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);
    let line_v = emit_i32(line_num, block, prog_ctx, state, loc);
    let op_v = emit_i32(0x101, block, prog_ctx, state, loc);
    let (np, nl) = emit_const_slice(file_base.as_bytes(), block, prog_ctx, state, loc);
    let (cp, cl) = emit_const_slice(loc_payload.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            null_p, zero_64, line_v, np, nl, op_v, ec_id, one_64, zero_64, cp, cl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Multiplexed `0x1xx` runtime control call payload for `RtDispatchTarget::M13DebugPrepare`.
struct RtOpCallSpec<'a> {
    /// Multiplexed `0x1xx` runtime control opcode.
    op_code: i32,
    /// 1-based source line number (`0` when line-independent).
    line_num: i32,
    /// Primary UTF-8 module or file metadata slice.
    name_str: &'a str,
    /// Three auxiliary 64-bit integer register operands `[s1, s2, s3]`.
    regs: [i64; 3],
    /// Secondary UTF-8 payload slice.
    cont_str: &'a str,
}

/// Emits a `-fprof` (`PROF:LEAVE:0:1`) hook on implicit program fallthrough when the active module
/// frame is still at the top of the profiler stack (`run_misc/0218` & `0219`).
///
/// # Arguments
///
/// * `span` - Program or alternate-entry [`coblang_common::SourceSpan`].
/// * `block` - Program entry block right before the implicit fallthrough `CobolGobackOp`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR constant or dispatch emission fails.
pub(crate) fn emit_implicit_fallthrough_debug_epilogue<'ctx, 'b, 'e: 'b>(
    span: coblang_common::SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let is_prof_stmt = |st: &coblang_hir::HirStmt| {
        matches!(
            st,
            coblang_hir::HirStmt::DebugTrace(dt) if dt.line_text.starts_with("__M13_RT__:PROF:")
        )
    };
    let has_prof = prog_ctx
        .prog
        .entry_statements
        .iter()
        .chain(
            prog_ctx
                .prog
                .procedures
                .iter()
                .flat_map(|p| p.statements.iter()),
        )
        .any(is_prof_stmt);
    if !has_prof {
        return finish_ok((), state);
    }
    let (file_path, _) = crate::lower_from_hir::resolve_span_or_unknown(span, state.source_map);
    let file_base = std::path::Path::new(&file_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&file_path)
        .to_owned();
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog")
        .to_owned();
    let mod_and_file = format!("{mod_orig}\t{file_base}");
    emit_m13_rt_op_call(
        &RtOpCallSpec {
            op_code: 0x104,
            line_num: 0,
            name_str: &mod_and_file,
            regs: [0, 0, 3],
            cont_str: "\t\t",
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}
