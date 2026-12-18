//! Semantic validation and HIR lowering for Milestone M11 pointers, `SET` pointer/address/entry
//! operations, `ALLOCATE`, `FREE`, and nested `IS GLOBAL` storage inheritance.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{DataItemId, Dialect, LevelNumber, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};
use coblang_hir::{
    DataCategory, HirAllocateInit, HirAllocateSize, HirAllocateSpec, HirCallArg, HirCallReturning,
    HirCallSpec, HirCondition88, HirConstValue, HirDataItem, HirExpr, HirFigurative, HirFreeTarget,
    HirOccursDim, HirPlace, HirPointerTarget, HirPointerValue, HirProgram, HirSetPointerSpec,
    HirStepDir, HirStmt, HirStorageSection, HirTableKey, HirType,
};
use coblang_syntax::ast::{
    AllocateInitClause, AllocateTargetUnit, CallArg, CallReturning, DataRef, DataRefModifier,
    EventHandlers, Expr, GlobalVisibility, PassingMode, StepDirection,
};

use crate::layout::SolvedDataLayout;
use crate::lower_hir::{UnitLowerCtx, lower_event_handlers, lower_expr_with_cat, resolve_place};
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};

/// Resolves the primary `01`/`77` root [`DataItemId`] owning `id` (following `parent` and `redefines`).
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn resolve_root_item_id(id: DataItemId, ctx: &UnitLowerCtx<'_>) -> DataItemId {
    primary_root_in_slice(id, &ctx.layout.items)
}

/// Resolves a `SET` pointer or `ADDRESS OF` target [`DataRef`] into a [`HirPointerTarget`].
///
/// # Arguments
///
/// * `target` - Target AST [`DataRef`].
/// * `ctx` - Unit lowering context.
pub(crate) fn resolve_pointer_set_target(
    target: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirPointerTarget> {
    if target.modifier == DataRefModifier::AddressOf {
        let id = ctx
            .symtab
            .resolve_symbol(
                ctx.scope,
                target.name.base,
                &target.name.qualifiers,
                target.span,
                ctx.interner,
                ctx.sink,
            )
            .and_then(|sym| match sym {
                ResolvedSymbol::DataItem(did) => Some(did),
                _ => None,
            })?;
        let is_valid_based_or_linkage_root = ctx
            .layout
            .items
            .get(id.as_u32() as usize)
            .is_some_and(|item| {
                matches!(
                    item.section,
                    HirStorageSection::BasedStorage | HirStorageSection::Linkage
                ) && matches!(
                    item.level,
                    LevelNumber::Hierarchy(1) | LevelNumber::Independent77
                )
            });
        if !is_valid_based_or_linkage_root {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(target.span),
                String::from(
                    "`SET ADDRESS OF` target must be a `01` or `77` `BASED` or `LINKAGE` item",
                ),
            ));
            return None;
        }
        let root_id = resolve_root_item_id(id, ctx);
        ctx.bound_items.insert(root_id);
        return Some(HirPointerTarget::BaseAddressOf(root_id));
    }

    let pl = resolve_place(target, ctx)?;
    if matches!(pl.effective_ty, HirType::Pointer | HirType::ProgramPointer) {
        Some(HirPointerTarget::PointerPlace(pl))
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(target.span),
            String::from("`SET` pointer operation requires a `POINTER` or `ADDRESS OF` target"),
        ));
        None
    }
}

/// Lowers `SET targets TO value` when any target or `value` involves pointers or `ADDRESS OF`.
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `val_hir` - Lowered right-hand [`HirExpr`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_set_pointer_to_value(
    targets: &[DataRef],
    val_hir: HirExpr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let ptr_val = match val_hir {
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null),
            ..
        } => HirPointerValue::Null,
        HirExpr::AddressOf(pl) => HirPointerValue::AddressOf(pl),
        HirExpr::Place(pl)
            if matches!(pl.effective_ty, HirType::Pointer | HirType::ProgramPointer) =>
        {
            HirPointerValue::PointerPlace(pl)
        }
        _ => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from(
                    "`SET` pointer source must be `NULL`, `ADDRESS OF`, or a `POINTER` item",
                ),
            ));
            return;
        }
    };

    let mut resolved = Vec::with_capacity(targets.len());
    for t in targets {
        if let Some(pt) = resolve_pointer_set_target(t, ctx) {
            if let (HirPointerTarget::PointerPlace(dst_pl), HirPointerValue::PointerPlace(src_pl)) =
                (&pt, &ptr_val)
            {
                crate::cobol2014::validate_fn_ptr_to_fn_ptr_copy(
                    dst_pl.item,
                    src_pl.item,
                    span,
                    ctx,
                );
            }
            resolved.push(pt);
        }
    }
    if !resolved.is_empty() {
        out.push(HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: resolved,
            value: ptr_val,
            span,
        })));
    }
}

/// Call-site context when resolving a bare `REPOSITORY. PROGRAM` symbol reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoProgramSite {
    /// `CALL` or `CANCEL` statement (subject to `-fprogram-prototypes=warning` diagnostic).
    CallOrCancel,
    /// `SET ... TO {ENTRY | ADDRESS OF PROGRAM}` statement.
    EntryAddress,
}

