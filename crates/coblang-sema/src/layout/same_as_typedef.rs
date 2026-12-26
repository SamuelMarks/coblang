//! Cohesive `same_as_typedef` submodule for `layout`.

use super::alignment_and_size::record_data_item;
use super::era_rules::{build_qualifiers, has_subordinate_hierarchy_child};
use super::redefines_and_renames::{close_stack_to_level, resolve_redefines_and_offset};
use super::{
    AncestorFrame, HierarchyParentState, SectionLayoutCtx, SolvedDataLayout, SyncDialectRule,
    solve_entry_slice_with_ids, validate_crt_status_item_type_named,
};
use crate::picture::{ElementaryClauses, compile_elementary_type_with_cobol60};
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};
use coblang_common::{ByteOffset, DataItemId, Dialect, LevelNumber, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, RelaxedSyntaxMode, WarningGroup};
use coblang_hir::{HirDataItem, HirStorageSection, HirType};
use coblang_syntax::ast::{
    DataEntry, DataEntryName, ExternalLinkage, GlobalVisibility, ResidencyKind, SyncAlignment,
    UsageKind,
};

/// Solves `tpl` in an isolated scratch layout to compute its exact static byte size.
///
/// # Arguments
///
/// * `tpl` - Expanded `TYPEDEF` template entry slice.
/// * `current_out` - Active [`SolvedDataLayout`] supplying previously registered `TYPEDEF`s.
/// * `ctx` - Parent [`SectionLayoutCtx`].
pub(super) fn measure_typedef_byte_size(
    tpl: &[DataEntry],
    current_out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> u32 {
    let mut scratch_symtab = SymbolTable::default();
    let scratch_scope = scratch_symtab.create_scope(None);
    let mut scratch_sink = DiagnosticSink::new(coblang_diag::WarningPolicy::default(), 16);
    let mut scratch_out = SolvedDataLayout {
        typedefs: current_out.typedefs.clone(),
        typedef_sizes: current_out.typedef_sizes.clone(),
        strong_typedefs: current_out.strong_typedefs.clone(),
        ..SolvedDataLayout::default()
    };
    let mut scratch_ctx = SectionLayoutCtx {
        scope: scratch_scope,
        section: HirStorageSection::WorkingStorage,
        file_qual: None,
        inherited_global: GlobalVisibility::Local,
        pic_ctx: ctx.pic_ctx,
        dialect: ctx.dialect,
        symtab: &mut scratch_symtab,
        interner: ctx.interner,
        sink: &mut scratch_sink,
    };
    let ids = solve_entry_slice_with_ids(tpl, &mut scratch_out, &mut scratch_ctx);
    ids.first()
        .copied()
        .flatten()
        .and_then(|id| scratch_out.items.get(id.as_u32() as usize))
        .map_or(1, |it| it.total_byte_size.max(1))
}

/// Validates dialect conformance, subordinate entries, and clause combinations on a `TYPEDEF` instantiation.
///
/// # Arguments
///
/// * `entry` - Instantiating [`DataEntry`].
/// * `syntax` - `TypeKeyword` (`TYPE [TO]`) vs `UsageKeyword` (`[USAGE]`).
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `entry`, if any.
/// * `ctx` - Layout context.
pub(super) fn validate_type_instance_clauses(
    entry: &DataEntry,
    syntax: coblang_syntax::ast::TypeInstanceSyntax,
    bad_sub_span: Option<SourceSpan>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match syntax {
        coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword => {
            let default_disp = if matches!(
                ctx.dialect.base_dialect,
                Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol85
            ) {
                coblang_diag::FeatureDisposition::Unconformable
            } else {
                coblang_diag::FeatureDisposition::Ok
            };
            let disp = ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::UsageType)
                .copied()
                .unwrap_or(default_disp);
            if matches!(
                disp,
                coblang_diag::FeatureDisposition::Error
                    | coblang_diag::FeatureDisposition::Unconformable
            ) && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(entry.span),
                    String::from("`USAGE type-name` does not conform to active dialect"),
                ));
            }
        }
        coblang_syntax::ast::TypeInstanceSyntax::TypeKeyword => {
            let default_disp = if matches!(
                ctx.dialect.base_dialect,
                Dialect::MicroFocus | Dialect::Cobol85 | Dialect::Ibm
            ) {
                coblang_diag::FeatureDisposition::Unconformable
            } else {
                coblang_diag::FeatureDisposition::Ok
            };
            let disp = ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::TypeToClause)
                .copied()
                .unwrap_or(default_disp);
            if matches!(
                disp,
                coblang_diag::FeatureDisposition::Error
                    | coblang_diag::FeatureDisposition::Unconformable
            ) && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(entry.span),
                    String::from("`TYPE TO` clause does not conform to active dialect"),
                ));
            }
        }
    }
    if let Some(sub_sp) = bad_sub_span {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sub_sp),
            String::from("entry following `TYPE TO` may not be subordinate to it"),
        ));
    }
    if entry.picture.is_some() || entry.usage.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("illegal combination of `TYPE TO` with other clauses"),
        ));
    }
}

