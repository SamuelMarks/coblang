//! Static single-exit `PERFORM` -> structured `func.call` promotion pass (`Milestone M21`).
//!
//! Analyzes intra-program paragraph control flow across `cobol.program` units to prove which
//! paragraphs (`@__cobol_proc_<prog>_<pid>`) are **static single-exit** (free of `GO TO`, `ALTER`,
//! `EXIT SECTION`, cross-range `PERFORM ... THRU`, and paragraph recursion cycles), annotates
//! eligible `cobol.perform_range` operations in `cobol.*` MLIR with `promoted_callee`, and lowers
//! promoted `PERFORM`s directly to structured `func.call @__cobol_proc_<prog>_<pid>() : () -> i32`
//! operations without dispatcher switch or perform-stack traffic.

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::Result;
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::llvm::LoadStoreOptions;
use melior::dialect::{arith, cf, func, llvm};
use melior::ir::attribute::{FlatSymbolRefAttribute, StringAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationBuilder, OperationLike};
use melior::ir::r#type::IntegerType;
use melior::ir::{
    Block, BlockRef, Identifier, Location, Module, OperationRef, Region, RegionLike, Type,
};

use crate::context::CobolMlirContext;
use crate::lower_to_llvm::{BlockTermination, FnCursor, LlvmRewriteState, append_res0};
use crate::ops::CobolOpKind;
use crate::passes::{
    SsaRemap, build_safe_op, clone_op_into_block, emit_cloned_op_shell, finish_pass_module,
    read_op_int_attr, read_op_str_attr, region_blocks,
};
use crate::verifier::VerifiedCobolMlirModule;

/// Prefix shared by synthesized paragraph helper programs (`__cobol_proc_<prog>_<pid>`).
const PROC_HELPER_PREFIX: &str = "__cobol_proc_";

/// Prefix shared by `ALTER` slot globals (`__cobol_alter_<prog>_<pid>`).
const ALTER_GLOBAL_PREFIX: &str = "__cobol_alter_";

/// Prefix shared by `OS/VS` continuation-slot globals (`__cobol_pfm_slots_<prog>`).
const OSVS_SLOTS_GLOBAL_PREFIX: &str = "__cobol_pfm_slots_";

/// Maximum paragraph count in a promoted `PERFORM start THRU end` range (`Phase G8`).
const MAX_PROMOTED_THRU_PARAS: i64 = 16;

/// Summary of static single-exit paragraphs verified safe for direct `func.call` promotion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromotablePerformPlan {
    /// Set of `(prog_sym, pid)` pairs verified to be cycle-free and static single-exit.
    promotable: BTreeSet<(String, u32)>,
    /// Subset of `promotable` paragraphs verified to be loop-free inline-SSA leaf functions (`willreturn`).
    leaf_willreturn: BTreeSet<(String, u32)>,
    /// Set of program symbols configured with `-fperform-osvs` (`PerformContinuationSlot`).
    osvs_slot_programs: BTreeSet<String>,
}

impl PromotablePerformPlan {
    /// Returns `true` if paragraph `pid` in `prog_sym` is verified safe for `func.call` promotion.
    ///
    /// # Arguments
    ///
    /// * `prog_sym` - Canonical mangled owning program symbol.
    /// * `pid` - Zero-based `ProcedureId` ordinal.
    #[must_use]
    pub fn is_promotable(&self, prog_sym: &str, pid: u32) -> bool {
        self.promotable.contains(&(String::from(prog_sym), pid))
    }

    /// Returns `true` if paragraph `pid` in `prog_sym` is a loop-free inline-SSA leaf (`willreturn`).
    ///
    /// # Arguments
    ///
    /// * `prog_sym` - Canonical mangled owning program symbol.
    /// * `pid` - Zero-based `ProcedureId` ordinal.
    #[must_use]
    pub fn is_leaf_willreturn(&self, prog_sym: &str, pid: u32) -> bool {
        self.leaf_willreturn
            .contains(&(String::from(prog_sym), pid))
    }

    /// Returns `true` if `prog_sym` uses OS/VS per-paragraph continuation slots (`-fperform-osvs`).
    ///
    /// # Arguments
    ///
    /// * `prog_sym` - Canonical mangled owning program symbol.
    #[must_use]
    pub fn uses_osvs_slots(&self, prog_sym: &str) -> bool {
        self.osvs_slot_programs.contains(prog_sym)
    }