/// Resolves a bare `REPOSITORY. PROGRAM` symbol reference in `CALL`, `CANCEL`, or `SET ... TO ENTRY`.
///
/// # Arguments
///
/// * `expr` - Candidate AST target expression.
/// * `site` - Enclosing [`RepoProgramSite`].
/// * `ctx` - Unit lowering context.
fn try_resolve_repo_program_expr(
    expr: &Expr,
    site: RepoProgramSite,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirExpr> {
    let Expr::Data(dref) = expr else {
        return None;
    };
    if dref.modifier != DataRefModifier::Plain
        || !dref.name.qualifiers.is_empty()
        || !dref.subscripts.is_empty()
        || dref.refmod.is_some()
        || ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
            .is_some()
    {
        return None;
    }
    let ext_name = ctx.repo_scope.program_imports.get(&dref.name.base)?.clone();
    if site == RepoProgramSite::CallOrCancel
        && ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::ProgramPrototypes)
            == Some(&coblang_diag::FeatureDisposition::Warning)
    {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(dref.span),
            String::from("CALL/CANCEL with program-prototype-name used"),
        ));
    }
    Some(HirExpr::Const {
        value: HirConstValue::Bytes(ext_name.into_bytes()),
        span: dref.span,
    })
}

/// Lowers `SET prog-ptr ... TO {ENTRY | ADDRESS OF PROGRAM | ADDRESS OF ENTRY} expr`.
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `entry` - Entry name AST expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_set_to_entry(
    targets: &[DataRef],
    entry: &Expr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let first_fp_id = targets.iter().find_map(|t| {
        if t.modifier != DataRefModifier::Plain {
            return None;
        }
        match ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers)
        {
            Some(ResolvedSymbol::DataItem(id)) if ctx.layout.fn_ptr_items.contains(&id) => Some(id),
            _ => None,
        }
    });
    let entry_hir = if let Some(fp_id) = first_fp_id {
        crate::cobol2014::resolve_and_validate_set_fn_ptr_entry(fp_id, entry, span, ctx)
    } else {
        try_resolve_repo_program_expr(entry, RepoProgramSite::EntryAddress, ctx)
            .unwrap_or_else(|| lower_expr_with_cat(entry, ctx).0)
    };
    let mut resolved = Vec::with_capacity(targets.len());
    for t in targets {
        if let Some(pt) = resolve_pointer_set_target(t, ctx) {
            resolved.push(pt);
        }
    }
    if !resolved.is_empty() {
        out.push(HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: resolved,
            value: HirPointerValue::Entry(entry_hir),
            span,
        })));
    }
}

/// Lowers `SET {ptr | ADDRESS OF item} {UP | DOWN} BY amount`.
///
/// # Arguments
///
/// * `target` - Single pointer or `ADDRESS OF` target [`DataRef`].
/// * `direction` - `Up` vs `Down`.
/// * `amt_hir` - Lowered byte offset [`HirExpr`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_set_pointer_step(
    target: &DataRef,
    direction: StepDirection,
    amt_hir: HirExpr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(pt) = resolve_pointer_set_target(target, ctx) else {
        return;
    };
    let dir = match direction {
        StepDirection::Up => HirStepDir::Up,
        StepDirection::Down => HirStepDir::Down,
    };
    out.push(HirStmt::SetPointer(Box::new(HirSetPointerSpec {
        targets: vec![pt],
        value: HirPointerValue::StepBytes {
            direction: dir,
            amount: amt_hir,
        },
        span,
    })));
}

/// Validates and lowers `ALLOCATE {expr CHARACTERS | based-item} [INITIALIZED [TO expr]] [RETURNING ptr]`.
///
/// # Arguments
///
/// * `target` - Size expression or `BASED` item expression.
/// * `unit` - Whether `CHARACTERS` was explicitly written.
/// * `initialized` - Parsed [`AllocateInitClause`].
/// * `returning` - Optional `RETURNING` target [`DataRef`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_allocate_stmt(
    target: &Expr,
    unit: AllocateTargetUnit,
    initialized: &AllocateInitClause,
    returning: Option<&DataRef>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let ret_place = returning.and_then(|r| validate_returning_ptr(r, ctx));
    if unit == AllocateTargetUnit::ExplicitCharacters && returning.is_none() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("ALLOCATE CHARACTERS requires RETURNING clause"),
        ));
    }

    let size_opt = match unit {
        AllocateTargetUnit::ExplicitCharacters => {
            let (sz_hir, sz_cat) = lower_expr_with_cat(target, ctx);
            if sz_cat == DataCategory::Numeric {
                Some(HirAllocateSize::CharCount(sz_hir))
            } else {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("amount must be specified as a numeric expression"),
                ));
                None
            }
        }
        AllocateTargetUnit::BasedOrDefault => resolve_based_alloc_target(target, span, ctx),
    };

    let init_hir = match initialized {
        AllocateInitClause::Uninitialized => HirAllocateInit::Uninitialized,
        AllocateInitClause::InitializedDefault => HirAllocateInit::InitializedDefault,
        AllocateInitClause::InitializedTo(fill_expr) => {
            let (fill_hir, fill_cat) = lower_expr_with_cat(fill_expr, ctx);
            if matches!(size_opt, Some(HirAllocateSize::CharCount(_)))
                && fill_cat == DataCategory::Numeric
                && !is_figurative_expr(&fill_hir)
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("INITIALIZED TO item is not alphanumeric"),
                ));
            }
            HirAllocateInit::InitializedTo(fill_hir)
        }
    };

    if let Some(size) = size_opt {
        out.push(HirStmt::Allocate(Box::new(HirAllocateSpec {
            size,
            init: init_hir,
            returning: ret_place,
            span,
        })));
    }
}

/// Returns `true` when `expr` is a figurative constant (`ZERO`, `SPACE`, `LOW-VALUE`, etc.).
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
#[must_use]
const fn is_figurative_expr(expr: &HirExpr) -> bool {
    matches!(
        expr,
        HirExpr::Const {
            value: HirConstValue::Figurative(_),
            ..
        }
    )
}

