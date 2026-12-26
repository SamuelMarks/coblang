//! Cohesive `anylen_and_wire` submodule for `lower_m11`.

use super::cancel_and_chain::emit_raw_memcpy;
use super::pointers_and_alloc::{
    any_len_global_sym, collect_prog_any_length_item_ids, find_storage_root, store_ptr_to_slot,
};
use super::static_consts::emit_formal_params_prologue;
use super::{ModuleM11UnitRules, PatchedOpSet, apply_based_root_value_image};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, const_to_display_bytes, emit_const_slice,
    emit_i64, emit_rt_call, emit_storage_ptr, expr_span, finish_ok, keep_ok, keep_unit,
    lower_intrinsic_as_move_source, lower_place_view_ok, unimpl,
};
use crate::ops::{
    CallDispatchKind, CobolCallOp, CobolGobackOp, CobolProgramOp, CobolStorageOp,
    EntryConventionMode, ExceptionBranches, GobackMode, InitialStateMode, RecursivityMode,
    RtDispatchTarget, StorageKind, llvm_ptr_type,
};
use crate::storage_init::{RootBackingKind, RootStorageRecord};
use coblang_common::{DataItemId, FeatureTag, Result, SourceSpan};
use coblang_hir::{
    DataCategory, HirExpr, HirFreeTarget, HirInitialState, HirParamSource, HirProgram,
    HirRecursivity, HirStorageSection, HirType,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::operation::{OperationLike, OperationMutLike};
use melior::ir::r#type::{IntegerType, Type};
use melior::ir::{Block, Location, Region, RegionLike, Value};

/// Lowers `HirStmt::Free` (`FREE based-item | ADDRESS OF based-item | ptr`), releasing heap memory
/// and resetting each target pointer slot to `NULL`.
///
/// # Arguments
///
/// * `targets` - Ordered [`HirFreeTarget`] slice.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if target slot lowering fails.
pub(crate) fn lower_free_stmt<'ctx, 'b, 'e: 'b>(
    targets: &[HirFreeTarget],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let ptr_ty = llvm_ptr_type(state.ctx);
    let null_ptr = append_val(block, llvm::zero(ptr_ty, loc), prog_ctx.fallback_val);
    for tgt in targets {
        let slot_ptr = match tgt {
            HirFreeTarget::DynamicTable(table_id) => {
                keep_unit(
                    crate::lower_cobol2014::lower_dyntbl_free(
                        *table_id, span, block, prog_ctx, state,
                    ),
                    state,
                );
                continue;
            }
            HirFreeTarget::BasedItem(root_id) => {
                let root = find_storage_root(*root_id, prog_ctx, state, span)?;
                emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc)
            }
            HirFreeTarget::PointerPlace(pl) => lower_place_view_ok(pl, block, prog_ctx, state).ptr,
        };
        let cur_ptr = append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                slot_ptr,
                ptr_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::Free,
            &[cur_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        store_ptr_to_slot(null_ptr, slot_ptr, block, state, loc);
    }
    finish_ok((), state)
}

/// Lowers a character/alphanumeric expression (`Const`, `Place`, `FUNCTION TRIM`) into `(ptr, len_i64)`.
///
/// # Arguments
///
/// * `expr` - Character expression.
/// * `span` - Fallback diagnostic span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(super) fn lower_raw_bytes_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    match expr {
        HirExpr::Const { value, .. } => {
            let bytes = const_to_display_bytes(value, state.interner);
            Ok(emit_const_slice(&bytes, block, prog_ctx, state, loc))
        }
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            Ok((pv.ptr, pv.len_i64))
        }
        HirExpr::CallFunction {
            name,
            args,
            span: fn_sp,
        } => {
            let (_, p, l, _, _) = keep_ok(
                lower_intrinsic_as_move_source(*name, args, *fn_sp, block, prog_ctx, state, loc),
                (
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                ),
                state,
            );
            Ok((p, l))
        }
        HirExpr::M12Call(c) => {
            if let Some((_, p, l, _, _)) = keep_ok(
                crate::lower_m20::try_lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                None,
                state,
            ) {
                return Ok((p, l));
            }
            let (_, p, l, _, _) = keep_ok(
                crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                (
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                    prog_ctx.fallback_val,
                ),
                state,
            );
            finish_ok((p, l), state)
        }
        other => Err(unimpl(
            FeatureTag::FeatureAllocateBased,
            format!("character expression `{other:?}`"),
            state.source_map,
            expr_span(other).merge(span),
        )),
    }
}