    /// Returns the number of static single-exit paragraphs discovered in the module.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.promotable.len()
    }

    /// Returns `true` if no paragraphs in the module are promotable.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.promotable.is_empty()
    }
}

/// Local eligibility of a paragraph body prior to transitive callee closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LocalParaQualification {
    /// Paragraph contains no `GO TO`, `ALTER`, `EXIT SECTION`, or unbounded `PERFORM` ops.
    #[default]
    Eligible,
    /// Paragraph contains an op disqualifying direct `PERFORM` promotion.
    Disqualified,
}

/// Local structural summary of a single `@__cobol_proc_<prog>_<pid>` body before transitive closure.
#[derive(Debug, Default)]
struct LocalParaSummary {
    /// Local qualification status before checking transitive callees.
    qualification: LocalParaQualification,
    /// `true` when the paragraph contains a multi-paragraph `PERFORM start THRU end` (`start < end`).
    has_multi_para_perform: bool,
    /// `true` when the paragraph contains loops, external/runtime calls, or `STOP RUN` preventing leaf `willreturn`.
    has_non_leaf_op: bool,
    /// Intra-program paragraph `PERFORM` callees referenced inside this paragraph.
    callees: BTreeSet<u32>,
}

/// Analyzes `module` (`cobol.*` dialect) to compute [`PromotablePerformPlan`].
///
/// # Arguments
///
/// * `module` - Verified `cobol.*` MLIR [`Module`] to inspect.
#[must_use]
pub fn analyze_promotable_performs(module: &Module<'_>) -> PromotablePerformPlan {
    let mut altered_slots: BTreeSet<(String, u32)> = BTreeSet::new();
    let mut osvs_slot_programs: BTreeSet<String> = BTreeSet::new();
    let mut local_paras: BTreeMap<(String, u32), LocalParaSummary> = BTreeMap::new();

    let mut cur = module.body().first_operation();
    while let Some(op) = cur {
        let name_id = op.name();
        let sym = read_op_str_attr(op, "sym_name");
        if name_id.as_string_ref().as_str().unwrap_or("") == CobolOpKind::Storage.op_name() {
            if let Some(pair) = parse_prog_and_pid(&sym, ALTER_GLOBAL_PREFIX) {
                let _ignored = altered_slots.insert(pair);
            } else if let Some(prog) = sym.strip_prefix(OSVS_SLOTS_GLOBAL_PREFIX) {
                let _ignored = osvs_slot_programs.insert(String::from(prog));
            }
        } else if let Some((prog_sym, pid)) = parse_prog_and_pid(&sym, PROC_HELPER_PREFIX) {
            let mut summary = LocalParaSummary::default();
            inspect_op_regions_for_hazards(op, &mut summary);
            let _ignored = local_paras.insert((prog_sym, pid), summary);
        }
        cur = op.next_in_block();
    }

    let mut promotable = BTreeSet::new();
    let mut leaf_willreturn = BTreeSet::new();
    for (prog_sym, pid) in local_paras.keys() {
        let mut visiting = BTreeSet::new();
        let is_osvs = osvs_slot_programs.contains(prog_sym);
        if is_para_transitively_safe(
            prog_sym,
            *pid,
            is_osvs,
            &local_paras,
            &altered_slots,
            &mut visiting,
        ) {
            let key = (prog_sym.clone(), *pid);
            if local_paras
                .get(&key)
                .is_some_and(|s| !s.has_non_leaf_op && s.callees.is_empty())
            {
                let _ignored = leaf_willreturn.insert(key.clone());
            }
            let _ignored = promotable.insert(key);
        }
    }

    PromotablePerformPlan {
        promotable,
        leaf_willreturn,
        osvs_slot_programs,
    }
}

/// Annotates static single-exit `cobol.perform_range` operations in `verified` with `promoted_callee`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `verified` - Input [`VerifiedCobolMlirModule`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::MlirVerification`] if post-pass verification fails.
pub fn run_promote_perform_pass<'ctx>(
    ctx: &'ctx CobolMlirContext,
    verified: VerifiedCobolMlirModule<'ctx>,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    let plan = analyze_promotable_performs(verified.as_module());
    if plan.is_empty() {
        return Ok(verified);
    }

    let out_module = Module::new(ctx.unknown_location());
    let mut top_remap = SsaRemap::new();
    let mut cur = verified.as_module().body().first_operation();
    while let Some(op) = cur {
        let name_id = op.name();
        if name_id.as_string_ref().as_str().unwrap_or("") == CobolOpKind::Program.op_name() {
            let sym = read_op_str_attr(op, "sym_name");
            let owning_prog = owning_program_symbol(&sym);
            let rewritten = rewrite_program_performs(ctx, op, &owning_prog, &plan);
            let _ignored = out_module.body().append_operation(rewritten);
        } else {
            clone_op_into_block(op, out_module.body(), &mut top_remap, &[]);
        }
        cur = op.next_in_block();
    }
    finish_pass_module(out_module)
}