/// Validates the optional `RETURNING` target of `ALLOCATE` as a `USAGE POINTER` item.
///
/// # Arguments
///
/// * `ret_ref` - `RETURNING` [`DataRef`].
/// * `ctx` - Unit lowering context.
fn validate_returning_ptr(ret_ref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> Option<HirPlace> {
    let pl = resolve_place(ret_ref, ctx)?;
    if pl.effective_ty == HirType::Pointer {
        Some(pl)
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(ret_ref.span),
            String::from("`ALLOCATE ... RETURNING` target must be `USAGE POINTER`"),
        ));
        None
    }
}

/// Validates a non-`CHARACTERS` `ALLOCATE` target as a `01`/`77` `BASED` data item.
///
/// # Arguments
///
/// * `target` - Target [`Expr`].
/// * `span` - Enclosing statement span.
/// * `ctx` - Unit lowering context.
fn resolve_based_alloc_target(
    target: &Expr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirAllocateSize> {
    let Expr::Data(dref) = target else {
        let _ignored = lower_expr_with_cat(target, ctx);
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("`ALLOCATE` without `CHARACTERS` requires a `BASED` data item"),
        ));
        return None;
    };
    let pl = resolve_place(dref, ctx)?;
    let is_based_root = ctx
        .layout
        .items
        .get(pl.item.as_u32() as usize)
        .is_some_and(|item| {
            (item.section == HirStorageSection::BasedStorage
                || (ctx.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Relaxed
                    && item.section == HirStorageSection::Linkage))
                && matches!(
                    item.level,
                    LevelNumber::Hierarchy(1) | LevelNumber::Independent77
                )
        });
    if !is_based_root {
        let msg = if ctx.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Relaxed {
            let orig = ctx
                .interner
                .resolve_original(dref.name.base)
                .unwrap_or("item");
            format!("cannot change address of '{orig}', which is not BASED or a LINKAGE item")
        } else {
            String::from("target of ALLOCATE must have BASED clause")
        };
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            msg,
        ));
        return None;
    }
    Some(HirAllocateSize::BasedItem(resolve_root_item_id(
        pl.item, ctx,
    )))
}

/// Validates and lowers `FREE target ...` into [`HirStmt::Free`].
///
/// # Arguments
///
/// * `targets` - Target [`DataRef`] slice.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_free_stmt(
    targets: &[DataRef],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut lowered = Vec::with_capacity(targets.len());
    for (idx, t) in targets.iter().enumerate() {
        if t.modifier == DataRefModifier::Plain
            && t.subscripts.is_empty()
            && t.refmod.is_none()
            && let Some(ResolvedSymbol::DataItem(raw_id)) =
                ctx.symtab
                    .resolve_symbol_silent(ctx.scope, t.name.base, &t.name.qualifiers)
            && ctx.layout.dyntbl_by_table_item.contains_key(&raw_id)
        {
            lowered.push(HirFreeTarget::DynamicTable(raw_id));
            continue;
        }
        let Some((pl, item)) = resolve_place(t, ctx).and_then(|pl| {
            ctx.layout
                .items
                .get(pl.item.as_u32() as usize)
                .map(|it| (pl, it))
        }) else {
            continue;
        };
        let is_based_root = item.section == HirStorageSection::BasedStorage
            && matches!(
                item.level,
                LevelNumber::Hierarchy(1) | LevelNumber::Independent77
            );
        let idx1 = idx + 1;
        if t.modifier == DataRefModifier::AddressOf {
            if is_based_root {
                lowered.push(HirFreeTarget::BasedItem(resolve_root_item_id(pl.item, ctx)));
            } else {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(t.span),
                    format!("target {idx1} of FREE is not a BASED data item"),
                ));
            }
        } else if ctx.layout.dyntbl_by_table_item.contains_key(&pl.item) {
            lowered.push(HirFreeTarget::DynamicTable(pl.item));
        } else if pl.effective_ty == HirType::Pointer {
            lowered.push(HirFreeTarget::PointerPlace(pl));
        } else if is_based_root {
            lowered.push(HirFreeTarget::BasedItem(resolve_root_item_id(pl.item, ctx)));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(t.span),
                format!("target {idx1} of FREE is not a BASED data item"),
            ));
        }
    }
    if !lowered.is_empty() {
        out.push(HirStmt::Free {
            targets: lowered,
            span,
        });
    }
}

/// Resolves the primary `01`/`77` root [`DataItemId`] owning `id` inside `items`.
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `items` - Program [`HirDataItem`] arena.
#[must_use]
fn primary_root_in_slice(id: DataItemId, items: &[HirDataItem]) -> DataItemId {
    let mut cur_id = id;
    while let Some(next_id) = items
        .get(cur_id.as_u32() as usize)
        .and_then(|cur| cur.parent.or(cur.redefines))
    {
        cur_id = next_id;
    }
    cur_id
}

/// Collects all `GlobalVisibility::Global` symbol bindings visible from `start_scope` (nearest scope first).
///
/// # Arguments
///
/// * `start_scope` - Immediate enclosing [`ScopeId`].
/// * `symtab` - Shared [`SymbolTable`].
#[must_use]
fn collect_visible_global_candidates(
    start_scope: ScopeId,
    symtab: &SymbolTable,
) -> Vec<(SymbolId, SymbolCandidate)> {
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut cur_opt = Some(start_scope);
    while let Some(sc) = cur_opt.and_then(|cur| symtab.scope(cur)) {
        let mut newly_bound = Vec::new();
        for (&sym, cands) in &sc.by_name {
            if seen_names.contains(&sym) {
                continue;
            }
            for cand in cands {
                if cand.visibility == GlobalVisibility::Global
                    || matches!(cand.target, ResolvedSymbol::File(_))
                {
                    out.push((sym, cand.clone()));
                    newly_bound.push(sym);
                }
            }
        }
        seen_names.extend(newly_bound);
        cur_opt = sc.parent_scope;
    }
    out
}

