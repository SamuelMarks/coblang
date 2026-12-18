//! Milestone M13 (`>>TURN` directives, `SET LAST EXCEPTION TO OFF`, `RAISE`, `RESUME`,
//! `USE [GLOBAL] AFTER EXCEPTION CONDITION` declarative dispatch, NIST CCVS-85 `DB`
//! `DEBUG-ITEM` / `USE FOR DEBUGGING` hooks, and recursive frame save/restore) HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]

use coblang_common::Result;
use coblang_hir::{
    HirCheckExceptionStmt, HirDebugCompileMode, HirDebugContents, HirDebugTraceStmt,
    HirEcDeclarativeRule, HirM13UnitSpec, HirRaiseStmt, HirRaiseTarget, HirRecursivity,
    HirResumeStmt, HirResumeTarget, HirSetTurnStmt, HirStorageSection, HirTurnMode, HirTurnTarget,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::TypeAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Region, RegionLike, Type, Value};

use crate::cfg_perform::PERFORM_STACK_STORAGE_BYTES;
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
};
use crate::ops::{
    CobolFlowExitOp, CobolGotoOp, CobolPerformRangeOp, CobolStopRunOp, RtDispatchTarget,
    llvm_ptr_type,
};
use crate::storage_init::RootBackingKind;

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

/// Loads `resume_slot` outside `scf.if` so `GOBACK` propagation, fatal `CobolStopRunOp`, and
/// `RESUME AT proc-name` `CobolGotoOp` execute directly in the enclosing paragraph or entry block.
///
/// # Arguments
///
/// * `resume_slot` - Stack slot storing post-declarative `RESUME` disposition.
/// * `zero_32` - Constant `0_i32` SSA value in `block`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_post_check_resume_dispatch<'ctx, 'b, 'e: 'b>(
    resume_slot: Value<'ctx, 'b>,
    zero_32: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let resume_val = append_val(
        block,
        llvm::load(raw, resume_slot, i32_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    keep_unit(
        crate::lower_cobol2014::emit_raising_goback_if_propagated(
            resume_val, block, prog_ctx, state, loc,
        ),
        state,
    );
    let neg_one_32 = emit_i32(-1, block, prog_ctx, state, loc);
    let is_fatal = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, resume_val, neg_one_32, loc),
        prog_ctx.fallback_val,
    );
    let fat_then = Region::new();
    let fat_blk = fat_then.append_block(Block::new(&[]));
    let one_exit = emit_i32(1, &fat_blk, prog_ctx, state, loc);
    let stop_op = crate::ops::unwrap_built_op(
        CobolStopRunOp { status: one_exit }.build(state.ctx, loc),
        loc,
    );
    let _ignored = fat_blk.append_operation(stop_op);
    let _ignored = fat_blk.append_operation(scf::r#yield(&[], loc));
    let fat_else = Region::new();
    let fat_skip = fat_else.append_block(Block::new(&[]));
    let _ignored = fat_skip.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_fatal, &[], fat_then, fat_else, loc));

    // If `resume_val >= 1` (`RESUME AT proc-name`), jump via `CobolGotoOp`!
    let normal_count = prog_ctx.prog.fallthrough_limit_pid.map_or_else(
        || u32::try_from(prog_ctx.prog.procedures.len()).unwrap_or(0),
        coblang_common::ProcedureId::as_u32,
    );
    if normal_count > 0 {
        let is_goto = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Sgt, resume_val, zero_32, loc),
            prog_ctx.fallback_val,
        );
        let goto_then = Region::new();
        let goto_blk = goto_then.append_block(Block::new(&[]));
        let all_targets: Vec<i32> = (0..normal_count)
            .map(|p| i32::try_from(p).unwrap_or(0))
            .collect();
        let goto_op = crate::ops::unwrap_built_op(
            CobolGotoOp {
                targets: &all_targets,
                alter_slot_sym: "",
                selector: Some(resume_val),
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = goto_blk.append_operation(goto_op);
        let _ignored = goto_blk.append_operation(scf::r#yield(&[], loc));
        let goto_else = Region::new();
        let goto_skip = goto_else.append_block(Block::new(&[]));
        let _ignored = goto_skip.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_goto, &[], goto_then, goto_else, loc));
    }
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