/// Returns `Some(callee_sym)` if `op` was promoted by [`run_promote_perform_pass`].
///
/// # Arguments
///
/// * `op` - `cobol.perform_range` [`OperationRef`].
#[must_use]
pub(crate) fn promoted_callee_attr(op: OperationRef<'_, '_>) -> Option<String> {
    let sym = read_op_str_attr(op, "promoted_callee");
    if sym.is_empty() { None } else { Some(sym) }
}

/// Returns `true` if `op` was marked as a tail-position paragraph `PERFORM` by [`run_promote_perform_pass`].
///
/// # Arguments
///
/// * `op` - `cobol.perform_range` [`OperationRef`].
#[must_use]
pub(crate) fn is_tail_perform_attr(op: OperationRef<'_, '_>) -> bool {
    read_op_str_attr(op, "tail_perform") == "true"
}

/// Emits one or more structured `func.call @__cobol_proc_<prog>_<pid>() : () -> i32` calls + `GOBACK`
///
/// propagation (or direct `func.return %ret : i32` on the final callee when `is_tail`) for a promoted
/// single-paragraph or bounded `PERFORM ... THRU` range (`Phase G8`).
///
/// # Arguments
///
/// * `callee_csv` - Comma-separated promoted paragraph helper symbols (`"__cobol_proc_<prog>_<pid>,..."`).
/// * `is_tail` - Whether the final call is in tail position of an enclosing `__cobol_proc_*` helper.
/// * `cursor` - Active [`FnCursor`].
/// * `rw` - Module [`LlvmRewriteState`].
/// * `loc` - Source [`Location`].
pub(crate) fn emit_promoted_perform_func_call<'ctx>(
    callee_csv: &str,
    is_tail: bool,
    cursor: &mut FnCursor<'_, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let callees: Vec<&str> = callee_csv.split(',').filter(|s| !s.is_empty()).collect();
    for (idx, &callee_sym) in callees.iter().enumerate() {
        let step_is_tail = is_tail && idx + 1 == callees.len();
        emit_single_promoted_callee_call(callee_sym, step_is_tail, cursor, rw, loc);
    }
}