/// Expands a `TYPE` / `USAGE typedef-name` instance entry using `out.typedefs`.
///
/// # Arguments
///
/// * `entry` - Instantiating [`DataEntry`].
/// * `type_sym` - Referenced `TYPEDEF` [`SymbolId`].
/// * `stack` - Active ancestor group stack (used to normalize `49` group instances).
/// * `out` - Current [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn instantiate_typedef_entries(
    entry: &DataEntry,
    type_sym: SymbolId,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<Vec<DataEntry>> {
    let Some(tpl) = out.typedefs.get(&type_sym) else {
        let lbl = ctx.interner.resolve_original(type_sym).unwrap_or("typedef");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(entry.span),
            format!("undefined `TYPEDEF` `{lbl}`"),
        ));
        return None;
    };
    let has_hierarchy_children = tpl
        .get(1..)
        .unwrap_or(&[])
        .iter()
        .any(|c| matches!(c.level, LevelNumber::Hierarchy(_)));
    if entry.level == LevelNumber::Independent77 && has_hierarchy_children {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("elementary item expected for level `77` `TYPE`"),
        ));
        return None;
    }
    tpl.first().map(|tpl_root| {
        let max_rel = tpl
            .get(1..)
            .unwrap_or(&[])
            .iter()
            .filter_map(|c| match c.level {
                LevelNumber::Hierarchy(cl) => Some(cl.saturating_sub(1)),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let eff_entry_level = match entry.level {
            LevelNumber::Hierarchy(l)
                if has_hierarchy_children && l.saturating_add(max_rel) > 49 =>
            {
                let norm = stack
                    .last()
                    .map_or(1, |p| p.level.saturating_add(1))
                    .min(40);
                LevelNumber::Hierarchy(norm)
            }
            other => other,
        };
        let mut root_clone = tpl_root.clone();
        root_clone.clause_counts.typedef_origin = if entry.clause_counts.typedef_origin
            == coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        {
            coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        } else {
            coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedRoot
        };
        if let LevelNumber::Hierarchy(orig_l) = entry.level {
            root_clone.clause_counts.orig_hierarchy_level = orig_l;
        }
        root_clone.level = eff_entry_level;
        root_clone.name = entry.name;
        root_clone.span = entry.span;
        root_clone.picture = root_clone.picture.map(|(sym, _)| (sym, entry.span));
        root_clone.flags.type_role = coblang_syntax::ast::TypeRole::DataInstance;
        apply_typedef_instance_overrides(&mut root_clone, entry, type_sym, out, ctx);
        let base_delta = match eff_entry_level {
            LevelNumber::Hierarchy(l) => l.saturating_sub(1),
            _ => 0,
        };
        let mut expanded = Vec::with_capacity(tpl.len());
        expanded.push(root_clone);
        for child in tpl.get(1..).unwrap_or(&[]) {
            if is_self_referencing_typedef_child(&child.flags.type_role, type_sym) {
                continue;
            }
            let mut ch = child.clone();
            ch.clause_counts.typedef_origin =
                coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild;
            if let LevelNumber::Hierarchy(cl) = ch.level {
                ch.level = LevelNumber::Hierarchy(cl.saturating_add(base_delta).min(49));
            }
            expanded.push(ch);
        }
        expanded
    })
}

/// Transfers instance-site linkage, `OCCURS`, `VALUE`, `REDEFINES`, and `STRONG` type identity onto `root_clone`.
///
/// # Arguments
///
/// * `root_clone` - Cloned root [`DataEntry`] of the `TYPEDEF` template.
/// * `entry` - Instantiating [`DataEntry`].
/// * `type_sym` - Referenced `TYPEDEF` [`SymbolId`].
/// * `out` - Current [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn apply_typedef_instance_overrides(
    root_clone: &mut DataEntry,
    entry: &DataEntry,
    type_sym: SymbolId,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let is_strong = out.strong_typedefs.contains(&type_sym);
    if is_strong {
        root_clone.clause_counts.instantiated_strong_type = Some(type_sym);
    }
    if entry.flags.external != ExternalLinkage::Internal {
        root_clone.flags.external.clone_from(&entry.flags.external);
    }
    if entry.flags.global == GlobalVisibility::Global {
        root_clone.flags.global = GlobalVisibility::Global;
    }
    if entry.flags.residency != ResidencyKind::AutomaticOrStatic {
        root_clone.flags.residency = entry.flags.residency;
    }
    if entry.flags.property.is_some() {
        root_clone.flags.property = entry.flags.property;
    }
    if entry.occurs.is_some() {
        root_clone.occurs.clone_from(&entry.occurs);
    }
    if entry.value.is_some() {
        root_clone.value.clone_from(&entry.value);
    }
    if entry.redefines.is_some() {
        if is_strong {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("cannot specify `REDEFINES` on a `STRONG` typed item"),
            ));
        }
        root_clone.redefines = entry.redefines;
    }
}