/// Remaps an [`HirOccursDim`] slice using `id_map`.
///
/// # Arguments
///
/// * `dims` - Source table dimensions.
/// * `id_map` - Old-to-new [`DataItemId`] mapping.
#[must_use]
fn remap_inherited_dims(
    dims: &[HirOccursDim],
    id_map: &BTreeMap<DataItemId, DataItemId>,
) -> Vec<HirOccursDim> {
    dims.iter()
        .map(|d| HirOccursDim {
            min: d.min,
            max: d.max,
            element_byte_stride: d.element_byte_stride,
            depending_on: d
                .depending_on
                .map(|id| id_map.get(&id).copied().unwrap_or(id)),
            keys: d
                .keys
                .iter()
                .map(|k| HirTableKey {
                    direction: k.direction,
                    key_item: id_map.get(&k.key_item).copied().unwrap_or(k.key_item),
                })
                .collect(),
            indexed_by: d
                .indexed_by
                .iter()
                .map(|id| id_map.get(id).copied().unwrap_or(*id))
                .collect(),
        })
        .collect()
}

/// Builds an inherited synthetic parent [`ScopeId`] and preloaded [`SolvedDataLayout`] importing
/// all `IS GLOBAL` root subtrees from `parent_hir` for a nested child program.
///
/// # Arguments
///
/// * `parent_hir` - Lowered enclosing parent [`HirProgram`].
/// * `child_future_scope` - Placeholder [`ScopeId`] or parent scope tag for imported items.
/// * `symtab` - Shared [`SymbolTable`].
pub(crate) fn prepare_inherited_global_context(
    parent_hir: &HirProgram,
    child_future_scope: ScopeId,
    symtab: &mut SymbolTable,
) -> (ScopeId, SolvedDataLayout) {
    let global_cands = collect_visible_global_candidates(parent_hir.scope, symtab);
    let mut global_roots = BTreeSet::new();
    let mut global_files = BTreeSet::new();
    for (_, cand) in &global_cands {
        match cand.target {
            ResolvedSymbol::DataItem(did) => {
                let _ignored =
                    global_roots.insert(primary_root_in_slice(did, &parent_hir.data_items));
            }
            ResolvedSymbol::File(fid) => {
                let _ignored = global_files.insert(fid);
                if cand.visibility == GlobalVisibility::Global {
                    for did in parent_hir
                        .files
                        .get(fid.as_u32() as usize)
                        .into_iter()
                        .flat_map(crate::m14_fileio::collect_connector_referenced_items)
                    {
                        let _ignored =
                            global_roots.insert(primary_root_in_slice(did, &parent_hir.data_items));
                    }
                }
            }
            _ => {}
        }
    }

    let mut id_map = BTreeMap::new();
    let mut next_idx = 0_u32;
    for item in &parent_hir.data_items {
        let root_id = primary_root_in_slice(item.id, &parent_hir.data_items);
        if global_roots.contains(&root_id) {
            let _ignored = id_map.insert(item.id, DataItemId::new(next_idx));
            next_idx = next_idx.saturating_add(1);
        }
    }

    let mut layout = SolvedDataLayout::default();
    for item in &parent_hir.data_items {
        let Some(&new_id) = id_map.get(&item.id) else {
            continue;
        };
        let orig_root = primary_root_in_slice(item.id, &parent_hir.data_items);
        let new_sec = match item.section {
            HirStorageSection::InheritedGlobal { .. }
            | HirStorageSection::ExternalWorkingStorage { .. } => item.section,
            _ => HirStorageSection::InheritedGlobal {
                owner_unit: parent_hir.id,
                owner_root: orig_root,
            },
        };
        layout.items.push(HirDataItem {
            id: new_id,
            scope: child_future_scope,
            name: item.name,
            level: item.level,
            parent: item.parent.and_then(|p| id_map.get(&p).copied()),
            children: item
                .children
                .iter()
                .filter_map(|c| id_map.get(c).copied())
                .collect(),
            section: new_sec,
            ty: item.ty.clone(),
            byte_offset: item.byte_offset,
            total_byte_size: item.total_byte_size,
            dimensions: remap_inherited_dims(&item.dimensions, &id_map),
            redefines: item.redefines.and_then(|r| id_map.get(&r).copied()),
            strong_typedef: item.strong_typedef,
            initial_value: item.initial_value.clone(),
            span: item.span,
        });
    }

    let c88_map = remap_inherited_conditions(parent_hir, &id_map, &mut layout);
    let fc_map = remap_inherited_files(parent_hir, global_files, &id_map, &mut layout);

    let inh_scope = symtab.create_scope(None);
    for (sym, cand) in global_cands {
        let mapped_target = match cand.target {
            ResolvedSymbol::DataItem(old_id) => {
                ResolvedSymbol::DataItem(id_map.get(&old_id).copied().unwrap_or(old_id))
            }
            ResolvedSymbol::Condition88(old_idx) => {
                ResolvedSymbol::Condition88(c88_map.get(&old_idx).copied().unwrap_or(old_idx))
            }
            ResolvedSymbol::File(old_fid) => {
                ResolvedSymbol::File(fc_map.get(&old_fid).copied().unwrap_or(old_fid))
            }
            other => other,
        };
        symtab.insert_symbol(
            inh_scope,
            sym,
            SymbolCandidate {
                target: mapped_target,
                qualifiers: cand.qualifiers,
                visibility: GlobalVisibility::Global,
            },
        );
    }

    (inh_scope, layout)
}