/// Emits one `func.call @<callee_sym>() : () -> i32` and branches to `exit_block` on `GOBACK` (`ret != 0`).
///
/// # Arguments
///
/// * `callee_sym` - Single promoted paragraph helper symbol.
/// * `is_tail` - Whether this call is in tail position of an enclosing `__cobol_proc_*` helper.
/// * `cursor` - Active [`FnCursor`].
/// * `rw` - Module [`LlvmRewriteState`].
/// * `loc` - Source [`Location`].
fn emit_single_promoted_callee_call<'a, 'ctx>(
    callee_sym: &str,
    is_tail: bool,
    cursor: &mut FnCursor<'a, 'ctx>,
    rw: &LlvmRewriteState<'ctx>,
    loc: Location<'ctx>,
) {
    let raw = rw.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let call_op = func::call(
        raw,
        FlatSymbolRefAttribute::new(raw, callee_sym),
        &[],
        &[i32_ty],
        loc,
    );
    let ret_code = append_res0(cursor.current_block, call_op, cursor.zero_i32);
    if is_tail {
        let _ignored = cursor
            .current_block
            .append_operation(func::r#return(&[ret_code], loc));
        cursor.termination = BlockTermination::Terminated;
        return;
    }
    let did_terminate = append_res0(
        cursor.current_block,
        arith::cmpi(raw, CmpiPredicate::Ne, ret_code, cursor.zero_i32, loc),
        cursor.zero_i32,
    );

    let goback_blk = cursor.region.append_block(Block::new(&[]));
    let cont_blk = cursor.region.append_block(Block::new(&[]));
    let _ignored = cursor.current_block.append_operation(cf::cond_br(
        raw,
        did_terminate,
        &goback_blk,
        &cont_blk,
        &[],
        &[],
        loc,
    ));

    if let Some(slot) = cursor.para_goback_slot {
        let neg_one = append_res0(
            goback_blk,
            arith::constant(
                raw,
                melior::ir::attribute::IntegerAttribute::new(i32_ty, -1).into(),
                loc,
            ),
            cursor.zero_i32,
        );
        let _ignored = goback_blk.append_operation(llvm::store(
            raw,
            neg_one,
            slot,
            loc,
            LoadStoreOptions::new(),
        ));
    }
    let _ignored = goback_blk.append_operation(cf::br(&cursor.exit_block, &[], loc));

    cursor.current_block = cont_blk;
    cursor.termination = BlockTermination::Open;
}

/// Rewrites `cobol.perform_range` ops inside `prog_op` (and nested regions) with `promoted_callee`.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `prog_op` - Source `cobol.program` [`OperationRef`].
/// * `owning_prog` - Canonical owning program symbol.
/// * `plan` - Verified [`PromotablePerformPlan`].
fn rewrite_program_performs<'ctx>(
    ctx: &'ctx CobolMlirContext,
    prog_op: OperationRef<'ctx, '_>,
    owning_prog: &str,
    plan: &PromotablePerformPlan,
) -> melior::ir::Operation<'ctx> {
    let loc = prog_op.location();
    let sym = read_op_str_attr(prog_op, "sym_name");
    let mut attrs: Vec<_> = prog_op.attributes().collect();
    let is_proc_helper = parse_prog_and_pid(&sym, PROC_HELPER_PREFIX).is_some();
    if parse_prog_and_pid(&sym, PROC_HELPER_PREFIX)
        .is_some_and(|(p, pid)| plan.is_leaf_willreturn(&p, pid))
    {
        attrs.push((
            Identifier::new(ctx.raw(), "leaf_willreturn"),
            StringAttribute::new(ctx.raw(), "true").into(),
        ));
    }
    let new_reg = Region::new();
    let mut remap = SsaRemap::new();
    for src_blk in region_blocks(prog_op, 0) {
        let dst_blk = new_reg.append_block(Block::new(&[]));
        rewrite_block_performs(
            ctx,
            src_blk,
            dst_blk,
            (owning_prog, is_proc_helper),
            plan,
            &mut remap,
        );
    }
    build_safe_op(
        OperationBuilder::new(CobolOpKind::Program.op_name(), loc)
            .add_attributes(&attrs)
            .add_regions([new_reg]),
        loc,
    )
}

/// Returns `true` when `op` is the final real operation in its block before paragraph fallthrough
/// (`cobol.goback { mode = "para_fallthrough" }`, `cobol.yield`, `scf.yield`, or end-of-block).
///
/// # Arguments
///
/// * `op` - Candidate operation inside a paragraph helper region.
fn is_at_block_fallthrough_tail(op: OperationRef<'_, '_>) -> bool {
    let Some(next) = op.next_in_block() else {
        return true;
    };
    if next.next_in_block().is_some() {
        return false;
    }
    let nid = next.name();
    let next_name = nid.as_string_ref().as_str().unwrap_or("");
    (next_name == "cobol.goback" && read_op_str_attr(next, "mode") == "para_fallthrough")
        || next_name == "cobol.yield"
        || (next_name == "scf.yield" && next.operand_count() == 0)
}