/// Recursively emits prioritized `scf.if` dispatch across `chain.rules[idx..]`, falling back to
/// `coblang_rt_m13_check_fatal_unhandled` when no rule matches or declarative re-entrancy is active.
///
/// # Arguments
///
/// * `idx` - Current candidate rule index.
/// * `chain` - Shared `DeclChainSpec` holding candidate rules, `ec_id`, and `resume_slot`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if rule matching or unhandled fallback emission fails.
fn emit_declarative_rule_chain<'ctx, 'b, 'v: 'b, 'e: 'b>(
    idx: usize,
    chain: &DeclChainSpec<'_, 'ctx, 'v>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let Some(rule) = chain.rules.get(idx) else {
        if let Some(ref rspec) = prog_ctx.cobol2014.raising_spec {
            return crate::lower_cobol2014::emit_raising_unhandled_fallback(
                rspec,
                chain.ec_id,
                chain.resume_slot,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        let raw = state.ctx.raw();
        let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
        let should_abort = emit_rt_call(
            RtDispatchTarget::M13CheckFatalUnhandled,
            &[chain.ec_id, zero_32],
            block,
            prog_ctx,
            state,
            loc,
        );
        let abort_cond = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, should_abort, zero_32, loc),
            prog_ctx.fallback_val,
        );
        let neg_one = emit_i32(-1, block, prog_ctx, state, loc);
        let sel_v = append_val(
            block,
            arith::select(abort_cond, neg_one, zero_32, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            sel_v,
            chain.resume_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        return Ok(());
    };

    let matched = keep_ok(
        emit_rule_ec_match(rule, chain.ec_id, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let m_then = Region::new();
    let m_blk = m_then.append_block(Block::new(&[]));
    emit_matched_declarative_body(rule, chain, &m_blk, prog_ctx, state, loc);

    let m_else = Region::new();
    let next_rule_blk = m_else.append_block(Block::new(&[]));
    keep_unit(
        emit_declarative_rule_chain(idx + 1, chain, &next_rule_blk, prog_ctx, state, loc),
        state,
    );
    let _ignored = next_rule_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(matched, &[], m_then, m_else, loc));
    finish_ok((), state)
}

/// Emits the re-entrancy guard, declarative `CobolPerformRangeOp`, and `M13FinishDecl` disposition
/// store inside the matched `scf.if` branch for `rule`.
///
/// # Arguments
///
/// * `rule` - Matched `HirEcDeclarativeRule`.
/// * `chain` - Shared `DeclChainSpec` holding candidate rules, `ec_id`, and `resume_slot`.
/// * `m_blk` - Matched `then` block inside the rule-selection `scf.if`.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_matched_declarative_body<'ctx, 'b, 'v: 'b, 'e: 'b>(
    rule: &HirEcDeclarativeRule,
    chain: &DeclChainSpec<'_, 'ctx, 'v>,
    m_blk: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let entered = emit_rt_call(
        RtDispatchTarget::M13EnterDecl,
        &[],
        m_blk,
        prog_ctx,
        state,
        loc,
    );
    let one_32 = emit_i32(1, m_blk, prog_ctx, state, loc);
    let can_enter = append_val(
        m_blk,
        arith::cmpi(raw, CmpiPredicate::Eq, entered, one_32, loc),
        prog_ctx.fallback_val,
    );

    let enter_then = Region::new();
    let enter_blk = enter_then.append_block(Block::new(&[]));
    let target_prog_opt = if rule.target.owner_unit == prog_ctx.prog.id {
        None
    } else {
        state
            .program_symbols
            .get(&rule.target.owner_unit)
            .map(|(c, _)| c.clone())
    };
    let pfm_op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc: rule.target.proc_start.as_u32(),
            end_proc: rule.target.proc_end.as_u32(),
        }
        .build_with_target_prog(target_prog_opt.as_deref(), state.ctx, loc),
        loc,
    );
    let _ignored = enter_blk.append_operation(pfm_op);

    let fin_64 = emit_rt_call(
        RtDispatchTarget::M13FinishDecl,
        &[chain.ec_id],
        &enter_blk,
        prog_ctx,
        state,
        loc,
    );
    let fin_32 = append_val(
        &enter_blk,
        arith::trunci(fin_64, i32_ty, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = enter_blk.append_operation(llvm::store(
        raw,
        fin_32,
        chain.resume_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let _ignored = enter_blk.append_operation(scf::r#yield(&[], loc));

    let enter_else = Region::new();
    let reentrant_blk = enter_else.append_block(Block::new(&[]));
    // Re-entrant exception inside declarative: check fatal unhandled directly.
    keep_unit(
        emit_declarative_rule_chain(
            chain.rules.len(),
            chain,
            &reentrant_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = reentrant_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = m_blk.append_operation(scf::r#if(can_enter, &[], enter_then, enter_else, loc));
    let _ignored = m_blk.append_operation(scf::r#yield(&[], loc));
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

/// Evaluates `DEBUG-ITEM` line, name, subscripts, and `DEBUG-CONTENTS`, emitting `M13DebugPrepare`
/// and returning its `i32` firing flag.
///
/// # Arguments
///
/// * `spec` - Debug trace statement payload.
/// * `dbg_buf` - `(dbg_ptr, dbg_len)` SSA pointer and byte length for `DEBUG-ITEM`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_debug_prepare_call<'ctx, 'b, 'e: 'b>(
    spec: &HirDebugTraceStmt,
    dbg_buf: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (dbg_ptr, dbg_len) = dbg_buf;
    let (gnu_gate, raw_line_txt) = spec
        .line_text
        .strip_prefix("G:")
        .map_or((false, spec.line_text.as_str()), |rest| (true, rest));
    let line_num = if raw_line_txt.trim().is_empty() {
        state
            .source_map
            .resolve_span(spec.span)
            .map_or(0, |sl| i32::try_from(sl.line.get()).unwrap_or(0))
    } else {
        raw_line_txt.trim().parse::<i32>().unwrap_or(0)
    };
    let line_v = emit_i32(line_num, block, prog_ctx, state, loc);
    let (np, nl) = emit_const_slice(spec.name_text.as_bytes(), block, prog_ctx, state, loc);

    let raw_sub_cnt = i32::try_from(spec.subscripts.len().min(3)).unwrap_or(0);
    let allow_null_place = matches!(spec.contents, HirDebugContents::PlaceValue(_));
    let mut packed_sub_cnt = raw_sub_cnt;
    if gnu_gate {
        packed_sub_cnt |= 0x10;
    }
    if allow_null_place {
        packed_sub_cnt |= 0x20;
    }
    let sub_cnt = emit_i32(packed_sub_cnt, block, prog_ctx, state, loc);
    let s1 = if let Some(e) = spec.subscripts.first() {
        eval_expr_as_i64_ok(e, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };
    let s2 = if let Some(e) = spec.subscripts.get(1) {
        eval_expr_as_i64_ok(e, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };
    let s3 = if let Some(e) = spec.subscripts.get(2) {
        eval_expr_as_i64_ok(e, block, prog_ctx, state)
    } else {
        emit_i64(0, block, prog_ctx, state, loc)
    };

    let (cp, cl) = match &spec.contents {
        HirDebugContents::Spaces => emit_const_slice(b"", block, prog_ctx, state, loc),
        HirDebugContents::StaticText(txt) => {
            emit_const_slice(txt.as_bytes(), block, prog_ctx, state, loc)
        }
        HirDebugContents::PlaceValue(pl) => {
            let v =
                crate::lower_from_hir::lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
            (v.ptr, v.len_i64)
        }
    };

    emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            dbg_ptr, dbg_len, line_v, np, nl, sub_cnt, s1, s2, s3, cp, cl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits the conditional `scf.if` invoking the `USE FOR DEBUGGING` declarative section when
/// `should_fire == 1`.
///
/// # Arguments
///
/// * `spec` - Debug trace statement payload holding the target `spec.section` range.
/// * `should_fire` - Return code SSA value from `M13DebugPrepare`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_debug_section_dispatch<'ctx, 'b, 'e: 'b>(
    spec: &HirDebugTraceStmt,
    should_fire: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let one_32 = emit_i32(1, block, prog_ctx, state, loc);
    let cond = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, should_fire, one_32, loc),
        prog_ctx.fallback_val,
    );

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let pfm_op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc: spec.section.proc_start.as_u32(),
            end_proc: spec.section.proc_end.as_u32(),
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = then_blk.append_operation(pfm_op);
    let zero_32 = emit_i32(0, &then_blk, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13FinishDecl,
        &[zero_32],
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(cond, &[], then_reg, else_reg, loc));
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

/// Lowers `__M13_RT__:*` runtime control-flow, trace, and profiling hooks carried in `HirDebugTraceStmt`.
///
/// # Arguments
///
/// * `rt_cmd` - Command suffix following `"__M13_RT__:"`.
/// * `spec` - Originating `HirDebugTraceStmt`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
fn lower_m13_rt_control_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    spec: &HirDebugTraceStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let (file_base, mut line_num) = keep_ok(
        resolve_span_file_and_line(spec.span, state),
        (String::new(), 0),
        state,
    );
    if spec.name_text == "PROCEDURE DIVISION" {
        let total_lines = state
            .source_map
            .get_file(spec.span.file_id)
            .map_or(line_num, |file| {
                i32::try_from(file.line_count()).unwrap_or(line_num)
            });
        if line_num < total_lines {
            line_num = line_num.saturating_add(1);
        }
    }

    if rt_cmd == "IMP_GOBACK" {
        return emit_fatal_leaving_call(
            &file_base,
            line_num,
            &spec.name_text,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    if let Some(verb_str) = rt_cmd.strip_prefix("SYNC_IO:") {
        return lower_m13_sync_io_hook(verb_str, spec, line_num, block, prog_ctx, state, loc);
    }
    let hook = RtHookCtx {
        spec,
        file_base: &file_base,
        line_num,
        loc,
    };
    if let Some(rest) = rt_cmd.strip_prefix("NOTE_EC:") {
        return lower_m13_note_ec_hook(rest, &hook, block, prog_ctx, state);
    }
    if let Some(prof_rest) = rt_cmd.strip_prefix("PROF:") {
        return lower_m13_prof_hook(prof_rest, &hook, block, prog_ctx, state);
    }
    if let Some(trace_rest) = rt_cmd.strip_prefix("TRACE:") {
        return lower_m13_trace_hook(trace_rest, &hook, block, prog_ctx, state);
    }
    if rt_cmd.starts_with("DUMP:") || rt_cmd.starts_with("MEM:") {
        return lower_m13_dump_or_mem_hook(rt_cmd, &hook, block, prog_ctx, state);
    }
    if let Some(pid_str) = rt_cmd.strip_prefix("SEC_EXIT:")
        && let Ok(sec_end_u32) = pid_str.parse::<u32>()
        && !prog_ctx.prog.procedures.is_empty()
    {
        return lower_m13_sec_exit_hook(sec_end_u32, &hook, block, prog_ctx, state);
    }
    finish_ok((), state)
}

/// Lowers `SYNC_IO:<verb>` (`0x108`) post-I/O `FILE STATUS` to `LAST EXCEPTION` synchronization.
///
/// # Arguments
///
/// * `verb_str` - Canonical COBOL I/O verb name.
/// * `spec` - Originating [`HirDebugTraceStmt`].
/// * `line_num` - 1-based source line number.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view_allow_null`, `emit_rt_call` or a downstream fallible operation fails.
fn lower_m13_sync_io_hook<'ctx, 'b, 'e: 'b>(
    verb_str: &str,
    spec: &HirDebugTraceStmt,
    line_num: i32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let HirDebugContents::PlaceValue(ref st_pl) = spec.contents else {
        return Ok(());
    };
    let pv = crate::lower_from_hir::lower_place_view_allow_null_ok(st_pl, block, prog_ctx, state);
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let b0_i8 = append_val(
        block,
        llvm::load(raw, pv.ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let one_32 = emit_i32(1, block, prog_ctx, state, loc);
    let p1 = append_val(
        block,
        llvm::get_element_ptr_dynamic(raw, pv.ptr, &[one_32], i8_ty, ptr_ty, loc),
        prog_ctx.fallback_val,
    );
    let b1_i8 = append_val(
        block,
        llvm::load(raw, p1, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let s1_v = append_val(
        block,
        arith::extui(b0_i8, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let s2_v = append_val(
        block,
        arith::extui(b1_i8, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let (proc_lbl, file_name) = spec
        .name_text
        .split_once('\t')
        .unwrap_or(("", spec.name_text.as_str()));
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    let loc_payload = if proc_lbl.is_empty() {
        format!("{mod_orig}; ; {line_num}\t{verb_str}")
    } else {
        format!("{mod_orig}; {proc_lbl}; {line_num}\t{verb_str}")
    };
    let null_p = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
    let line_v = emit_i32(line_num, block, prog_ctx, state, loc);
    let op_v = emit_i32(0x108, block, prog_ctx, state, loc);
    let (np, nl) = emit_const_slice(file_name.as_bytes(), block, prog_ctx, state, loc);
    let (cp, cl) = emit_const_slice(loc_payload.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            null_p, zero_64, line_v, np, nl, op_v, s1_v, s2_v, zero_64, cp, cl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `NOTE_EC:<ec_id>:<verb>` (`0x101`) inline arithmetic `EC-SIZE-*` recording.
///
/// # Arguments
///
/// * `rest` - Suffix following `"NOTE_EC:"`.
/// * `hook` - Resolved `RtHookCtx` holding originating statement and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `emit_m13_rt_op_call` fails.
fn lower_m13_note_ec_hook<'ctx, 'b, 'e: 'b>(
    rest: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (ec_str, verb_str) = rest.split_once(':').unwrap_or((rest, "COMPUTE"));
    if let Ok(ec_id) = ec_str.parse::<i64>() {
        let mod_orig = state
            .interner
            .resolve_original(prog_ctx.prog.name)
            .unwrap_or("prog");
        let line_num = hook.line_num;
        let loc_payload = if hook.spec.name_text.is_empty() {
            format!("{mod_orig}; ; {line_num}\t{verb_str}")
        } else {
            format!(
                "{mod_orig}; {}; {line_num}\t{verb_str}",
                hook.spec.name_text
            )
        };
        keep_unit(
            emit_m13_rt_op_call(
                &RtOpCallSpec {
                    op_code: 0x101,
                    line_num,
                    name_str: hook.file_base,
                    regs: [ec_id, 0, 0],
                    cont_str: &loc_payload,
                },
                block,
                prog_ctx,
                state,
                hook.loc,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Resolves `(file_basename, line_number)` from `span` via `state.source_map`.
///
/// # Arguments
///
/// * `span` - Target [`coblang_common::SourceSpan`].
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `span` cannot be resolved in `state.source_map`.
fn resolve_span_file_and_line(
    span: coblang_common::SourceSpan,
    state: &ModuleLowerState<'_, '_>,
) -> Result<(String, i32)> {
    let (file_path, raw_line) =
        crate::lower_from_hir::resolve_span_or_unknown(span, state.source_map);
    let file_base = std::path::Path::new(&file_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_path)
        .to_owned();
    let line_num = i32::try_from(raw_line).unwrap_or(0);
    finish_ok((file_base, line_num), state)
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

/// Lowers `SEC_EXIT:<sec_end_u32>` (`-fsection-exit-check`) guard verification before `EXIT SECTION`.
///
/// # Arguments
///
/// * `sec_end_u32` - Inclusive end `ProcedureId` of the enclosing section.
/// * `hook` - Resolved `RtHookCtx` holding section name and diagnostic source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if storage pointer or fatal diagnostic emission fails.
fn lower_m13_sec_exit_hook<'ctx, 'b, 'e: 'b>(
    sec_end_u32: u32,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = hook.loc;
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let target_pid = i32::try_from(sec_end_u32).unwrap_or(0);
    let target_v = emit_i32(target_pid, block, prog_ctx, state, loc);
    let zero_32 = emit_i32(0, block, prog_ctx, state, loc);
    let is_armed = match prog_ctx.prog.perform_style {
        coblang_hir::HirPerformStyle::IsoStack => {
            let stk_sym = format!("__cobol_pfm_stk_{}", prog_ctx.canon_sym);
            let base = emit_storage_ptr(
                &stk_sym,
                0,
                PERFORM_STACK_STORAGE_BYTES,
                block,
                prog_ctx,
                state,
                loc,
            );
            let sp = append_val(
                block,
                llvm::load(raw, base, i32_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            let has_frame = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Sgt, sp, zero_32, loc),
                prog_ctx.fallback_val,
            );
            let safe_sp = append_val(block, arith::maxsi(sp, zero_32, loc), prog_ctx.fallback_val);
            let top_ptr = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, base, &[safe_sp], i32_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let top_val = append_val(
                block,
                llvm::load(raw, top_ptr, i32_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            let eq_target = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Eq, top_val, target_v, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::andi(has_frame, eq_target, loc),
                prog_ctx.fallback_val,
            )
        }
        coblang_hir::HirPerformStyle::OsVsContinuation => {
            let n = u32::try_from(prog_ctx.prog.procedures.len())
                .unwrap_or(1)
                .max(1);
            let slots_sym = format!("__cobol_pfm_slots_{}", prog_ctx.canon_sym);
            let base = emit_storage_ptr(
                &slots_sym,
                0,
                n.saturating_mul(4),
                block,
                prog_ctx,
                state,
                loc,
            );
            let slot_ptr = append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, base, &[target_v], i32_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            );
            let cnt = append_val(
                block,
                llvm::load(raw, slot_ptr, i32_ty, loc, llvm::LoadStoreOptions::new()),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Sgt, cnt, zero_32, loc),
                prog_ctx.fallback_val,
            )
        }
    };

    emit_sec_exit_guard_if(is_armed, hook, block, prog_ctx, state);
    finish_ok((), state)
}

/// Emits the `scf.if` section-exit check firing `emit_fatal_leaving_call` when `is_armed` is false.
///
/// # Arguments
///
/// * `is_armed` - `i1` predicate indicating an active `PERFORM` frame covers the section.
/// * `hook` - Resolved `RtHookCtx` holding section name and diagnostic source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn emit_sec_exit_guard_if<'ctx, 'b, 'e: 'b>(
    is_armed: Value<'ctx, 'b>,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) {
    let loc = hook.loc;
    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));

    let err_reg = Region::new();
    let err_blk = err_reg.append_block(Block::new(&[]));
    keep_unit(
        emit_fatal_leaving_call(
            hook.file_base,
            hook.line_num,
            &hook.spec.name_text,
            &err_blk,
            prog_ctx,
            state,
            loc,
        ),
        state,
    );
    let _ignored = err_blk.append_operation(scf::r#yield(&[], loc));

    let _ignored = block.append_operation(scf::r#if(is_armed, &[], ok_reg, err_reg, loc));
}

/// Emits a fatal `libcob: <file>:<line>: error: code execution leaving <target>` call followed by `stop_run(1)`.
///
/// # Arguments
///
/// * `file_base` - Source file basename.
/// * `line_num` - 1-based source line number.
/// * `target_name` - Section name or `"PROCEDURE DIVISION"`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
fn emit_fatal_leaving_call<'ctx, 'b, 'e: 'b>(
    file_base: &str,
    line_num: i32,
    target_name: &str,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let null_p = append_val(
        block,
        llvm::zero(llvm_ptr_type(state.ctx), loc),
        prog_ctx.fallback_val,
    );
    let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
    let line_v = emit_i32(line_num, block, prog_ctx, state, loc);
    let (fp, fl) = emit_const_slice(file_base.as_bytes(), block, prog_ctx, state, loc);
    let (tp, tl) = emit_const_slice(target_name.as_bytes(), block, prog_ctx, state, loc);
    let op_v = emit_i32(0x100, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            null_p, zero_64, line_v, fp, fl, op_v, zero_64, zero_64, zero_64, tp, tl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let one_32 = emit_i32(1, block, prog_ctx, state, loc);
    let stop_op =
        crate::ops::unwrap_built_op(CobolStopRunOp { status: one_32 }.build(state.ctx, loc), loc);
    let _ignored = block.append_operation(stop_op);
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

/// Emits a multiplexed `0x1xx` runtime control call via `RtDispatchTarget::M13DebugPrepare`.
///
/// # Arguments
///
/// * `op` - Multiplexed `RtOpCallSpec` carrying opcode, line, slices, and register operands.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if constant slice or runtime call emission fails.
fn emit_m13_rt_op_call<'ctx, 'b, 'e: 'b>(
    op: &RtOpCallSpec<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let [s1, s2, s3] = op.regs;
    let null_p = append_val(
        block,
        llvm::zero(llvm_ptr_type(state.ctx), loc),
        prog_ctx.fallback_val,
    );
    let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
    let line_v = emit_i32(op.line_num, block, prog_ctx, state, loc);
    let op_v = emit_i32(op.op_code, block, prog_ctx, state, loc);
    let s1_v = emit_i64(s1, block, prog_ctx, state, loc);
    let s2_v = emit_i64(s2, block, prog_ctx, state, loc);
    let s3_v = emit_i64(s3, block, prog_ctx, state, loc);
    let (np, nl) = emit_const_slice(op.name_str.as_bytes(), block, prog_ctx, state, loc);
    let (cp, cl) = emit_const_slice(op.cont_str.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13DebugPrepare,
        &[
            null_p, zero_64, line_v, np, nl, op_v, s1_v, s2_v, s3_v, cp, cl,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Extracts the original case of a quoted `ENTRY "name"` / `ENTRY 'name'` literal on `span`'s line, if present.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - `ENTRY` statement source span.
/// * `payload` - Tab-separated `sec\tpar\tentry` payload string.
#[must_use]
fn preserve_quoted_entry_prof_payload(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    payload: &str,
) -> String {
    let line_txt = state
        .source_map
        .resolve_span(span)
        .ok()
        .and_then(|sl| {
            state
                .source_map
                .get_file(span.file_id)
                .ok()
                .and_then(|file| {
                    file.content()
                        .lines()
                        .nth(sl.line.get().saturating_sub(1) as usize)
                })
        })
        .unwrap_or("");
    let code = line_txt.get(6..).unwrap_or(line_txt).trim_start();
    let up = code.to_ascii_uppercase();
    if let Some(pos) = up.find("ENTRY") {
        let after = code.get(pos + 5..).unwrap_or("").trim_start();
        for q in ['"', '\''] {
            if let Some(rest_q) = after.strip_prefix(q)
                && let Some((lit, _)) = rest_q.split_once(q)
            {
                let mut parts = payload.splitn(3, '\t');
                let sec = parts.next().unwrap_or("");
                let par = parts.next().unwrap_or("");
                return format!("{sec}\t{par}\t{lit}");
            }
        }
    }
    String::from(payload)
}

/// Preserves quoted `ENTRY` literal case inside `payload` when `kind_id == 1`.
///
/// # Arguments
///
/// * `kind_id` - Profiling node kind code (`1` = `ENTRY`).
/// * `state` - Module lowering state.
/// * `span` - Hook source span.
/// * `payload` - Tab-separated profiling payload.
#[must_use]
fn resolve_prof_entry_payload(
    kind_id: i64,
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    payload: &str,
) -> String {
    if kind_id == 1 {
        preserve_quoted_entry_prof_payload(state, span, payload)
    } else {
        String::from(payload)
    }
}

/// Lowers `PROF:REG:<kind>`, `PROF:ENTER:<kind>`, `PROF:LEAVE:<kind>:<auto_flush>`, and `PROF:FLUSH`.
///
/// # Arguments
///
/// * `prof_rest` - Subcommand suffix following `"PROF:"`.
/// * `hook` - Resolved `RtHookCtx` holding payload, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if profiling runtime call emission fails.
fn lower_m13_prof_hook<'ctx, 'b, 'e: 'b>(
    prof_rest: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    let mod_and_file = format!("{mod_orig}\t{}", hook.file_base);
    let line_num = hook.line_num;
    if prof_rest == "FLUSH" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x105,
                line_num,
                name_str: &mod_and_file,
                regs: [1, 0, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if prof_rest == "ALT_FT" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x103,
                line_num,
                name_str: &mod_and_file,
                regs: [0, 9, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(kind_s) = prof_rest.strip_prefix("REG:")
        && let Ok(kind_id) = kind_s.parse::<i64>()
    {
        let eff_payload =
            resolve_prof_entry_payload(kind_id, state, hook.spec.span, &hook.spec.name_text);
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x102,
                line_num,
                name_str: &mod_and_file,
                regs: [i64::from(line_num), kind_id, 0],
                cont_str: &eff_payload,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    lower_m13_prof_enter_or_leave(prof_rest, &mod_and_file, hook, block, prog_ctx, state)
}

/// Lowers `PROF:ENTER:<kind>[:ALT]` (`0x103`) and `PROF:LEAVE:<kind>:<auto_flush>` (`0x104`).
///
/// # Arguments
///
/// * `prof_rest` - Subcommand suffix following `"PROF:"`.
/// * `mod_and_file` - Tab-joined `"<module>\t<file>"` identifier.
/// * `hook` - Resolved `RtHookCtx` holding payload, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if profiling runtime call emission fails.
fn lower_m13_prof_enter_or_leave<'ctx, 'b, 'e: 'b>(
    prof_rest: &str,
    mod_and_file: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let line_num = hook.line_num;
    let payload = hook.spec.name_text.as_str();
    if let Some(rest_e) = prof_rest.strip_prefix("ENTER:") {
        let (kind_s, alt_tag) = rest_e.split_once(':').unwrap_or((rest_e, ""));
        if let Ok(kind_id) = kind_s.parse::<i64>() {
            let decl_arg = if kind_id == 4 { i64::from(line_num) } else { 0 };
            let alt_flag = i64::from(alt_tag == "ALT");
            let eff_payload = resolve_prof_entry_payload(kind_id, state, hook.spec.span, payload);
            return emit_m13_rt_op_call(
                &RtOpCallSpec {
                    op_code: 0x103,
                    line_num,
                    name_str: mod_and_file,
                    regs: [decl_arg, kind_id, alt_flag],
                    cont_str: &eff_payload,
                },
                block,
                prog_ctx,
                state,
                hook.loc,
            );
        }
    }
    if let Some(rest_l) = prof_rest.strip_prefix("LEAVE:") {
        let (kind_s, flush_s) = rest_l.split_once(':').unwrap_or((rest_l, "0"));
        if let (Ok(kind_id), Ok(auto_fl)) = (kind_s.parse::<i64>(), flush_s.parse::<i64>()) {
            let decl_arg = if kind_id == 4 { i64::from(line_num) } else { 0 };
            return emit_m13_rt_op_call(
                &RtOpCallSpec {
                    op_code: 0x104,
                    line_num,
                    name_str: mod_and_file,
                    regs: [decl_arg, kind_id, auto_fl],
                    cont_str: payload,
                },
                block,
                prog_ctx,
                state,
                hook.loc,
            );
        }
    }
    finish_ok((), state)
}

/// Scans `state.source_map` up to `span.start` for `$SET TRACE` / `$SET NOTRACE` directives,
/// returning `Some(false)` when `$SET NOTRACE` is active.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Statement [`coblang_common::SourceSpan`].
#[must_use]
fn eval_source_set_trace_override(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
) -> Option<bool> {
    let src = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let end = (span.start.as_u32() as usize).min(src.len());
    let prefix = src.get(..end).unwrap_or(src);
    let mut state_opt = None;
    for line in prefix.lines() {
        let trimmed = line.get(6..).unwrap_or(line).trim_start();
        let rest_opt = trimmed
            .strip_prefix("$SET ")
            .or_else(|| trimmed.strip_prefix("$set "))
            .or_else(|| trimmed.strip_prefix("$Set "));
        if let Some(rest) = rest_opt {
            for tok in rest.split_whitespace() {
                let up = tok.trim_matches('.').to_ascii_uppercase();
                if up == "NOTRACE" {
                    state_opt = Some(false);
                } else if up == "TRACE" {
                    state_opt = Some(true);
                }
            }
        }
    }
    state_opt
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

/// Lowers `TRACE:TOGGLE:<mode>` (`0=RESET`, `1=READY`, `2=ENV_INIT`), `TRACE:EV:<kind>`,
/// and `TRACE:CONT:<emit_stmt>` (`READY TRACE`, `RESET TRACE`, `CONTINUE`).
///
/// # Arguments
///
/// * `trace_rest` - Subcommand suffix following `"TRACE:"`.
/// * `hook` - Resolved `RtHookCtx` holding traced label, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if trace runtime call emission fails.
fn lower_m13_trace_hook<'ctx, 'b, 'e: 'b>(
    trace_rest: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let span = hook.spec.span;
    let trace_sub = if let Some(rest) = trace_rest.strip_prefix("SET_") {
        if eval_source_set_trace_override(state, span) != Some(true) {
            return Ok(());
        }
        rest
    } else {
        if eval_source_set_trace_override(state, span) == Some(false) {
            return Ok(());
        }
        trace_rest
    };
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    let file_and_mod = format!("{}\t{mod_orig}", hook.file_base);
    if trace_sub == "MOD_ENTRY_DECL" {
        state.last_emitted_stmt_trace = None;
        let decl_line = resolve_end_declaratives_line(state, span, hook.line_num);
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x107,
                line_num: decl_line,
                name_str: &file_and_mod,
                regs: [0, 0, 0],
                cont_str: &hook.spec.name_text,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(stmt_flag_s) = trace_sub.strip_prefix("CONT:") {
        state.last_emitted_stmt_trace = None;
        return lower_m13_trace_cont_hook(
            stmt_flag_s == "1",
            &file_and_mod,
            hook,
            block,
            prog_ctx,
            state,
        );
    }
    lower_m13_trace_event_or_toggle(trace_sub, &file_and_mod, hook, block, prog_ctx, state)
}

/// Lowers `TRACE:TOGGLE:<mode>` (`0x106`), `TRACE:EV_CUR:<kind>` (`0x107`), and `TRACE:EV:<kind>`.
///
/// # Arguments
///
/// * `trace_sub` - Directive-resolved trace subcommand string.
/// * `file_and_mod` - Tab-joined `"<file>\t<module>"` string.
/// * `hook` - Resolved `RtHookCtx` holding traced label, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if trace runtime call emission fails.
fn lower_m13_trace_event_or_toggle<'ctx, 'b, 'e: 'b>(
    trace_sub: &str,
    file_and_mod: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let item_name = hook.spec.name_text.as_str();
    if let Some(mode_s) = trace_sub.strip_prefix("TOGGLE:")
        && let Ok(mode_id) = mode_s.parse::<i64>()
    {
        state.last_emitted_stmt_trace = None;
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x106,
                line_num: hook.line_num,
                name_str: file_and_mod,
                regs: [mode_id, 0, 0],
                cont_str: item_name,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(kind_s) = trace_sub.strip_prefix("EV_CUR:")
        && let Ok(kind_id) = kind_s.parse::<i64>()
    {
        state.last_emitted_stmt_trace = None;
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x107,
                line_num: 0,
                name_str: file_and_mod,
                regs: [kind_id, 0, 0],
                cont_str: item_name,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if let Some(kind_s) = trace_sub.strip_prefix("EV:")
        && let Ok(kind_id) = kind_s.parse::<i64>()
    {
        return lower_m13_trace_ev_hook(kind_id, file_and_mod, hook, block, prog_ctx, state);
    }
    finish_ok((), state)
}

/// Emits an `EV:<kind_id>` trace hook event with consecutive duplicate statement deduplication.
///
/// # Arguments
///
/// * `kind_id` - Trace event kind (`0`=entry, `1`=section, `2`=paragraph, `3`=statement).
/// * `file_and_mod` - Tab-joined `"<file>\t<module>"` string.
/// * `hook` - Resolved `RtHookCtx` holding traced construct name, span, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if MLIR emission fails.
fn lower_m13_trace_ev_hook<'ctx, 'b, 'e: 'b>(
    kind_id: i64,
    file_and_mod: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let item_name = hook.spec.name_text.as_str();
    let span = hook.spec.span;
    let line_num = hook.line_num;
    let w1_opt = if kind_id == 3 && matches!(item_name, "COMPUTE" | "MOVE") {
        let (w1, _) = extract_span_first_two_words(state, span);
        matches!(
            w1.as_str(),
            "ADD" | "SUBTRACT" | "MULTIPLY" | "DIVIDE" | "SET"
        )
        .then_some(w1)
    } else {
        None
    };
    let eff_item = w1_opt.as_deref().unwrap_or(item_name);
    let eff_line = if kind_id == 3 && item_name == "AT END" && span.len.as_u32() > 0 {
        resolve_at_end_clause_line(state, span, line_num)
    } else {
        line_num
    };
    if kind_id == 3 {
        let key = (span.file_id, eff_line, String::from(eff_item));
        if state.last_emitted_stmt_trace.as_ref() == Some(&key) {
            return finish_ok((), state);
        }
        state.last_emitted_stmt_trace = Some(key);
    } else {
        state.last_emitted_stmt_trace = None;
    }
    emit_m13_rt_op_call(
        &RtOpCallSpec {
            op_code: 0x107,
            line_num: eff_line,
            name_str: file_and_mod,
            regs: [kind_id, 0, 0],
            cont_str: eff_item,
        },
        block,
        prog_ctx,
        state,
        hook.loc,
    )
}

/// Scans forward from `span.start` in `state.source_map` for `END DECLARATIVES`, returning its 1-based line.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Anchor [`coblang_common::SourceSpan`] inside `DECLARATIVES`.
/// * `fallback_line` - Fallback 1-based line number if `END DECLARATIVES` is absent.
#[must_use]
fn resolve_end_declaratives_line(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    fallback_line: i32,
) -> i32 {
    let src = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let start = (span.start.as_u32() as usize).min(src.len());
    let tail_up = src.get(start..).unwrap_or("").to_ascii_uppercase();
    let mut scan_off = 0_usize;
    while let Some(rel) = tail_up.get(scan_off..).and_then(|s| s.find("END")) {
        let end_idx = scan_off + rel;
        let after_end = tail_up.get(end_idx + 3..).unwrap_or("");
        let trimmed = after_end.trim_start_matches([' ', '\t', '\r', '\n']);
        if after_end.len() != trimmed.len() && trimmed.starts_with("DECLARATIVES") {
            let abs = start + end_idx;
            let prefix = src.get(..abs).unwrap_or("");
            let line_1based = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
            return i32::try_from(line_1based).unwrap_or(fallback_line);
        }
        scan_off = end_idx + 3;
    }
    fallback_line
}

/// Finds the 1-based line number of the `AT END` (or bare `END`) header inside `span`.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Prefix [`coblang_common::SourceSpan`] of `SEARCH ... AT END` up to the first `AT END` statement.
/// * `fallback_line` - Default 1-based line number when `span` cannot be resolved in `source_map`.
#[must_use]
fn resolve_at_end_clause_line(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
    fallback_line: i32,
) -> i32 {
    let src = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let start = (span.start.as_u32() as usize).min(src.len());
    let end = start
        .saturating_add(span.len.as_u32() as usize)
        .min(src.len());
    let window = src.get(start..end).unwrap_or("");
    let up = window.to_ascii_uppercase();
    let rel_off = up.rfind("AT").or_else(|| up.rfind("END"));
    let Some(rel) = rel_off else {
        return fallback_line;
    };
    let abs = start.saturating_add(rel);
    let prefix = src.get(..abs).unwrap_or("");
    let line_1based = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    i32::try_from(line_1based).unwrap_or(fallback_line)
}

/// Lowers `TRACE:CONT:<emit_stmt>` (`READY TRACE`, `RESET TRACE`, `CONTINUE`).
///
/// # Arguments
///
/// * `emit_stmt` - Whether `-ftraceall` statement trace lines are also emitted.
/// * `file_and_mod` - Tab-separated `file_base` and `mod_orig`.
/// * `hook` - Resolved `RtHookCtx` holding statement span and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `emit_m13_rt_op_call` fails.
fn lower_m13_trace_cont_hook<'ctx, 'b, 'e: 'b>(
    emit_stmt: bool,
    file_and_mod: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (w1, w2) = extract_span_first_two_words(state, hook.spec.span);
    let toggle_opt = if w1 == "READY" && w2 == "TRACE" {
        Some((1_i64, "READY TRACE"))
    } else if w1 == "RESET" && w2 == "TRACE" {
        Some((0_i64, "RESET TRACE"))
    } else {
        None
    };
    if let Some((mode_id, label)) = toggle_opt {
        if emit_stmt {
            keep_unit(
                emit_m13_rt_op_call(
                    &RtOpCallSpec {
                        op_code: 0x107,
                        line_num: hook.line_num,
                        name_str: file_and_mod,
                        regs: [3, 0, 0],
                        cont_str: label,
                    },
                    block,
                    prog_ctx,
                    state,
                    hook.loc,
                ),
                state,
            );
        }
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x106,
                line_num: hook.line_num,
                name_str: file_and_mod,
                regs: [mode_id, 0, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if w1 == "CONTINUE" && emit_stmt {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x107,
                line_num: hook.line_num,
                name_str: file_and_mod,
                regs: [3, 0, 0],
                cont_str: "CONTINUE",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    finish_ok((), state)
}

/// Extracts the first two uppercase ASCII words starting at `span` inside `state.source_map`.
///
/// # Arguments
///
/// * `state` - Module lowering state holding `source_map`.
/// * `span` - Statement [`coblang_common::SourceSpan`].
#[must_use]
fn extract_span_first_two_words(
    state: &ModuleLowerState<'_, '_>,
    span: coblang_common::SourceSpan,
) -> (String, String) {
    let content = state
        .source_map
        .get_file(span.file_id)
        .map_or("", coblang_diag::SourceFile::content);
    let start = span.start.as_u32() as usize;
    let tail = content.get(start..).unwrap_or("");
    let mut words = tail
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .filter(|s| !s.is_empty());
    let w1 = words.next().unwrap_or("").to_ascii_uppercase();
    let w2 = words.next().unwrap_or("").to_ascii_uppercase();
    (w1, w2)
}

/// Lowers `DUMP:{ENTER,LOC,VAR,LEAVE}` (`0x109..=0x10C`) and delegates `MEM:*` (`0x10D..=0x10E`).
///
/// # Arguments
///
/// * `rt_cmd` - Full `DUMP:*` or `MEM:*` command string.
/// * `hook` - Resolved `RtHookCtx` holding originating statement and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if static dump registration or runtime call emission fails.
fn lower_m13_dump_or_mem_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mod_orig = state
        .interner
        .resolve_original(prog_ctx.prog.name)
        .unwrap_or("prog");
    if rt_cmd.starts_with("MEM:") {
        return lower_m13_mem_hook(rt_cmd, mod_orig, hook, block, prog_ctx, state);
    }
    let mod_and_file = format!("{mod_orig}\t{}", hook.file_base);
    if let Some(flag_s) = rt_cmd.strip_prefix("DUMP:ENTER:") {
        let dump_on = i64::from(flag_s == "1");
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x109,
                line_num: hook.line_num,
                name_str: &mod_and_file,
                regs: [dump_on, 0, 0],
                cont_str: &hook.spec.name_text,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if rt_cmd == "DUMP:LOC" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x10A,
                line_num: hook.line_num,
                name_str: &mod_and_file,
                regs: [0, 0, 0],
                cont_str: &hook.spec.name_text,
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    if rt_cmd == "DUMP:LEAVE" {
        return emit_m13_rt_op_call(
            &RtOpCallSpec {
                op_code: 0x10C,
                line_num: hook.line_num,
                name_str: &mod_and_file,
                regs: [0, 0, 0],
                cont_str: "",
            },
            block,
            prog_ctx,
            state,
            hook.loc,
        );
    }
    lower_m13_dump_var_hook(rt_cmd, hook, block, prog_ctx, state)
}

/// Lowers `DUMP:VAR:<s1>:<s2>:<s3>` (`0x10B`) `-fdump` variable registration hooks.
///
/// # Arguments
///
/// * `rt_cmd` - Candidate `DUMP:VAR:*` command string.
/// * `hook` - Resolved `RtHookCtx` holding variable display name, place, and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if static dump place registration fails.
fn lower_m13_dump_var_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = hook.loc;
    if let Some(meta) = rt_cmd.strip_prefix("DUMP:VAR:")
        && let HirDebugContents::PlaceValue(pl) = &hook.spec.contents
    {
        let mut parts = meta.splitn(3, ':');
        let s1 = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(1);
        let s2 = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(1);
        let s3 = parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let (v_ptr, v_len) = crate::lower_from_hir::lower_place_static_dump_registration(
            pl, block, prog_ctx, state,
        )?;
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
        let line_v = emit_i32(hook.line_num, block, prog_ctx, state, loc);
        let op_v = emit_i32(0x10B, block, prog_ctx, state, loc);
        let s1_v = emit_i64(s1, block, prog_ctx, state, loc);
        let s2_v = emit_i64(s2, block, prog_ctx, state, loc);
        let s3_v = emit_i64(s3, block, prog_ctx, state, loc);
        let (np, nl) =
            emit_const_slice(hook.spec.name_text.as_bytes(), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugPrepare,
            &[
                null_p, zero_64, line_v, np, nl, op_v, s1_v, s2_v, s3_v, v_ptr, v_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Lowers `MEM:INIT` (`0x10D`) and `MEM:CHECK` (`0x10E`) `-fmemory-check` canary hooks.
///
/// # Arguments
///
/// * `rt_cmd` - `"MEM:INIT"` or `"MEM:CHECK"`.
/// * `mod_orig` - Original-case `PROGRAM-ID`.
/// * `hook` - Resolved `RtHookCtx` holding target storage place and source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if place resolution or runtime call emission fails.
fn lower_m13_mem_hook<'ctx, 'b, 'e: 'b>(
    rt_cmd: &str,
    mod_orig: &str,
    hook: &RtHookCtx<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = hook.loc;
    if rt_cmd == "MEM:INIT"
        && let HirDebugContents::PlaceValue(pl) = &hook.spec.contents
    {
        let v = crate::lower_from_hir::lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
        let line_v = emit_i32(hook.line_num, block, prog_ctx, state, loc);
        let op_v = emit_i32(0x10D, block, prog_ctx, state, loc);
        let mod_item = format!("{mod_orig}\t{}", hook.spec.name_text);
        let (np, nl) = emit_const_slice(mod_item.as_bytes(), block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugPrepare,
            &[
                null_p, zero_64, line_v, np, nl, op_v, zero_64, zero_64, zero_64, v.ptr, v.len_i64,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }
    if rt_cmd == "MEM:CHECK" {
        let raw = state.ctx.raw();
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        let zero_64 = emit_i64(0, block, prog_ctx, state, loc);
        let line_v = emit_i32(hook.line_num, block, prog_ctx, state, loc);
        let op_v = emit_i32(0x10E, block, prog_ctx, state, loc);
        let (np, nl) = emit_const_slice(hook.file_base.as_bytes(), block, prog_ctx, state, loc);
        let (cp, cl) = emit_const_slice(b"", block, prog_ctx, state, loc);
        let rc = emit_rt_call(
            RtDispatchTarget::M13DebugPrepare,
            &[
                null_p, zero_64, line_v, np, nl, op_v, zero_64, zero_64, zero_64, cp, cl,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        let neg_two = emit_i32(-2, block, prog_ctx, state, loc);
        let is_corrupt = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Eq, rc, neg_two, loc),
            prog_ctx.fallback_val,
        );
        let err_reg = Region::new();
        let err_blk = err_reg.append_block(Block::new(&[]));
        let one_32 = emit_i32(1, &err_blk, prog_ctx, state, loc);
        let stop_op = crate::ops::unwrap_built_op(
            CobolStopRunOp { status: one_32 }.build(state.ctx, loc),
            loc,
        );
        let _ignored = err_blk.append_operation(stop_op);
        let _ignored = err_blk.append_operation(scf::r#yield(&[], loc));

        let ok_reg = Region::new();
        let ok_blk = ok_reg.append_block(Block::new(&[]));
        let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_corrupt, &[], err_reg, ok_reg, loc));
    }
    finish_ok((), state)
}