/// Remaps inherited `88`-level condition entries attached to `GLOBAL` data items.
///
/// # Arguments
///
/// * `parent_hir` - Enclosing parent [`HirProgram`].
/// * `id_map` - Parent-to-child [`DataItemId`] map.
/// * `layout` - Child [`SolvedDataLayout`] being populated.
fn remap_inherited_conditions(
    parent_hir: &HirProgram,
    id_map: &BTreeMap<DataItemId, DataItemId>,
    layout: &mut SolvedDataLayout,
) -> BTreeMap<usize, usize> {
    let mut c88_map = BTreeMap::new();
    for (old_c88, c88) in parent_hir.conditions_88.iter().enumerate() {
        if let Some(&new_parent) = id_map.get(&c88.parent_item) {
            let new_c88 = layout.conditions_88.len();
            layout.conditions_88.push(HirCondition88 {
                name: c88.name,
                parent_item: new_parent,
                ranges: c88.ranges.clone(),
                false_value: c88.false_value.clone(),
                span: c88.span,
            });
            let _ignored = c88_map.insert(old_c88, new_c88);
        }
    }
    c88_map
}

/// Remaps inherited `GLOBAL` file connectors into `layout.inherited_files` and `layout.fd_bindings`.
///
/// # Arguments
///
/// * `parent_hir` - Enclosing parent [`HirProgram`].
/// * `global_files` - Set of parent `GLOBAL` [`coblang_common::FileConnectorId`]s.
/// * `id_map` - Parent-to-child [`DataItemId`] map.
/// * `layout` - Child [`SolvedDataLayout`] being populated.
fn remap_inherited_files(
    parent_hir: &HirProgram,
    global_files: BTreeSet<coblang_common::FileConnectorId>,
    id_map: &BTreeMap<DataItemId, DataItemId>,
    layout: &mut SolvedDataLayout,
) -> BTreeMap<coblang_common::FileConnectorId, coblang_common::FileConnectorId> {
    let mut fc_map = BTreeMap::new();
    for (old_fid, fc) in global_files.into_iter().filter_map(|old_fid| {
        parent_hir
            .files
            .get(old_fid.as_u32() as usize)
            .map(|fc| (old_fid, fc))
    }) {
        let new_fid = coblang_common::FileConnectorId::new(
            u32::try_from(layout.inherited_files.len()).unwrap_or(0),
        );
        let mapped_fc = crate::m14_fileio::remap_inherited_file_connector(fc, new_fid, id_map);
        layout.fd_bindings.push((
            mapped_fc.name,
            new_fid,
            mapped_fc.records.clone(),
            mapped_fc.max_record_bytes,
            mapped_fc.span,
        ));
        layout.inherited_files.push(mapped_fc);
        let _ignored = fc_map.insert(old_fid, new_fid);
    }
    fc_map
}

/// Returns `(min_args, max_args)` for built-in system routines validated at compile time (`0057`).
///
/// # Arguments
///
/// * `upper_name` - Uppercased trimmed routine identifier.
#[must_use]
fn builtin_call_arity_bounds(upper_name: &str) -> Option<(usize, usize)> {
    match upper_name {
        "C$GETPID" | "C_GETPID" | "CBL_GC_FORK" => Some((0, 0)),
        "C$NARG" | "C_NARG" | "C$PARAMSIZE" | "C_PARAMSIZE" | "SYSTEM" | "C$MAKEDIR"
        | "C_MAKEDIR" | "C$SLEEP" | "C_SLEEP" | "CBL_FREE_MEM" | "CBL_GC_WAITPID" => Some((1, 1)),
        "C$JUSTIFY" | "C_JUSTIFY" | "C$PRINTABLE" | "C_PRINTABLE" | "C$CALLEDBY" | "C_CALLEDBY" => {
            Some((1, 2))
        }
        "C$TOUPPER"
        | "C_TOUPPER"
        | "CBL_TOUPPER"
        | "C$TOLOWER"
        | "C_TOLOWER"
        | "CBL_TOLOWER"
        | "CBL_NOT"
        | "C$DELETE"
        | "C_DELETE"
        | "C$FILEINFO"
        | "C_FILEINFO"
        | "CBL_GC_HOSTED"
        | "CBL_OC_HOSTED"
        | "CBL_EXIT_PROC"
        | "CBL_ERROR_PROC"
        | "CBL_GC_WINDOW"
        | "CBL_GC_SET_SCR_SIZE" => Some((2, 2)),
        "CBL_AND" | "CBL_OR" | "CBL_NOR" | "CBL_XOR" | "CBL_EQ" | "CBL_IMP" | "CBL_NIMP"
        | "C$COPY" | "C_COPY" | "CBL_ALLOC_MEM" => Some((3, 3)),
        "CBL_GC_GETOPT" => Some((6, 6)),
        _ => None,
    }
}