/// Recursively clones operations from `src_blk` into `dst_blk`, tagging promotable `cobol.perform_range` ops.
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `src_blk` - Source [`BlockRef`].
/// * `dst_blk` - Destination [`BlockRef`].
/// * `prog_tail` - `(owning_prog, block_in_tail)` pair.
/// * `plan` - Verified [`PromotablePerformPlan`].
/// * `remap` - Active [`SsaRemap`].
fn rewrite_block_performs<'a, 'ctx>(
    ctx: &'ctx CobolMlirContext,
    src_blk: BlockRef<'ctx, '_>,
    dst_blk: BlockRef<'ctx, 'a>,
    prog_tail: (&str, bool),
    plan: &PromotablePerformPlan,
    remap: &mut SsaRemap<'a, 'ctx>,
) {
    let (owning_prog, block_in_tail) = prog_tail;
    let mut cur = src_blk.first_operation();
    while let Some(op) = cur {
        let name_id = op.name();
        let op_name = name_id.as_string_ref().as_str().unwrap_or("");
        let op_is_tail = block_in_tail && is_at_block_fallthrough_tail(op);
        if op_name == CobolOpKind::PerformRange.op_name()
            && let Some(callee) = promotable_callee_for_op(op, owning_prog, plan)
        {
            let mut extra = vec![(
                Identifier::new(ctx.raw(), "promoted_callee"),
                StringAttribute::new(ctx.raw(), &callee).into(),
            )];
            if op_is_tail {
                extra.push((
                    Identifier::new(ctx.raw(), "tail_perform"),
                    StringAttribute::new(ctx.raw(), "true").into(),
                ));
            }
            clone_op_into_block(op, dst_blk, remap, &extra);
        } else if op.region_count() > 0 {
            let child_tail =
                op_is_tail && (op_name == CobolOpKind::Sentence.op_name() || op_name == "scf.if");
            let mut regions = Vec::with_capacity(op.region_count());
            for r_idx in 0..op.region_count() {
                let sub_reg = Region::new();
                for s_b in region_blocks(op, r_idx) {
                    let (d_b, mut child_remap) = crate::passes::append_block_preserving_args(
                        &sub_reg,
                        s_b,
                        op.location(),
                        remap,
                    );
                    rewrite_block_performs(
                        ctx,
                        s_b,
                        d_b,
                        (owning_prog, child_tail),
                        plan,
                        &mut child_remap,
                    );
                }
                regions.push(sub_reg);
            }
            emit_cloned_op_shell(op, dst_blk, remap, &[], regions);
        } else {
            clone_op_into_block(op, dst_blk, remap, &[]);
        }
        cur = op.next_in_block();
    }
}

/// Returns comma-joined `"__cobol_proc_<prog>_<pid>"` symbol(s) if `op` is a promotable single-paragraph
/// or bounded static single-exit `PERFORM ... THRU` range (`Phase G8`).
///
/// # Arguments
///
/// * `op` - `cobol.perform_range` operation.
/// * `owning_prog` - Canonical owning program symbol.
/// * `plan` - Verified [`PromotablePerformPlan`].
fn promotable_callee_for_op(
    op: OperationRef<'_, '_>,
    owning_prog: &str,
    plan: &PromotablePerformPlan,
) -> Option<String> {
    if !read_op_str_attr(op, "target_prog").is_empty() {
        return None;
    }
    read_op_int_attr(op, "start_proc")
        .zip(read_op_int_attr(op, "end_proc"))
        .filter(|&(start, end)| {
            start >= 0
                && end >= start
                && (end - start) < MAX_PROMOTED_THRU_PARAS
                && !(start < end && plan.uses_osvs_slots(owning_prog))
        })
        .and_then(|(start, end)| u32::try_from(start).ok().zip(u32::try_from(end).ok()))
        .and_then(|(start_pid, end_pid)| {
            let cap = usize::try_from(end_pid - start_pid + 1).unwrap_or(1);
            let mut syms = Vec::with_capacity(cap);
            for pid in start_pid..=end_pid {
                if !plan.is_promotable(owning_prog, pid) {
                    return None;
                }
                syms.push(format!("{PROC_HELPER_PREFIX}{owning_prog}_{pid}"));
            }
            Some(syms.join(","))
        })
}

/// Extracts `(prog_sym, pid)` from `<prefix><prog_sym>_<pid>` (rejecting `_entry` and `m11_` stubs).
///
/// # Arguments
///
/// * `sym` - Candidate symbol string.
/// * `prefix` - Expected prefix (`"__cobol_proc_"` or `"__cobol_alter_"`).
fn parse_prog_and_pid(sym: &str, prefix: &str) -> Option<(String, u32)> {
    sym.strip_prefix(prefix)
        .filter(|rest| !rest.starts_with("m11_"))
        .and_then(|rest| rest.rsplit_once('_'))
        .filter(|(prog, _)| !prog.is_empty())
        .and_then(|(prog, pid_str)| {
            pid_str
                .parse::<u32>()
                .ok()
                .map(|pid| (String::from(prog), pid))
        })
}

/// Resolves the canonical owning program symbol for either `@<prog>` or `@__cobol_proc_<prog>_<suffix>`.
///
/// # Arguments
///
/// * `sym` - `cobol.program` `sym_name` attribute.
fn owning_program_symbol(sym: &str) -> String {
    sym.strip_prefix(PROC_HELPER_PREFIX)
        .filter(|rest| !rest.starts_with("m11_"))
        .and_then(|rest| rest.rsplit_once('_'))
        .map(|(prog, _)| prog)
        .filter(|prog| !prog.is_empty())
        .unwrap_or(sym)
        .to_owned()
}