/// Returns `true` when a `TYPEDEF` child directly references its own enclosing `type_sym`.
///
/// # Arguments
///
/// * `role` - Child [`coblang_syntax::ast::TypeRole`].
/// * `type_sym` - Enclosing `TYPEDEF` symbol.
pub(super) fn is_self_referencing_typedef_child(
    role: &coblang_syntax::ast::TypeRole,
    type_sym: SymbolId,
) -> bool {
    let ref_sym = match role {
        coblang_syntax::ast::TypeRole::TypeInstance { type_sym: ts, .. }
        | coblang_syntax::ast::TypeRole::Typedef {
            base: Some((ts, _)),
            ..
        } => Some(*ts),
        _ => None,
    };
    ref_sym == Some(type_sym)
}

/// Validates and instantiates a `LIKE data-name [(delta)]` entry (`syn_definition/0061`).
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`] carrying `LIKE`.
/// * `path` - Qualified target data-name path.
/// * `length_delta` - Signed size/digit adjustment (`0` when omitted).
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `LIKE`, if any.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn handle_like_entry(
    entry: &DataEntry,
    path: &[SymbolId],
    length_delta: i32,
    bad_sub_span: Option<SourceSpan>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    let eff_lvl = if let LevelNumber::Hierarchy(lvl) = entry.level {
        let close_to = stack
            .iter()
            .find(|f| f.declared_level >= lvl)
            .map_or(lvl, |f| f.level);
        close_stack_to_level(stack, close_to, &mut out.items, ctx);
        lvl
    } else {
        close_stack_to_level(stack, 1, &mut out.items, ctx);
        77
    };
    validate_same_as_clauses(entry, bad_sub_span, ctx);
    let (&base, quals) = path.split_first()?;
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, base, quals, entry.span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    let like_ty = out.items.get(tid.as_u32() as usize).map_or(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        |target_item| {
            adjust_like_hir_type(&target_item.ty, target_item.total_byte_size, length_delta)
        },
    );
    let parent_frame = stack.last().cloned();
    let (redef_target, base_off) = resolve_redefines_and_offset(
        entry,
        eff_lvl,
        parent_frame.as_ref(),
        &out.items,
        &out.dynamic_length_items,
        ctx,
    );
    let vis = if entry.flags.global == GlobalVisibility::Global
        || ctx.inherited_global == GlobalVisibility::Global
    {
        GlobalVisibility::Global
    } else {
        parent_frame
            .as_ref()
            .map_or(GlobalVisibility::Local, |f| f.visibility)
    };
    let quals_out = build_qualifiers(stack, ctx.file_qual);
    let id = record_data_item(
        entry,
        (parent_frame.as_ref().map(|f| f.item_id), vis),
        &like_ty,
        (base_off, 1, redef_target),
        (
            parent_frame
                .as_ref()
                .map_or_else(Vec::new, |f| f.dims.clone()),
            quals_out,
        ),
        out,
        ctx,
    );
    if let Some(top) = stack.last_mut() {
        let end_off =
            base_off.saturating_add(like_ty.static_byte_size_for_target(ctx.dialect.pointer_width));
        if redef_target.is_none() || end_off > top.cursor_offset {
            top.cursor_offset = top.cursor_offset.max(end_off);
        }
    }
    Some(id)
}

/// Computes the elementary [`HirType`] produced by `LIKE target [(delta)]`.
///
/// # Arguments
///
/// * `base_ty` - Target item's [`HirType`].
/// * `target_total_sz` - Target item's total byte size (used when `base_ty` is a `Group`).
/// * `delta` - Signed size/digit adjustment.
#[must_use]
pub(super) fn adjust_like_hir_type(base_ty: &HirType, target_total_sz: u32, delta: i32) -> HirType {
    let apply_u32 = |n: u32| -> u32 {
        i64::from(n)
            .saturating_add(i64::from(delta))
            .max(1)
            .try_into()
            .unwrap_or(u32::MAX)
    };
    match base_ty {
        HirType::Group { .. } => HirType::Alphanumeric {
            byte_len: apply_u32(target_total_sz.max(1)),
            justified: coblang_hir::JustifiedSpec::Left,
        },
        HirType::Alphanumeric {
            byte_len,
            justified,
        } => HirType::Alphanumeric {
            byte_len: apply_u32(*byte_len),
            justified: *justified,
        },
        HirType::Alphabetic {
            byte_len,
            justified,
        } => HirType::Alphabetic {
            byte_len: apply_u32(*byte_len),
            justified: *justified,
        },
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero,
        } => {
            let new_d = u8::try_from(apply_u32(u32::from(digits.get())).min(38)).unwrap_or(38);
            HirType::ZonedDecimal {
                digits: coblang_common::DigitCount::try_new(new_d).unwrap_or(*digits),
                scale: *scale,
                sign: *sign,
                blank_zero: *blank_zero,
            }
        }
        other => other.clone(),
    }
}

/// Scans entries following a `SAME AS` declaration for illegal subordinate hierarchy entries,
/// returning `(first_subordinate_span, next_entry_index)`.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Index of the `SAME AS` entry.
/// * `entry` - The `SAME AS` [`DataEntry`].
#[must_use]
pub(super) fn consume_same_as_subordinates(
    entries: &[DataEntry],
    idx: usize,
    entry: &DataEntry,
) -> (Option<SourceSpan>, usize) {
    let LevelNumber::Hierarchy(lvl) = entry.level else {
        return (None, idx + 1);
    };
    let mut scan = idx + 1;
    let mut first_sub = None;
    while let Some(next) = entries.get(scan) {
        match next.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 if first_sub.is_some() => {
                scan += 1;
            }
            LevelNumber::Hierarchy(next_lvl) if next_lvl > lvl => {
                first_sub = Some(first_sub.unwrap_or(next.span));
                scan += 1;
            }
            _ => break,
        }
    }
    (first_sub, scan)
}

/// Emits dialect, subordinate-entry, and illegal-combination diagnostics for a `SAME AS` entry.
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`] carrying `SAME AS`.
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `SAME AS`, if any.
/// * `ctx` - Layout context.
pub(super) fn validate_same_as_clauses(
    entry: &DataEntry,
    bad_sub_span: Option<SourceSpan>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let default_disp = if ctx.dialect.base_dialect == Dialect::MicroFocus {
        coblang_diag::FeatureDisposition::Unconformable
    } else {
        coblang_diag::FeatureDisposition::Ok
    };
    let same_as_disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::SameAsClause)
        .copied()
        .unwrap_or(default_disp);
    if matches!(
        same_as_disp,
        coblang_diag::FeatureDisposition::Error | coblang_diag::FeatureDisposition::Unconformable
    ) && (ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
        || ctx.dialect.base_dialect == Dialect::MicroFocus)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(entry.span),
            String::from("`SAME AS` clause does not conform to active dialect"),
        ));
    }
    if let Some(sub_sp) = bad_sub_span {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sub_sp),
            String::from("entry following `SAME AS` may not be subordinate to it"),
        ));
    }
    if entry.picture.is_some()
        || entry.usage.is_some()
        || entry.occurs.is_some()
        || entry.value.is_some()
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("illegal combination of `SAME AS` with other clauses"),
        ));
    }
}