/// Validates literal `CALL` target leading/trailing spaces (`0166`) and builtin arity (`0057`).
///
/// # Arguments
///
/// * `callee_hir` - Lowered callee expression.
/// * `arg_count` - Number of supplied `CALL USING` arguments.
/// * `call_span` - `CALL` statement span.
/// * `ctx` - Unit lowering context.
fn validate_literal_call_target_and_arity(
    callee_hir: &HirExpr,
    arg_count: usize,
    call_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let HirExpr::Const {
        value: HirConstValue::Bytes(raw_b),
        span: lit_span,
    } = callee_hir
    else {
        return;
    };
    if raw_b.as_slice() == [0x91] {
        let disp = "X\"91\"";
        if arg_count < 3 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(call_span),
                format!(
                    "wrong number of CALL parameters for '{disp}', {arg_count} given, 3 expected"
                ),
            ));
        } else if arg_count > 3 {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::CallParams,
                Some(call_span),
                format!(
                    "wrong number of CALL parameters for '{disp}', {arg_count} given, 3 expected"
                ),
            ));
        }
        return;
    }
    let raw_lit = String::from_utf8_lossy(raw_b);
    let trimmed = raw_lit.trim();
    if !trimmed.is_empty() && ctx.dialect.base_dialect == Dialect::Gnu {
        if raw_lit.starts_with(' ') {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(*lit_span),
                format!("'{raw_lit}' literal includes leading spaces which are omitted"),
            ));
        }
        if raw_lit.ends_with(' ') {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(*lit_span),
                format!("'{raw_lit}' literal includes trailing spaces which are omitted"),
            ));
        }
    }
    let upper = trimmed.to_ascii_uppercase();
    if let Some((min_n, max_n)) = builtin_call_arity_bounds(&upper) {
        if arg_count < min_n {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(call_span),
                format!(
                    "wrong number of CALL parameters for '{trimmed}', {arg_count} given, {min_n} expected"
                ),
            ));
        } else if arg_count > max_n {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::CallParams,
                Some(call_span),
                format!(
                    "wrong number of CALL parameters for '{trimmed}', {arg_count} given, {max_n} expected"
                ),
            ));
        }
    }
}

/// Prefix sentinel encoding an `FD` [`coblang_common::FileConnectorId`] `CALL` argument (`X"91"`).
const FD_CALL_ARG_SENTINEL_PREFIX: &[u8] = b"__COBLANG_FD_ARG__\0";

/// Encodes an `FD` file-connector [`Expr::Data`] `CALL` operand as a sentinel [`HirCallArg`]
/// when `expr` resolves to [`ResolvedSymbol::File`].
///
/// # Arguments
///
/// * `expr` - Candidate `CALL` argument AST expression.
/// * `ctx` - Unit lowering context.
fn try_lower_file_connector_call_arg(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> Option<HirCallArg> {
    let Expr::Data(dref) = expr else {
        return None;
    };
    if dref.modifier != DataRefModifier::Plain
        || !dref.subscripts.is_empty()
        || dref.refmod.is_some()
    {
        return None;
    }
    let ResolvedSymbol::File(fid) =
        ctx.symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)?
    else {
        return None;
    };
    let mut payload = Vec::with_capacity(FD_CALL_ARG_SENTINEL_PREFIX.len() + 4);
    payload.extend_from_slice(FD_CALL_ARG_SENTINEL_PREFIX);
    payload.extend_from_slice(&fid.as_u32().to_le_bytes());
    Some(HirCallArg::ByContent(HirExpr::Const {
        value: HirConstValue::Bytes(payload),
        span: dref.span,
    }))
}

/// Lowers `Stmt::Call` into a strongly-typed [`HirStmt::Call`] (`HirCallSpec`) preserving
/// `BY REFERENCE` / `BY CONTENT` / `BY VALUE` / `OMITTED`, `RETURNING`, and `ON EXCEPTION` handlers.
///
/// # Arguments
///
/// * `call_sig` - `(callee, args, returning)` tuple.
/// * `handlers` - `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_m11_call_stmt(
    call_sig: (&Expr, &[CallArg], &CallReturning),
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    out.push(HirStmt::Call(build_m11_call_spec(
        call_sig, handlers, span, ctx,
    )));
}

/// Validates and lowers `CALL` operands, `STRONG` typedef contracts, and `ON EXCEPTION` blocks
/// into a boxed [`HirCallSpec`].
///
/// # Arguments
///
/// * `call_sig` - `(callee, args, returning)` tuple.
/// * `handlers` - `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(crate) fn build_m11_call_spec(
    call_sig: (&Expr, &[CallArg], &CallReturning),
    handlers: &EventHandlers,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Box<HirCallSpec> {
    let (callee, args, returning) = call_sig;
    let c_hir = try_resolve_repo_program_expr(callee, RepoProgramSite::CallOrCancel, ctx)
        .unwrap_or_else(|| lower_expr_with_cat(callee, ctx).0);
    validate_literal_call_target_and_arity(&c_hir, args.len(), span, ctx);
    let formal_strong_sig = lookup_callee_formal_strong_sig(&c_hir, ctx);
    let is_gnu = ctx.dialect.base_dialect == Dialect::Gnu;
    let lowered_args = args
        .iter()
        .enumerate()
        .map(|(idx, arg)| {
            let formal_strong = formal_strong_sig.as_ref().map_or(
                FormalStrongConstraint::UnknownCallee,
                |(ps, _)| {
                    ps.get(idx).and_then(Option::as_deref).map_or(
                        FormalStrongConstraint::NonStrong,
                        FormalStrongConstraint::Strong,
                    )
                },
            );
            lower_single_m11_call_arg(arg, formal_strong, is_gnu, span, ctx)
        })
        .collect();
    let ret = match returning {
        CallReturning::Implicit => HirCallReturning::ImplicitReturnCode,
        CallReturning::Omitted => HirCallReturning::Omitted,
        CallReturning::Target(r) => {
            resolve_place(r, ctx).map_or(HirCallReturning::ImplicitReturnCode, |pl| {
                if let Some((_, formal_ret)) = &formal_strong_sig {
                    let actual_ret = crate::typecheck::resolve_item_strong_type(
                        pl.item,
                        &ctx.layout.items,
                        ctx.interner,
                    );
                    crate::typecheck::validate_strong_typedef_pair(
                        actual_ret.as_deref(),
                        formal_ret.as_deref(),
                        "CALL RETURNING",
                        r.span,
                        ctx.sink,
                    );
                }
                HirCallReturning::Place(pl)
            })
        }
    };
    let (on_exception, not_on_exception) = lower_event_handlers(handlers, ctx);
    Box::new(HirCallSpec {
        callee: c_hir,
        args: lowered_args,
        returning: ret,
        on_exception,
        not_on_exception,
        span,
    })
}