/// Binds every [`RootBackingKind::ExternalPointer`] root slot in `roots` at `ProgramEntry` via
/// `@coblang_rt_resolve_external`.
///
/// # Arguments
///
/// * `roots` - Program [`RootStorageRecord`] slice.
/// * `block` - Program entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn emit_external_roots_startup<'ctx, 'b, 'e: 'b>(
    roots: &[RootStorageRecord],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for root in roots {
        let Some(ext_name) = &root.external_name else {
            continue;
        };
        let item_span = prog_ctx
            .prog
            .data_items
            .get(root.root_id.as_u32() as usize)
            .map_or(prog_ctx.prog.span, |it| it.span);
        let ext_with_loc = if let Ok(res) = state.source_map.resolve_span(item_span) {
            format!("{ext_name}\t{}:{}", res.file_path, res.line.get())
        } else {
            ext_name.clone()
        };
        let (name_ptr, name_len) =
            emit_const_slice(ext_with_loc.as_bytes(), block, prog_ctx, state, loc);
        let (init_ptr, init_len) =
            emit_const_slice(root.init.static_image_slice(), block, prog_ctx, state, loc);
        let sz_val = emit_i64(
            i64::from(root.byte_size.max(1)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let ext_ptr = emit_rt_call(
            RtDispatchTarget::ResolveExternal,
            &[name_ptr, name_len, sz_val, init_ptr, init_len],
            block,
            prog_ctx,
            state,
            loc,
        );
        let slot_ptr = emit_storage_ptr(&root.sym_name, 0, 8, block, prog_ctx, state, loc);
        let _ignored = block.append_operation(llvm::store(
            state.ctx.raw(),
            ext_ptr,
            slot_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    finish_ok((), state)
}

/// Emits the 1-byte `@__cobol_cancel_pending_<canon_sym>` global flag for `CANCEL` state reset.
///
/// # Arguments
///
/// * `canon_sym` - Canonical program symbol.
/// * `loc` - Source location.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `cobol.storage` construction fails.
pub(crate) fn emit_cancel_pending_global(
    canon_sym: &str,
    loc: Location<'_>,
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    let sym = format!("__cobol_cancel_pending_{canon_sym}");
    let op = crate::ops::unwrap_built_op(
        CobolStorageOp {
            sym_name: &sym,
            storage_kind: StorageKind::Working,
            byte_size: 1,
            alignment: 1,
            init_bytes: &[0],
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = state.module.body().append_operation(op);
    finish_ok((), state)
}

impl PatchedOpSet {
    /// Clears all tracked live operation addresses when switching to a new compilation unit.
    pub(super) fn clear(&mut self) {
        self.live_addrs.clear();
    }

    /// Marks `op` as patched, returning `true` if `op` had not previously been recorded.
    ///
    /// # Arguments
    ///
    /// * `op` - Live MLIR operation handle being visited.
    pub(super) fn mark_if_new<'c, 'a, T: OperationLike<'c, 'a>>(&mut self, op: &T) -> bool {
        self.live_addrs.insert(op.to_raw().ptr as usize)
    }

    /// Evicts `op`'s address from the live set and detaches/destroys `op` from its parent block.
    ///
    /// # Arguments
    ///
    /// * `op` - Mutably borrowed MLIR operation to remove and destroy.
    pub(super) fn evict_and_remove(&mut self, op: melior::ir::operation::OperationRefMut<'_, '_>) {
        let _ignored = self.live_addrs.remove(&(op.to_raw().ptr as usize));
        let _ignored = op.remove_from_parent();
    }
}

/// Recursively records containment, `COMMON` visibility, and `PROGRAM-ID ... AS "..."` aliases
/// for `prog` and all nested descendants inside `rules`.
///
/// # Arguments
///
/// * `prog` - Current [`HirProgram`].
/// * `parent_canon` - Enclosing parent's canonical symbol (`None` for top-level program).
/// * `state` - Module lowering state.
/// * `rules` - Mutable [`ModuleM11UnitRules`].
/// * `alias_wrappers` - Output `(target_canon, exported_alias_sym)` pairs to emit.
pub(super) fn collect_containment_subtree(
    prog: &HirProgram,
    parent_canon: Option<&str>,
    state: &ModuleLowerState<'_, '_>,
    rules: &mut ModuleM11UnitRules,
    alias_wrappers: &mut Vec<(String, String)>,
) {
    let my_canon = state
        .program_symbols
        .get(&prog.id)
        .map_or("", |(c, _)| c.as_str())
        .to_owned();
    let is_comm = parent_canon.is_some() && is_common_nested_prog(prog, state);
    if let Some(p_sym) = parent_canon {
        rules
            .contained
            .entry(my_canon.clone())
            .or_insert_with(|| (p_sym.to_owned(), is_comm));
        for ((uid, _), (alt_canon, _)) in &state.alt_entry_symbols {
            if *uid == prog.id {
                rules
                    .contained
                    .entry(alt_canon.clone())
                    .or_insert_with(|| (p_sym.to_owned(), false));
            }
        }
    }
    let orig_name = extract_program_id_raw_name(prog, state).unwrap_or_else(|| {
        state
            .interner
            .resolve_original(prog.name)
            .unwrap_or("PROG")
            .trim()
            .to_owned()
    });
    let as_alias = extract_program_id_as_literal(prog, state);
    let effective_name = as_alias.clone().unwrap_or_else(|| orig_name.clone());
    let rec_tuple = (
        parent_canon.map(str::to_owned),
        effective_name,
        my_canon.clone(),
        prog.recursivity == HirRecursivity::Recursive,
    );
    if !rules.scoped_names.contains(&rec_tuple) {
        rules.scoped_names.push(rec_tuple);
    }
    if let Some(as_lit) = as_alias {
        let mangled_as = coblang_dynload::mangle_program_symbol(
            &as_lit,
            coblang_dynload::SymbolMangleStyle::CobolCanonical,
        );
        if mangled_as != my_canon
            && !state
                .program_symbols
                .values()
                .any(|(c, _)| c == &mangled_as)
            && rules.emitted_markers.insert(mangled_as.clone())
        {
            alias_wrappers.push((my_canon.clone(), mangled_as));
        }
    }
    for child in &prog.nested {
        collect_containment_subtree(child, Some(&my_canon), state, rules, alias_wrappers);
    }
}

/// Emits a private `CobolProgramOp` stub with `raw_c_alias = exported_sym` so `lower_to_llvm`
/// exports `@<exported_sym>` without perturbing `primary_prog_sym`.
///
/// # Arguments
///
/// * `stub_tag` - Unique internal suffix for `__cobol_proc_m11_<stub_tag>`.
/// * `exported_sym` - Public symbol name to export via `raw_c_alias`.
/// * `forward_to` - Optional canonical COBOL symbol to forward control to (`AS "..."` trampoline).
/// * `rc_slot_sym` - Program `RETURN-CODE` storage symbol.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build` or a downstream fallible operation fails.
pub(super) fn emit_exported_marker_or_alias_stub(
    stub_tag: &str,
    exported_sym: &str,
    forward_to: Option<&str>,
    rc_slot_sym: &str,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    let region = Region::new();
    let blk = region.append_block(Block::new(&[]));
    if let Some(target_sym) = forward_to {
        let call_op = crate::ops::unwrap_built_op(
            CobolCallOp {
                dispatch: CallDispatchKind::StaticSymbol,
                callee: target_sym,
                args: &[],
                exception_branches: ExceptionBranches::None,
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = blk.append_operation(call_op);
    }
    let gb = crate::ops::unwrap_built_op(
        CobolGobackOp {
            mode: GobackMode::ExitProgram,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = blk.append_operation(gb);
    let priv_sym = format!("__cobol_proc_m11_{stub_tag}");
    let op = crate::ops::unwrap_built_op(
        CobolProgramOp {
            sym_name: priv_sym,
            raw_c_alias: exported_sym.to_owned(),
            rc_slot_sym: rc_slot_sym.to_owned(),
            initial_state: InitialStateMode::Retained,
            recursivity: RecursivityMode::Recursive,
            entry_convention: EntryConventionMode::Cobol,
            body: region,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = state.module.body().append_operation(op);
    finish_ok((), state)
}

/// Records nested program containment and `INITIAL`/`CHAINING`/`PRIMARY` markers for `prog_ctx.prog`.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn register_program_m11_markers_and_tree(
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    let is_nonrec_init = prog_ctx.prog.initial_state == HirInitialState::ResetInitial
        && prog_ctx.prog.recursivity != HirRecursivity::Recursive;
    let has_chaining = prog_ctx
        .prog
        .using_params
        .iter()
        .any(|p| p.source == HirParamSource::Chaining);
    let prog_u32 = prog_ctx.prog.id.as_u32();
    let any_ids = collect_prog_any_length_item_ids(prog_ctx.prog);

    let mut new_markers: Vec<String> = Vec::new();
    let mut new_anylen_globals: Vec<String> = Vec::new();
    let mut alias_wrappers: Vec<(String, String)> = Vec::new();
    {
        let mut entry = state.m11_rules.borrow_mut();
        if entry.active_unit_id != Some(prog_u32) {
            entry.active_unit_id = Some(prog_u32);
            entry.any_len_ssa_ptrs.clear();
            entry.pointer_ssa_ptrs.clear();
            entry.narg_ssa_ptrs.clear();
            entry.patched_ops.clear();
        }
        for &aid in &any_ids {
            let _ignored = entry.any_len_items.insert((prog_u32, aid));
            let gsym = any_len_global_sym(prog_u32, aid);
            if entry.emitted_markers.insert(gsym.clone()) {
                new_anylen_globals.push(gsym);
            }
        }
        let is_top_level = !entry.contained.contains_key(&prog_ctx.canon_sym);
        let parent_c = entry
            .contained
            .get(&prog_ctx.canon_sym)
            .map(|(p, _)| p.clone());
        collect_containment_subtree(
            prog_ctx.prog,
            parent_c.as_deref(),
            state,
            &mut entry,
            &mut alias_wrappers,
        );
        if is_nonrec_init || has_chaining {
            let _ignored = entry.guarded_targets.insert(prog_ctx.canon_sym.clone());
        }
        for (cond, prefix) in [
            (
                is_top_level && !prog_ctx.is_udf_unit(),
                "__coblang_primary_",
            ),
            (is_nonrec_init, "__coblang_nonrec_init_"),
            (has_chaining, "__coblang_chaining_"),
        ] {
            if cond {
                let m = format!("{prefix}{}", prog_ctx.canon_sym);
                if entry.emitted_markers.insert(m.clone()) {
                    new_markers.push(m);
                }
            }
        }
    }

    emit_registered_anylen_and_marker_stubs(
        &new_anylen_globals,
        &new_markers,
        &alias_wrappers,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits newly discovered `ANY LENGTH` size globals, marker stubs, and `AS` alias wrappers.
///
/// # Arguments
///
/// * `new_anylen_globals` - Newly discovered `__cobol_anylen_*` symbol names.
/// * `new_markers` - Newly discovered exported marker stub names.
/// * `alias_wrappers` - Newly discovered `(target_canon, alias_sym)` pairs.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `build`, `emit_exported_marker_or_alias_stub` or a downstream fallible operation fails.
pub(super) fn emit_registered_anylen_and_marker_stubs(
    new_anylen_globals: &[String],
    new_markers: &[String],
    alias_wrappers: &[(String, String)],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
    loc: Location<'_>,
) -> Result<()> {
    for gsym in new_anylen_globals {
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: gsym,
                storage_kind: StorageKind::Working,
                byte_size: 8,
                alignment: 8,
                init_bytes: &[0; 8],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = state.module.body().append_operation(op);
    }
    let stem: String = prog_ctx
        .canon_sym
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    for (idx, sym) in new_markers.iter().enumerate() {
        let tag = format!("mk_{stem}_{}_{idx}", prog_ctx.prog.id.as_u32());
        keep_unit(
            emit_exported_marker_or_alias_stub(&tag, sym, None, "__coblang_rc_0", state, loc),
            state,
        );
    }
    for (idx, (target_c, alias_sym)) in alias_wrappers.iter().enumerate() {
        let tag = format!("as_{stem}_{}_{idx}", prog_ctx.prog.id.as_u32());
        keep_unit(
            emit_exported_marker_or_alias_stub(
                &tag,
                alias_sym,
                Some(target_c),
                "__coblang_rc_0",
                state,
                loc,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Finds the byte index of the first unquoted `.` in `text`, or `text.len()` if absent.
///
/// # Arguments
///
/// * `text` - Source slice starting at `PROGRAM-ID`.
#[must_use]
pub(super) fn find_unquoted_period(text: &str) -> usize {
    let mut active_quote: Option<u8> = None;
    for (idx, b) in text.bytes().enumerate() {
        if let Some(q) = active_quote {
            if b == q {
                active_quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            active_quote = Some(b);
        } else if b == b'.' {
            return idx;
        }
    }
    text.len()
}

/// Extracts the case-preserved `PROGRAM-ID` identifier or literal at `prog.span` when present.
///
/// # Arguments
///
/// * `prog` - Inspected [`HirProgram`].
/// * `state` - Module lowering state.
#[must_use]
pub(super) fn extract_program_id_raw_name(
    prog: &HirProgram,
    state: &ModuleLowerState<'_, '_>,
) -> Option<String> {
    state
        .source_map
        .get_file(prog.span.file_id)
        .ok()
        .and_then(|file| {
            let start = usize::try_from(prog.span.start.as_u32()).unwrap_or(0);
            let src = file.content();
            let window_end = start.saturating_add(512).min(src.len());
            let raw_head = src.get(start..window_end).unwrap_or("");
            let raw_upper = raw_head.to_ascii_uppercase();
            raw_upper.find("PROGRAM-ID").and_then(|pid_off| {
                let after_kw = raw_head.get(pid_off + "PROGRAM-ID".len()..).unwrap_or("");
                let trimmed_kw = after_kw.trim_start();
                let after_pid_dot = trimmed_kw
                    .strip_prefix('.')
                    .unwrap_or(trimmed_kw)
                    .trim_start();
                let first = after_pid_dot.chars().next().unwrap_or(' ');
                if first == '"' || first == '\'' {
                    let inner = after_pid_dot.get(1..).unwrap_or("");
                    return inner.find(first).map(|end_q| {
                        let unq = inner.get(..end_q).unwrap_or("");
                        let trimmed = unq.trim_matches(' ');
                        (if trimmed.is_empty() { unq } else { trimmed }).to_owned()
                    });
                }
                let end_w = after_pid_dot
                    .find(|c: char| c.is_ascii_whitespace() || c == '.')
                    .unwrap_or(after_pid_dot.len());
                let tok = after_pid_dot.get(..end_w).unwrap_or("");
                (!tok.is_empty()).then(|| tok.to_owned())
            })
        })
}

/// Inspects source text at `prog.span` for an explicit `PROGRAM-ID. name AS "literal"` alias.
///
/// # Arguments
///
/// * `prog` - Inspected [`HirProgram`].
/// * `state` - Module lowering state.
#[must_use]
pub(super) fn extract_program_id_as_literal(
    prog: &HirProgram,
    state: &ModuleLowerState<'_, '_>,
) -> Option<String> {
    state
        .source_map
        .get_file(prog.span.file_id)
        .ok()
        .and_then(|file| {
            let start = usize::try_from(prog.span.start.as_u32()).unwrap_or(0);
            let src = file.content();
            let window_end = start.saturating_add(512).min(src.len());
            let raw_head = src.get(start..window_end).unwrap_or("");
            let raw_upper = raw_head.to_ascii_uppercase();
            let pid_off = raw_upper.find("PROGRAM-ID").unwrap_or(0);
            let after_kw = raw_head.get(pid_off + "PROGRAM-ID".len()..).unwrap_or("");
            let trimmed_kw = after_kw.trim_start();
            let after_pid_dot = trimmed_kw.strip_prefix('.').unwrap_or(trimmed_kw);
            let period_end = find_unquoted_period(after_pid_dot);
            let clause = after_pid_dot.get(..period_end).unwrap_or("");
            let upper = clause.to_ascii_uppercase();
            let mut search_from = 0_usize;
            while let Some(rel) = upper.get(search_from..).unwrap_or("").find("AS") {
                let idx = search_from + rel;
                let prev_ok = idx == 0
                    || upper
                        .as_bytes()
                        .get(idx - 1)
                        .is_some_and(u8::is_ascii_whitespace);
                let after = idx + 2;
                let next_ok = upper
                    .as_bytes()
                    .get(after)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'"' || *b == b'\'');
                if prev_ok && next_ok {
                    let rest = clause.get(after..).unwrap_or("").trim_start();
                    if let Some(quote) = rest.chars().next()
                        && (quote == '"' || quote == '\'')
                    {
                        let inner = rest.get(1..).unwrap_or("");
                        if let Some(end_q) = inner.find(quote) {
                            return Some(inner.get(..end_q).unwrap_or("").to_owned());
                        }
                    }
                }
                search_from = after;
            }
            None
        })
}

/// Inspects source text at `child.span` for the `COMMON` attribute keyword on a nested `PROGRAM-ID`.
///
/// # Arguments
///
/// * `child` - Nested [`coblang_hir::HirProgram`].
/// * `state` - Module lowering state.
#[must_use]
pub(super) fn is_common_nested_prog(child: &HirProgram, state: &ModuleLowerState<'_, '_>) -> bool {
    let Ok(file) = state.source_map.get_file(child.span.file_id) else {
        return false;
    };
    let start = usize::try_from(child.span.start.as_u32()).unwrap_or(0);
    let src = file.content();
    let window_end = start.saturating_add(240).min(src.len());
    let head = src.get(start..window_end).unwrap_or("");
    let before_div = head
        .to_ascii_uppercase()
        .split("ENVIRONMENT")
        .next()
        .unwrap_or("")
        .split("DATA")
        .next()
        .unwrap_or("")
        .split("PROCEDURE")
        .next()
        .unwrap_or("")
        .to_owned();
    before_div
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|tok| tok == "COMMON")
}

/// Returns `true` when `root_id` belongs to `LOCAL-STORAGE` (either directly or as an `INDEXED BY`
/// index item owned by a `LOCAL-STORAGE` `OCCURS` table, e.g. `0011_local_storage_3`).
///
/// # Arguments
///
/// * `root_id` - Candidate root [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub(super) fn is_local_storage_or_index_root(root_id: DataItemId, prog: &HirProgram) -> bool {
    let Some(item) = prog.data_items.get(root_id.as_u32() as usize) else {
        return false;
    };
    if item.section == HirStorageSection::LocalStorage {
        return true;
    }
    if item.ty == HirType::Index {
        return prog.data_items.iter().any(|di| {
            di.section == HirStorageSection::LocalStorage
                && di
                    .dimensions
                    .iter()
                    .any(|occ| occ.indexed_by.contains(&root_id))
        });
    }
    false
}

/// Returns `true` when `prog_ctx` has non-recursive `DirectBuffer` `LOCAL-STORAGE` roots saved via `M13RecFrame`.
///
/// # Arguments
///
/// * `prog_ctx` - Program lowering context.
#[must_use]
pub(super) fn has_saved_direct_local_storage(prog_ctx: &ProgramLowerCtx<'_, '_, '_>) -> bool {
    if prog_ctx.is_udf_unit() || prog_ctx.prog.recursivity == HirRecursivity::Recursive {
        return false;
    }
    prog_ctx.storage.roots.iter().any(|root| {
        root.backing == RootBackingKind::DirectBuffer
            && is_local_storage_or_index_root(root.root_id, prog_ctx.prog)
    })
}

/// Emits Milestone M11 program entry startup: `LOCAL-STORAGE` / `IS INITIAL` / `CANCEL` state reset,
/// `NUMBER-OF-CALL-PARAMETERS` sync, and `PROCEDURE DIVISION USING / CHAINING` parameter binding.
///
/// # Arguments
///
/// * `block` - Program entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn emit_m11_program_entry_prologue<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    keep_unit(
        register_program_m11_markers_and_tree(prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_storage_reinit_and_cancel_check(block, prog_ctx, state, loc),
        state,
    );
    keep_unit(
        emit_narg_special_register_sync(block, prog_ctx, state, loc),
        state,
    );
    emit_formal_params_prologue(block, prog_ctx, state, loc)
}

/// Reinitializes `LOCAL-STORAGE` (and `IS INITIAL` `WORKING-STORAGE`) on every entry and checks
/// `@__cobol_cancel_pending_<canon_sym>` to restore `WORKING-STORAGE` after `CANCEL`.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call`, `apply_based_root_value_image` or a downstream fallible operation fails.
pub(super) fn emit_storage_reinit_and_cancel_check<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let is_initial = prog_ctx.prog.initial_state == HirInitialState::ResetInitial
        || (prog_ctx.prog.formatting.display_style == coblang_hir::HirDisplayStyle::IsoPicWidth
            && prog_ctx.prog.formatting.default_byte.is_some());
    let save_local = has_saved_direct_local_storage(prog_ctx);
    if save_local {
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13RecFrameBegin,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let mut cancel_ws_roots = Vec::new();
    for root in &prog_ctx.storage.roots {
        if root.backing != RootBackingKind::DirectBuffer {
            continue;
        }
        let is_ls = is_local_storage_or_index_root(root.root_id, prog_ctx.prog);
        let sec = prog_ctx
            .prog
            .data_items
            .get(root.root_id.as_u32() as usize)
            .map(|it| it.section);
        if is_ls || is_initial {
            let r_ptr = emit_storage_ptr(
                &root.sym_name,
                0,
                root.byte_size.max(1),
                block,
                prog_ctx,
                state,
                loc,
            );
            if save_local && is_ls {
                let sz_v = emit_i64(
                    i64::from(root.byte_size.max(1)),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                let _ignored = emit_rt_call(
                    RtDispatchTarget::M13RecFrameSave,
                    &[r_ptr, sz_v],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            keep_unit(
                apply_based_root_value_image(r_ptr, root, block, prog_ctx, state, loc),
                state,
            );
        } else if sec == Some(HirStorageSection::WorkingStorage) {
            cancel_ws_roots.push(root);
        }
    }
    if cancel_ws_roots.is_empty() {
        return finish_ok((), state);
    }
    emit_cancel_pending_ws_restore(&cancel_ws_roots, block, prog_ctx, state, loc)
}

/// Checks `@__cobol_cancel_pending_<canon_sym>` at program entry and restores `cancel_ws_roots` when set.
///
/// # Arguments
///
/// * `cancel_ws_roots` - Direct `WORKING-STORAGE` roots to reinitialize after `CANCEL`.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_storage_ptr`, `apply_based_root_value_image` or a downstream fallible operation fails.
pub(super) fn emit_cancel_pending_ws_restore<'ctx, 'b, 'e: 'b>(
    cancel_ws_roots: &[&RootStorageRecord],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let flag_sym = format!("__cobol_cancel_pending_{}", prog_ctx.canon_sym);
    let flag_ptr = emit_storage_ptr(&flag_sym, 0, 1, block, prog_ctx, state, loc);
    let flag_val = append_val(
        block,
        llvm::load(raw, flag_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let z_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let is_cancelled = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, flag_val, z_i8, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let _ignored = then_blk.append_operation(llvm::store(
        raw,
        z_i8,
        flag_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    for root in cancel_ws_roots {
        let r_ptr = emit_storage_ptr(
            &root.sym_name,
            0,
            root.byte_size.max(1),
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            apply_based_root_value_image(r_ptr, root, &then_blk, prog_ctx, state, loc),
            state,
        );
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_cancelled, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Populates the `NUMBER-OF-CALL-PARAMETERS` special register at program entry when declared.
///
/// # Arguments
///
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_storage_ptr`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_narg_special_register_sync<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let narg_loc = prog_ctx
        .prog
        .data_items
        .iter()
        .find_map(|it| {
            if it.section == HirStorageSection::SpecialRegister
                && it
                    .name
                    .and_then(|s| state.interner.resolve_canonical(s).ok())
                    == Some("NUMBER-OF-CALL-PARAMETERS")
            {
                Some(it.id)
            } else {
                None
            }
        })
        .and_then(|id| prog_ctx.storage.items.get(id.as_u32() as usize))
        .and_then(Option::as_ref);
    let Some(item_loc) = narg_loc else {
        return Ok(());
    };
    let reg_ptr = emit_storage_ptr(
        &item_loc.root_storage_sym,
        item_loc.base_byte_offset,
        4,
        block,
        prog_ctx,
        state,
        loc,
    );
    let narg_i32 = emit_rt_call(
        RtDispatchTarget::CurrentNarg,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        narg_i32,
        reg_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    finish_ok((), state)
}

/// Initializes the `RETURNING` slot at call-frame ordinal `0` on entry to a `FUNCTION-ID` unit.
///
/// # Arguments
///
/// * `null_ptr` - Zero `!llvm.ptr` SSA constant.
/// * `block` - Entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_udf_returning_prologue<'ctx, 'b, 'e: 'b>(
    null_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if prog_ctx.is_udf_unit()
        && let Some(ret_id) = prog_ctx.prog.returning_item
        && let Some(Some(ret_loc)) = prog_ctx.storage.items.get(ret_id.as_u32() as usize)
    {
        let raw = state.ctx.raw();
        let zero_idx = emit_i64(0, block, prog_ctx, state, loc);
        let ret_ptr = emit_rt_call(
            RtDispatchTarget::GetCallParam,
            &[zero_idx, null_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        let slot_ptr =
            emit_storage_ptr(&ret_loc.root_storage_sym, 0, 8, block, prog_ctx, state, loc);
        let _ignored = block.append_operation(llvm::store(
            raw,
            ret_ptr,
            slot_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let init_img = prog_ctx
            .storage
            .roots
            .get(ret_loc.root_idx)
            .map_or(&[][..], |r| r.init.static_image_slice());
        let root_byte_size = prog_ctx
            .storage
            .roots
            .get(ret_loc.root_idx)
            .map_or(1, |r| r.byte_size.max(1));
        if init_img.is_empty() {
            let fill_byte: u8 = if matches!(
                ret_loc.field_spec.desc.ty.category(),
                DataCategory::Alphanumeric
                    | DataCategory::Alphabetic
                    | DataCategory::AlphanumericEdited
                    | DataCategory::NumericEdited
            ) {
                b' '
            } else {
                0
            };
            let fill_len = usize::try_from(root_byte_size).unwrap_or(1);
            let fill_vec = vec![fill_byte; fill_len];
            let (fp, fl) = emit_const_slice(&fill_vec, block, prog_ctx, state, loc);
            keep_unit(
                emit_raw_memcpy(ret_ptr, fp, fl, block, prog_ctx, state, loc),
                state,
            );
        } else {
            let (ip, il) = emit_const_slice(init_img, block, prog_ctx, state, loc);
            keep_unit(
                emit_raw_memcpy(ret_ptr, ip, il, block, prog_ctx, state, loc),
                state,
            );
        }
    }
}