/// Validates and instantiates a `SAME AS` entry (`syn_definition/0059`), including cloning subordinate hierarchy items.
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`] carrying `SAME AS`.
/// * `path` - Qualified target data-name path.
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `SAME AS`, if any.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn handle_same_as_entry(
    entry: &DataEntry,
    path: &[SymbolId],
    bad_sub_span: Option<SourceSpan>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    let eff_lvl = if let LevelNumber::Hierarchy(lvl) = entry.level {
        close_stack_to_level(stack, lvl, &mut out.items, ctx);
        lvl
    } else {
        close_stack_to_level(stack, 1, &mut out.items, ctx);
        77
    };
    validate_same_as_clauses(entry, bad_sub_span, ctx);
    let (&base, quals) = path.split_first()?;
    if quals.is_empty() && entry.name == DataEntryName::Named(base) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("item may not reference itself in `SAME AS`"),
        ));
        return None;
    }
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, base, quals, entry.span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    if stack.iter().any(|f| f.item_id == tid) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("item may not reference itself in `SAME AS`"),
        ));
        return None;
    }
    let target_ty = out.items.get(tid.as_u32() as usize).map_or(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        |it| it.ty.clone(),
    );
    if entry.level == LevelNumber::Independent77 && matches!(target_ty, HirType::Group { .. }) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("elementary item expected for level `77` `SAME AS`"),
        ));
        return None;
    }
    let parent_frame = stack.last().cloned();
    let (redef_target, base_off) = resolve_redefines_and_offset(
        entry,
        eff_lvl,
        parent_frame.as_ref(),
        &out.items,
        &out.dynamic_length_items,
        ctx,
    );
    let vis = if entry.flags.global == GlobalVisibility::Global
        || ctx.inherited_global == GlobalVisibility::Global
    {
        GlobalVisibility::Global
    } else {
        parent_frame
            .as_ref()
            .map_or(GlobalVisibility::Local, |f| f.visibility)
    };
    let quals_out = build_qualifiers(stack, ctx.file_qual);
    let mut child_root_quals = Vec::with_capacity(1 + quals_out.len());
    if let DataEntryName::Named(nm) = entry.name {
        child_root_quals.push(nm);
    }
    child_root_quals.extend_from_slice(&quals_out);
    let id = record_data_item(
        entry,
        (parent_frame.as_ref().map(|f| f.item_id), vis),
        &target_ty,
        (base_off, 1, redef_target),
        (
            parent_frame
                .as_ref()
                .map_or_else(Vec::new, |f| f.dims.clone()),
            quals_out,
        ),
        out,
        ctx,
    );
    clone_same_as_descendants(id, tid, child_root_quals, vis, out, ctx);
    if let Some(top) = stack.last_mut() {
        let end_off = base_off
            .saturating_add(target_ty.static_byte_size_for_target(ctx.dialect.pointer_width));
        if redef_target.is_none() || end_off > top.cursor_offset {
            top.cursor_offset = top.cursor_offset.max(end_off);
        }
    }
    Some(id)
}

/// Clones any subordinate hierarchy descendants of `target_id` under `same_id` so qualified member references resolve.
///
/// # Arguments
///
/// * `same_id` - Newly allocated `SAME AS` group [`DataItemId`].
/// * `target_id` - Referenced source [`DataItemId`].
/// * `root_quals` - Qualifier chain for direct children of `same_id`.
/// * `vis` - Effective [`GlobalVisibility`] of `same_id`.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn clone_same_as_descendants(
    same_id: DataItemId,
    target_id: DataItemId,
    root_quals: Vec<SymbolId>,
    vis: GlobalVisibility,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let target_meta = out.items.get(target_id.as_u32() as usize).map(|it| {
        (
            it.children.is_empty(),
            it.byte_offset.as_u32(),
            it.dimensions.len(),
        )
    });
    let same_meta = out.items.get(same_id.as_u32() as usize).map(|it| {
        (
            it.byte_offset.as_u32(),
            it.dimensions.clone(),
            it.section,
            it.span,
        )
    });
    let Some((
        (false, src_base_off, src_parent_dims),
        (dst_base_off, dst_parent_dims, dst_section, dst_span),
    )) = target_meta.zip(same_meta)
    else {
        return;
    };

    let mut id_map = std::collections::BTreeMap::new();
    let _ignored = id_map.insert(target_id, same_id);
    let mut work = vec![(target_id, same_id, root_quals)];

    while let Some((src_pid, dst_pid, dst_quals)) = work.pop() {
        let src_children = out
            .items
            .get(src_pid.as_u32() as usize)
            .map_or_else(Vec::new, |it| it.children.clone());
        let mut next_frames = Vec::new();
        for src_cid in src_children {
            out.items
                .get(src_cid.as_u32() as usize)
                .cloned()
                .into_iter()
                .for_each(|src_child| {
                    let new_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
                    let _ignored = id_map.insert(src_cid, new_id);
                    let rel_off = src_child.byte_offset.as_u32().saturating_sub(src_base_off);
                    let mut new_dims = dst_parent_dims.clone();
                    new_dims.extend_from_slice(
                        src_child.dimensions.get(src_parent_dims..).unwrap_or(&[]),
                    );
                    let new_redef = src_child
                        .redefines
                        .and_then(|old_r| id_map.get(&old_r).copied());
                    out.items
                        .get_mut(dst_pid.as_u32() as usize)
                        .into_iter()
                        .for_each(|p_slot| p_slot.children.push(new_id));
                    if let Some(ch_sym) = src_child.name {
                        ctx.symtab.insert_symbol(
                            ctx.scope,
                            ch_sym,
                            SymbolCandidate {
                                target: ResolvedSymbol::DataItem(new_id),
                                qualifiers: dst_quals.clone(),
                                visibility: vis,
                            },
                        );
                    }
                    let has_grand = !src_child.children.is_empty();
                    let child_name = src_child.name;
                    out.items.push(HirDataItem {
                        id: new_id,
                        scope: ctx.scope,
                        name: child_name,
                        level: src_child.level,
                        parent: Some(dst_pid),
                        children: Vec::new(),
                        section: dst_section,
                        ty: src_child.ty,
                        byte_offset: ByteOffset::new(dst_base_off.saturating_add(rel_off)),
                        total_byte_size: src_child.total_byte_size,
                        dimensions: new_dims,
                        redefines: new_redef,
                        strong_typedef: src_child.strong_typedef,
                        initial_value: src_child.initial_value,
                        span: dst_span,
                    });
                    if has_grand {
                        let mut child_quals = Vec::with_capacity(1 + dst_quals.len());
                        if let Some(nm) = child_name {
                            child_quals.push(nm);
                        }
                        child_quals.extend_from_slice(&dst_quals);
                        next_frames.push((src_cid, new_id, child_quals));
                    }
                });
        }
        for frame in next_frames.into_iter().rev() {
            work.push(frame);
        }
    }
}

/// Scans subordinate descendants of `entries[idx]` to determine the maximum `SYNCHRONIZED` alignment inside an `OCCURS` group.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Group entry index.
/// * `group_lvl` - Numeric group level (`1`..=`49`).
/// * `stack` - Enclosing ancestor stack.
/// * `ctx` - Layout context.
#[must_use]
pub(super) fn peek_occurs_group_sync_align(
    entries: &[DataEntry],
    idx: usize,
    group_lvl: u8,
    stack: &[AncestorFrame],
    ctx: &SectionLayoutCtx<'_>,
) -> u32 {
    let sync_rule = SyncDialectRule::from_dialect_config(ctx.dialect);
    if matches!(sync_rule, SyncDialectRule::Ignored) {
        return 1;
    }
    let init_usage = entries
        .get(idx)
        .and_then(|e| e.usage.clone())
        .or_else(|| stack.last().and_then(|f| f.usage.clone()));
    let init_sync = entries.get(idx).map_or(SyncAlignment::Unsynchronized, |e| {
        if e.sync == SyncAlignment::Unsynchronized {
            stack
                .last()
                .map_or(SyncAlignment::Unsynchronized, |f| f.sync)
        } else {
            e.sync
        }
    });
    let parent_from_typedef = entries.get(idx).is_some_and(|e| {
        e.clause_counts.typedef_origin
            != coblang_syntax::ast::data_div::TypedefExpansionOrigin::SourceEntry
    });
    let mut sub_stack: Vec<(u8, Option<UsageKind>, SyncAlignment)> =
        vec![(group_lvl, init_usage, init_sync)];
    let mut max_align = 1_u32;
    let mut scan = idx + 1;
    while let Some(ch) = entries.get(scan) {
        if parent_from_typedef
            && ch.clause_counts.typedef_origin
                != coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        {
            break;
        }
        match ch.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => {
                scan += 1;
            }
            LevelNumber::Hierarchy(cl) if cl > group_lvl => {
                while sub_stack.last().is_some_and(|&(pl, _, _)| pl >= cl) {
                    let _ignored = sub_stack.pop();
                }
                let p_usage = sub_stack.last().and_then(|(_, u, _)| u.clone());
                let p_sync = sub_stack
                    .last()
                    .map_or(SyncAlignment::Unsynchronized, |&(_, _, s)| s);
                let eff_usage = ch.usage.clone().or(p_usage);
                let eff_sync = if ch.sync == SyncAlignment::Unsynchronized {
                    p_sync
                } else {
                    ch.sync
                };
                if has_subordinate_hierarchy_child(entries, scan, cl) {
                    sub_stack.push((cl, eff_usage, eff_sync));
                } else if eff_sync != SyncAlignment::Unsynchronized {
                    let mut dummy_sink = DiagnosticSink::new(coblang_diag::WarningPolicy::new(), 0);
                    let raw_pic = ch.picture.and_then(|(sym, sp)| {
                        ctx.interner.resolve_original(sym).ok().map(|s| (s, sp))
                    });
                    let clauses = ElementaryClauses {
                        raw_pic,
                        entry_span: ch.span,
                        pic_ctx: ctx.pic_ctx,
                        usage: eff_usage.as_ref(),
                        sign_clause: ch.sign,
                        justified: ch.justified,
                        blank_zero: ch.blank_when_zero,
                    };
                    let ty = compile_elementary_type_with_cobol60(
                        &clauses,
                        ch.flags.cobol60.as_deref(),
                        ctx.dialect,
                        &mut dummy_sink,
                    );
                    max_align = max_align.max(sync_rule.alignment_for_item(
                        eff_sync,
                        eff_usage.as_ref(),
                        &ty,
                    ));
                }
                scan += 1;
            }
            _ => break,
        }
    }
    max_align
}

/// Emits dialect-governed error or warning when a subordinate entry jumps to a level `lvl` not previously open on the hierarchy stack.
///
/// # Arguments
///
/// * `lvl` - Non-matching hierarchy level (`2`..=`49`).
/// * `span` - Entry span.
/// * `ctx` - Layout context.
pub(super) fn emit_non_matching_level_diagnostic(
    lvl: u8,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let default_disp = match ctx.dialect.base_dialect {
        Dialect::Cobol2023 => coblang_diag::FeatureDisposition::Ignore,
        Dialect::Gnu | Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 => {
            coblang_diag::FeatureDisposition::Error
        }
        _ => coblang_diag::FeatureDisposition::Warning,
    };
    let disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::RelaxLevelHierarchy)
        .copied()
        .unwrap_or(default_disp);
    match disp {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("no previous data item of level {lvl:02}"),
            ));
        }
        coblang_diag::FeatureDisposition::Ok
        | coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                format!("no previous data item of level {lvl:02}"),
            ));
        }
        coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Validates and records an `IS SPECIAL-NAMES CRT STATUS` / `CURSOR` data-item role.
///
/// # Arguments
///
/// * `entry` - Declaring [`DataEntry`].
/// * `sn_role` - Special-names role (`CrtStatus` vs `Cursor`).
/// * `id` - Solved [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn validate_and_record_special_names_role(
    entry: &DataEntry,
    sn_role: coblang_syntax::ast::SpecialNamesDataRole,
    id: DataItemId,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if out
        .special_names_role_items
        .iter()
        .any(|(r, _)| *r == sn_role)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("duplicate `IS SPECIAL-NAMES` register clause"),
        ));
    }
    if sn_role == coblang_syntax::ast::SpecialNamesDataRole::CrtStatus {
        let item_name = match entry.name {
            DataEntryName::Named(sym) => ctx.interner.resolve_original(sym).ok(),
            DataEntryName::Filler => None,
        };
        let _ignored = out.items.get(id.as_u32() as usize).map(|item| {
            validate_crt_status_item_type_named(item_name, &item.ty, entry.span, ctx.sink);
        });
    }
    out.special_names_role_items.push((sn_role, id));
}

/// Checks `entry.clause_counts` for duplicate `PIC`, `USAGE`, `OCCURS`, `VALUE`, or `REDEFINES` clauses.
///
/// # Arguments
///
/// * `entry` - Parsed data entry.
/// * `sink` - Diagnostic sink.
pub(super) fn check_duplicate_clauses(entry: &DataEntry, sink: &mut DiagnosticSink) {
    let counts = entry.clause_counts;
    let pic_sp = entry.picture.map_or(entry.span, |(_, sp)| sp);
    for (cnt, name, sp) in [
        (counts.pic_count, "PICTURE", pic_sp),
        (counts.usage_count, "USAGE", entry.span),
        (counts.occurs_count, "OCCURS", entry.span),
        (counts.value_count, "VALUE", entry.span),
        (counts.redefines_count, "REDEFINES", entry.span),
    ] {
        if cnt > 1 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("duplicate `{name}` clause in data description entry"),
            ));
        }
    }
}

/// Emits level-root and `SYNCHRONIZED LEFT/RIGHT` pre-checks before instantiating a data entry.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl` - Numeric level (`1`..=`49` or `77`).
/// * `parent_state` - Whether an ancestor group frame is currently open.
/// * `ctx` - Section layout context.
pub(super) fn validate_entry_pre_checks(
    entry: &DataEntry,
    lvl: u8,
    parent_state: HierarchyParentState,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if matches!(parent_state, HierarchyParentState::RootLevel)
        && (2..=49).contains(&lvl)
        && ctx.dialect.base_dialect == Dialect::Gnu
        && entry.span.expansion_id != coblang_common::ExpansionId::ROOT
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level number of hierarchy root must begin with `01` or `77`"),
        ));
    }
    if matches!(
        entry.sync,
        SyncAlignment::SyncLeft | SyncAlignment::SyncRight
    ) && ctx.dialect.base_dialect == Dialect::Gnu
    {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(entry.span),
            String::from("`SYNCHRONIZED LEFT/RIGHT` is not implemented"),
        ));
    }
}