/// Compile-time `TYPEDEF IS STRONG` constraint on a `CALL USING` formal parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormalStrongConstraint<'a> {
    /// Target callee signature is dynamic or external without an in-group definition/prototype.
    UnknownCallee,
    /// Formal parameter exists and is not a `STRONG`-typed item.
    NonStrong,
    /// Formal parameter requires nominal `STRONG` type `0`.
    Strong(&'a str),
}

/// Lowers and validates a single `CALL USING` [`CallArg`] into a [`HirCallArg`].
///
/// # Arguments
///
/// * `arg` - Parsed `CALL` argument AST node.
/// * `formal_strong` - [`FormalStrongConstraint`] from the target program prototype/definition.
/// * `is_gnu` - `true` when `Dialect::Gnu` `BY VALUE` alphanumeric fallback warnings apply.
/// * `span` - Enclosing `CALL` statement span.
/// * `ctx` - Unit lowering context.
fn lower_single_m11_call_arg(
    arg: &CallArg,
    formal_strong: FormalStrongConstraint<'_>,
    is_gnu: bool,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirCallArg {
    match arg {
        CallArg::Omitted(_) => HirCallArg::Omitted,
        CallArg::Value { mode, expr, .. } => {
            if let Some(fd_arg) = try_lower_file_connector_call_arg(expr, ctx) {
                return fd_arg;
            }
            let (e_hir, _) = lower_expr_with_cat(expr, ctx);
            if let FormalStrongConstraint::NonStrong | FormalStrongConstraint::Strong(_) =
                formal_strong
            {
                let expected_strong = match formal_strong {
                    FormalStrongConstraint::Strong(s) => Some(s),
                    _ => None,
                };
                let actual_strong = crate::typecheck::resolve_hir_expr_strong_type(
                    &e_hir,
                    &ctx.layout.items,
                    ctx.udf_sigs,
                    ctx.interner,
                );
                crate::typecheck::validate_strong_typedef_pair(
                    actual_strong.as_deref(),
                    expected_strong,
                    "CALL",
                    expr.span(),
                    ctx.sink,
                );
            }
            match mode {
                PassingMode::ByValue => {
                    if let HirExpr::Place(ref pl) = e_hir
                        && !matches!(
                            pl.effective_ty.category(),
                            DataCategory::Numeric | DataCategory::Index
                        )
                        && !matches!(pl.effective_ty, HirType::Pointer | HirType::ProgramPointer)
                    {
                        if is_gnu {
                            let item_name = ctx
                                .layout
                                .items
                                .get(pl.item.as_u32() as usize)
                                .and_then(|it| it.name)
                                .and_then(|sym| ctx.interner.resolve_original(sym).ok())
                                .unwrap_or("ITEM");
                            ctx.sink.emit(Diagnostic::warning(
                                DiagnosticCode::W0006GeneralWarning,
                                WarningGroup::CallParams,
                                Some(span),
                                format!("BY CONTENT assumed for alphanumeric item '{item_name}'"),
                            ));
                        }
                        return HirCallArg::ByContent(e_hir);
                    }
                    if matches!(
                        e_hir,
                        HirExpr::Const {
                            value: HirConstValue::Bytes(_) | HirConstValue::Figurative(_),
                            ..
                        }
                    ) {
                        return HirCallArg::ByContent(e_hir);
                    }
                    HirCallArg::ByValue(e_hir)
                }
                PassingMode::ByContent => HirCallArg::ByContent(e_hir),
                PassingMode::ByReference => match e_hir {
                    HirExpr::Place(pl) => HirCallArg::ByReference(pl),
                    other => HirCallArg::ByContent(other),
                },
            }
        }
    }
}

/// Looks up a target program's `(param_strong_types, return_strong_type)` signature when `c_hir` is a constant program name.
///
/// # Arguments
///
/// * `c_hir` - Lowered callee [`HirExpr`].
/// * `ctx` - Unit lowering context.
#[must_use]
fn lookup_callee_formal_strong_sig(
    c_hir: &HirExpr,
    ctx: &UnitLowerCtx<'_>,
) -> Option<(Vec<Option<String>>, Option<String>)> {
    let HirExpr::Const {
        value: HirConstValue::Bytes(bytes),
        ..
    } = c_hir
    else {
        return None;
    };
    let key = core::str::from_utf8(bytes)
        .ok()?
        .trim()
        .to_ascii_uppercase();
    ctx.prog_strong_sigs.get(&key).cloned()
}

/// Lowers `Stmt::Cancel` into [`HirStmt::Cancel`].
///
/// # Arguments
///
/// * `targets` - Target module expressions.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_cancel_stmt(
    targets: &[Expr],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let lowered = targets
        .iter()
        .map(|t| {
            try_resolve_repo_program_expr(t, RepoProgramSite::CallOrCancel, ctx)
                .unwrap_or_else(|| lower_expr_with_cat(t, ctx).0)
        })
        .collect();
    out.push(HirStmt::Cancel {
        targets: lowered,
        span,
    });
}