/// Recursively inspects all regions of `op` to record control-flow hazards and nested `PERFORM`s.
///
/// # Arguments
///
/// * `op` - Enclosing [`OperationRef`] whose regions are scanned.
/// * `summary` - Mutable [`LocalParaSummary`] updated in place.
fn inspect_op_regions_for_hazards(op: OperationRef<'_, '_>, summary: &mut LocalParaSummary) {
    for r_idx in 0..op.region_count() {
        for blk in region_blocks(op, r_idx) {
            let mut child_cur = blk.first_operation();
            while let Some(child) = child_cur {
                let cid = child.name();
                let cname = cid.as_string_ref().as_str().unwrap_or("");
                if cname == CobolOpKind::Goto.op_name()
                    || cname == CobolOpKind::Alter.op_name()
                    || (cname == CobolOpKind::FlowExit.op_name()
                        && read_op_str_attr(child, "exit_kind") == "section")
                {
                    summary.qualification = LocalParaQualification::Disqualified;
                    summary.has_non_leaf_op = true;
                } else if cname == CobolOpKind::PerformRange.op_name() {
                    record_nested_perform(child, summary);
                } else if cname == CobolOpKind::Loop.op_name()
                    || cname == CobolOpKind::Call.op_name()
                    || cname == CobolOpKind::RtDispatch.op_name()
                    || cname == CobolOpKind::StopRun.op_name()
                {
                    summary.has_non_leaf_op = true;
                }
                if child.region_count() > 0 {
                    inspect_op_regions_for_hazards(child, summary);
                }
                child_cur = child.next_in_block();
            }
        }
    }
}

/// Classifies a nested `cobol.perform_range` inside a paragraph body.
///
/// # Arguments
///
/// * `op` - Nested `cobol.perform_range` operation.
/// * `summary` - Mutable [`LocalParaSummary`].
fn record_nested_perform(op: OperationRef<'_, '_>, summary: &mut LocalParaSummary) {
    if !read_op_str_attr(op, "target_prog").is_empty() {
        summary.qualification = LocalParaQualification::Disqualified;
        return;
    }
    let s = read_op_int_attr(op, "start_proc").unwrap_or(-1);
    let e = read_op_int_attr(op, "end_proc").unwrap_or(-1);
    if s >= 0
        && e >= s
        && (e - s) < MAX_PROMOTED_THRU_PARAS
        && let (Ok(sp), Ok(ep)) = (u32::try_from(s), u32::try_from(e))
    {
        if sp < ep {
            summary.has_multi_para_perform = true;
        }
        for pid in sp..=ep {
            let _ignored = summary.callees.insert(pid);
        }
    } else {
        summary.qualification = LocalParaQualification::Disqualified;
    }
}

/// Verifies recursively that `(prog_sym, pid)` and all reachable `PERFORM` callees are cycle-free and single-exit.
///
/// # Arguments
///
/// * `prog_sym` - Owning program symbol.
/// * `pid` - Candidate paragraph ID.
/// * `is_osvs` - Whether `prog_sym` uses OS/VS per-paragraph continuation slots.
/// * `local_paras` - Local paragraph summaries across the module.
/// * `altered_slots` - Set of `(prog_sym, pid)` pairs bearing `@__cobol_alter_*` globals.
/// * `visiting` - Active DFS stack used to reject direct or mutual paragraph recursion.
fn is_para_transitively_safe(
    prog_sym: &str,
    pid: u32,
    is_osvs: bool,
    local_paras: &BTreeMap<(String, u32), LocalParaSummary>,
    altered_slots: &BTreeSet<(String, u32)>,
    visiting: &mut BTreeSet<u32>,
) -> bool {
    let key = (String::from(prog_sym), pid);
    if altered_slots.contains(&key) || !visiting.insert(pid) {
        return false;
    }
    let safe = local_paras.get(&key).is_some_and(|summary| {
        !(summary.qualification == LocalParaQualification::Disqualified
            || (is_osvs && summary.has_multi_para_perform))
            && summary.callees.iter().all(|&callee_pid| {
                is_para_transitively_safe(
                    prog_sym,
                    callee_pid,
                    is_osvs,
                    local_paras,
                    altered_slots,
                    visiting,
                )
            })
    });
    let _ignored = visiting.remove(&pid);
    safe
}