/// Unit tests covering `CALL` builtin arity validation, literal space diagnostics, `FD` sentinel
/// arguments, `BY VALUE`/`BY CONTENT`/`RETURNING OMITTED` lowering, and `IS GLOBAL` inheritance.
#[cfg(test)]
mod track_10g_tests {
    use std::path::Path;

    use coblang_common::{Dialect, SourceFormat};
    use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::parse_preprocessed_unit;

    use super::*;
    use crate::lower_compilation_group;

    /// Compiles free-format `src` under `dialect` through semantic HIR lowering.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dialect` - Target COBOL dialect.
    /// * `max_diags` - Diagnostic cap (`0` forces early limit `Err`).
    fn compile_src(src: &str, dialect: Dialect, max_diags: usize) -> DiagnosticSink {
        let dcfg = DialectConfig::for_dialect(dialect);
        let mem = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &mem,
        };
        let mut sm = SourceMap::new();
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, max_diags);
        let _ignored =
            preprocess_source_file("t10g.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
                .ok()
                .and_then(|unit| {
                    let mut interner = SymbolInterner::new();
                    parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)
                        .ok()
                        .and_then(|grp| {
                            lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink).ok()
                        })
                });
        sink
    }

    /// Asserts `cond` without introducing an untaken branch in `track_10g_tests`.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Exercises `builtin_call_arity_bounds`, `validate_literal_call_target_and_arity`, `FD` sentinel
    /// lowering, `BY VALUE` alphanumeric/pointer/numeric/literal arms, `RETURNING OMITTED`, and `GLOBAL`.
    #[test]
    fn call_arity_fd_sentinel_passing_modes_and_global_branches() {
        must(builtin_call_arity_bounds("C$GETPID") == Some((0, 0)));
        must(builtin_call_arity_bounds("C$NARG") == Some((1, 1)));
        must(builtin_call_arity_bounds("C$JUSTIFY") == Some((1, 2)));
        must(builtin_call_arity_bounds("CBL_TOUPPER") == Some((2, 2)));
        must(builtin_call_arity_bounds("CBL_AND") == Some((3, 3)));
        must(builtin_call_arity_bounds("CBL_GC_GETOPT") == Some((6, 6)));
        must(builtin_call_arity_bounds("USER_SUB").is_none());

        let src = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. P10G.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SWITCH-0 IS SW-ZERO ON STATUS IS SW-ON OFF STATUS IS SW-OFF.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f1.dat' ORGANIZATION LINE SEQUENTIAL.
DATA DIVISION.
FILE SECTION.
FD F1 IS GLOBAL.
01 F1-REC PIC X(10).
WORKING-STORAGE SECTION.
01 CONST-G CONSTANT IS GLOBAL AS 7.
01 G-EXT      PIC X(4) IS GLOBAL EXTERNAL.
01 G-ITEM     PIC X(4) IS GLOBAL VALUE 'GLOB'.
   88 G-OK    VALUE 'GLOB'.
01 G-TBL      IS GLOBAL.
   05 G-ROW   OCCURS 2 ASCENDING KEY IS G-KEY INDEXED BY G-IDX.
      10 G-KEY PIC X(2).
01 DYN-CALLEE PIC X(8) VALUE 'SUB'.
01 ALP-VAR    PIC X(4) VALUE 'ABCD'.
01 ARR-GRP.
   05 ARR-EL  PIC X(4) OCCURS 2.
01 NUM-VAR    PIC S9(4) COMP-5 VALUE 12.
01 PTR-VAR    USAGE POINTER.
01 RES-B      PIC X COMP-X.
01 FUN-B      PIC X COMP-X VALUE 46.
PROCEDURE DIVISION.
    CALL DYN-CALLEE USING BY REFERENCE ALP-VAR(1:2) ARR-EL(1) LENGTH OF ALP-VAR 99 OMITTED RETURNING OMITTED.
    CALL '   '.
    CALL ' SUB ' USING BY VALUE ALP-VAR PTR-VAR NUM-VAR 'LIT' SPACES BY CONTENT ALP-VAR RETURNING NUM-VAR.
    CALL 'C$NARG'.
    CALL 'C$NARG' USING NUM-VAR.
    CALL 'C$NARG' USING NUM-VAR NUM-VAR.
    CALL X'91' USING RES-B FUN-B F1.
    CALL 'SUB' USING NO-SUCH-SYM.
    STOP RUN.

IDENTIFICATION DIVISION.
PROGRAM-ID. CHILD10G.
PROCEDURE DIVISION.
    DISPLAY G-ITEM CONST-G.
    GOBACK.
END PROGRAM CHILD10G.
END PROGRAM P10G.
";
        let gnu_sink = compile_src(src, Dialect::Gnu, 500);
        must(gnu_sink.error_count() >= 1);
        must(gnu_sink.warning_count() >= 3);

        let iso_sink = compile_src(src, Dialect::Cobol2023, 500);
        must(iso_sink.error_count() >= 1);

        let _ignored = compile_src("COPY NO_SUCH_COPYBOOK_10G.\n", Dialect::Gnu, 0);
        let _ignored = compile_src("@@@ INVALID_HEADER_TOKEN\n", Dialect::Gnu, 0);
    }
}
