//! Cohesive `alignment_and_size` submodule for `layout`.

use super::const_eval::validate_value_clause;
use super::era_rules::{
    align_offset_up, apply_sync_alignment, build_qualifiers, register_indexed_by,
    substitute_picture_const_repetitions,
};
use super::occurs_odo::validate_any_length_picture;
use super::redefines_and_renames::{
    check_odo_variably_located_sibling, check_redefines_size, encode_item_initial_value,
    record_function_pointer_meta, record_object_ref_modifiers, record_table_init_values,
    resolve_effective_item_section, resolve_redefines_and_offset, same_logical_section,
    try_infer_implicit_picture_from_value, validate_occurs_rules,
};
use super::same_as_typedef::validate_entry_pre_checks;
use super::{
    AncestorFrame, DataSymbolRegistration, EntryKind, HierarchyParentState, InheritedEntryUsage,
    OdoNesting, OwnOdoPresence, RedefinesNesting, SectionLayoutCtx, SolvedDataLayout,
    ValueClauseScope, VariableChildState, validate_any_numeric_picture,
};
use crate::picture::{ElementaryClauses, compile_elementary_type_with_cobol60};
use crate::symbols::{ResolvedSymbol, SymbolCandidate};
use coblang_common::{ByteOffset, DataItemId, Dialect, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, RelaxedSyntaxMode, WarningGroup};
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirDataItem, HirOccursDim, HirStorageSection, HirType,
    TruncationPolicy,
};
use coblang_syntax::ast::{
    DataEntry, DataEntryName, GlobalVisibility, OccursUpperBound, ResidencyKind, SyncAlignment,
    UsageKind, ValueAtom,
};

/// Resolves `(inherited_usage, inherited_sign, inherited_sync, visibility)` from `entry` and `parent_frame`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `parent_frame` - Enclosing group frame, if any.
/// * `sec_global` - Section-level `GLOBAL` visibility.
#[must_use]
pub(super) fn resolve_inherited_entry_attrs(
    entry: &DataEntry,
    parent_frame: Option<&AncestorFrame>,
    sec_global: GlobalVisibility,
) -> (
    Option<UsageKind>,
    Option<coblang_syntax::ast::SignClause>,
    SyncAlignment,
    GlobalVisibility,
) {
    let usage = entry
        .usage
        .clone()
        .or_else(|| parent_frame.and_then(|f| f.usage.clone()));
    let sign = entry.sign.or_else(|| parent_frame.and_then(|f| f.sign));
    let sync = if entry.sync == SyncAlignment::Unsynchronized {
        parent_frame.map_or(SyncAlignment::Unsynchronized, |f| f.sync)
    } else {
        entry.sync
    };
    let vis = if entry.flags.global == GlobalVisibility::Global
        || sec_global == GlobalVisibility::Global
    {
        GlobalVisibility::Global
    } else {
        parent_frame.map_or(GlobalVisibility::Local, |f| f.visibility)
    };
    (usage, sign, sync, vis)
}

/// Classifies `REDEFINES` and `OCCURS DEPENDING ON` nesting state for `entry`, diagnosing variable-length elementary `REDEFINES`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `entry_kind` - Group vs elementary entry kind.
/// * `redef_target` - Resolved `REDEFINES` target, if any.
/// * `parent_frame` - Enclosing group frame, if any.
/// * `ctx` - Section layout context.
pub(super) fn classify_redefines_and_odo_nesting(
    entry: &DataEntry,
    entry_kind: EntryKind,
    redef_target: Option<DataItemId>,
    parent_frame: Option<&AncestorFrame>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (RedefinesNesting, OwnOdoPresence, OdoNesting) {
    let under_redef = if redef_target.is_some()
        || parent_frame
            .is_some_and(|f| matches!(f.redefines_nesting, RedefinesNesting::UnderRedefines))
    {
        RedefinesNesting::UnderRedefines
    } else {
        RedefinesNesting::Direct
    };
    let own_odo = if entry
        .occurs
        .as_ref()
        .is_some_and(|o| o.depending_on.is_some())
    {
        OwnOdoPresence::Present
    } else {
        OwnOdoPresence::Absent
    };
    if redef_target.is_some()
        && matches!(own_odo, OwnOdoPresence::Present)
        && matches!(entry_kind, EntryKind::Elementary)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` item cannot have variable length (`OCCURS DEPENDING ON`)"),
        ));
    }
    let under_odo = if matches!(own_odo, OwnOdoPresence::Present)
        || parent_frame.is_some_and(|f| matches!(f.odo_nesting, OdoNesting::UnderOdo))
    {
        OdoNesting::UnderOdo
    } else {
        OdoNesting::FixedBounds
    };
    (under_redef, own_odo, under_odo)
}

/// Instantiates a `01`..`49` or `77` [`HirDataItem`], computing offsets, `REDEFINES`, `OCCURS`, and `VALUE` checks.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl_shape` - `(lvl, entry_kind, occurs_sync_align)` tuple.
/// * `stack` - Open ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(super) fn instantiate_hierarchy_or_77(
    entry: &DataEntry,
    lvl_shape: (u8, EntryKind, u32),
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (DataItemId, GlobalVisibility) {
    let (lvl, entry_kind, occurs_sync_align) = lvl_shape;
    let is_group = matches!(entry_kind, EntryKind::Group);
    check_odo_variably_located_sibling(entry, stack.last_mut(), ctx);
    let parent_frame = stack.last().cloned();
    let (inherited_usage, inherited_sign, inherited_sync, visibility) =
        resolve_inherited_entry_attrs(entry, parent_frame.as_ref(), ctx.inherited_global);
    let parent_state = if parent_frame.is_some() {
        HierarchyParentState::HasEnclosingGroup
    } else {
        HierarchyParentState::RootLevel
    };
    validate_entry_pre_checks(entry, lvl, parent_state, ctx);

    let (redef_target, base_offset) = resolve_redefines_and_offset(
        entry,
        lvl,
        parent_frame.as_ref(),
        &out.items,
        &out.dynamic_length_items,
        ctx,
    );
    let (under_redef, own_odo, under_odo) = classify_redefines_and_odo_nesting(
        entry,
        entry_kind,
        redef_target,
        parent_frame.as_ref(),
        ctx,
    );
    check_strong_item_under_redefines(entry, under_redef, ctx.sink);

    validate_occurs_rules(entry, lvl, entry_kind, parent_frame.as_ref(), ctx);
    let ty = resolve_checked_entry_type(
        entry,
        (entry_kind, own_odo),
        (
            inherited_usage.as_ref(),
            inherited_sign,
            parent_frame
                .as_ref()
                .and_then(|f| f.explicit_group_usage.as_ref()),
        ),
        ctx,
    );
    let aligned_offset = if is_group && occurs_sync_align > 1 {
        align_offset_up(base_offset, occurs_sync_align)
    } else {
        apply_sync_alignment(
            base_offset,
            inherited_sync,
            inherited_usage.as_ref(),
            &ty,
            ctx.dialect,
        )
    };
    let qualifiers = build_qualifiers(stack, ctx.file_qual);
    let (mut dims, occurs_mult) = compute_entry_dims(
        entry,
        ty.static_byte_size_for_target(ctx.dialect.pointer_width),
        parent_frame.as_ref(),
    );

    let item_id = record_data_item(
        entry,
        (parent_frame.as_ref().map(|f| f.item_id), visibility),
        &ty,
        (aligned_offset, occurs_mult, redef_target),
        (dims.clone(), qualifiers.clone()),
        out,
        ctx,
    );
    attach_entry_indexed_by(entry, item_id, qualifiers, visibility, &mut dims, out, ctx);

    if let Some(val_clause) = &entry.value {
        validate_value_clause(
            (entry, val_clause),
            (&ty, &dims),
            ValueClauseScope {
                kind: entry_kind,
                redefines: under_redef,
                odo: under_odo,
            },
            ctx,
        );
    }

    push_group_frame_or_finalize_elementary(
        entry,
        (item_id, lvl, entry_kind, redef_target),
        (&ty, aligned_offset, occurs_mult, dims),
        (
            inherited_usage,
            inherited_sign,
            inherited_sync,
            occurs_sync_align,
            visibility,
        ),
        (under_redef, under_odo, own_odo),
        (stack, out),
        ctx,
    );

    (item_id, visibility)
}

/// Rejects `STRONG`-typed items declared subordinate to a `REDEFINES` group entry.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `under_redef` - Enclosing [`RedefinesNesting`] classification.
/// * `sink` - Diagnostic sink.
pub(super) fn check_strong_item_under_redefines(
    entry: &DataEntry,
    under_redef: RedefinesNesting,
    sink: &mut DiagnosticSink,
) {
    if matches!(under_redef, RedefinesNesting::UnderRedefines)
        && entry.redefines.is_none()
        && entry.clause_counts.instantiated_strong_type.is_some()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`STRONG` typed item cannot appear subordinate to a `REDEFINES` entry"),
        ));
    }
}

/// Registers `INDEXED BY` items for `entry` after `item_id` has been allocated in `out.items`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `item_id` - Allocated table [`DataItemId`].
/// * `qualifiers` - Ancestor qualifier chain.
/// * `visibility` - Effective `GLOBAL` visibility.
/// * `dims` - Mutable [`HirOccursDim`] list for `entry`.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(super) fn attach_entry_indexed_by(
    entry: &DataEntry,
    item_id: DataItemId,
    mut qualifiers: Vec<SymbolId>,
    visibility: GlobalVisibility,
    dims: &mut [HirOccursDim],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some(occ) = &entry.occurs else {
        return;
    };
    if occ.indexed_by.is_empty() {
        return;
    }
    if let DataEntryName::Named(tsym) = entry.name {
        qualifiers.insert(0, tsym);
    }
    let indexed_by = register_indexed_by(
        &occ.indexed_by,
        occ.span,
        (Some(item_id), &qualifiers, visibility),
        out,
        ctx,
    );
    if let OccursUpperBound::Bounded(m) = occ.max {
        for &idx_id in &indexed_by {
            out.indexed_by_max.insert(idx_id, m);
        }
    }
    let _ignored = dims
        .last_mut()
        .map(|last_dim| last_dim.indexed_by.clone_from(&indexed_by));
    let _ignored = out
        .items
        .get_mut(item_id.as_u32() as usize)
        .and_then(|it| it.dimensions.last_mut())
        .map(|last_dim| last_dim.indexed_by = indexed_by);
}

/// Pushes an [`AncestorFrame`] for a group item or finalizes offsets/REDEFINES for an elementary item.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `identity` - `(item_id, lvl, entry_kind, redef_target)` tuple.
/// * `sizing` - `(ty, aligned_offset, occurs_mult, dims)` tuple.
/// * `attrs` - `(inherited_usage, inherited_sign, inherited_sync, occurs_sync_align, visibility)` tuple.
/// * `flags` - `(under_redef, under_odo, own_odo)` tuple.
/// * `state` - `(stack, out)` mutable layout accumulators.
/// * `ctx` - Layout context.
pub(super) fn push_group_frame_or_finalize_elementary(
    entry: &DataEntry,
    identity: (DataItemId, u8, EntryKind, Option<DataItemId>),
    sizing: (&HirType, u32, u32, Vec<HirOccursDim>),
    attrs: (
        Option<UsageKind>,
        Option<coblang_syntax::ast::SignClause>,
        SyncAlignment,
        u32,
        GlobalVisibility,
    ),
    flags: (RedefinesNesting, OdoNesting, OwnOdoPresence),
    state: (&mut Vec<AncestorFrame>, &mut SolvedDataLayout),
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (item_id, lvl, entry_kind, redef_target) = identity;
    let (ty, aligned_offset, occurs_mult, dims) = sizing;
    let (inherited_usage, inherited_sign, inherited_sync, occurs_sync_align, visibility) = attrs;
    let (under_redef, under_odo, own_odo) = flags;
    let (stack, out) = state;
    match entry_kind {
        EntryKind::Group => {
            let group_value_len_check = entry.value.as_ref().and_then(|vc| {
                vc.values.first().and_then(|vr| match &vr.low {
                    ValueAtom::String { bytes, .. } => Some((vr.span, bytes.len())),
                    _ => None,
                })
            });
            let explicit_group_usage = entry.usage.as_ref().map_or_else(
                || stack.last().and_then(|f| f.explicit_group_usage.clone()),
                |u| {
                    let own_sym = match entry.name {
                        DataEntryName::Named(s) => Some(s),
                        DataEntryName::Filler => None,
                    };
                    Some((own_sym, u.clone()))
                },
            );
            stack.push(AncestorFrame {
                level: lvl,
                declared_level: if entry.clause_counts.orig_hierarchy_level > 0 {
                    entry.clause_counts.orig_hierarchy_level
                } else {
                    entry.level.as_u8()
                },
                item_id,
                name: match entry.name {
                    DataEntryName::Named(s) => Some(s),
                    DataEntryName::Filler => None,
                },
                usage: inherited_usage,
                explicit_group_usage,
                sign: inherited_sign,
                sync: inherited_sync,
                occurs_sync_align,
                visibility,
                redefines_nesting: under_redef,
                odo_nesting: under_odo,
                dims,
                start_offset: aligned_offset,
                cursor_offset: aligned_offset,
                own_odo,
                own_occurs_span: entry.occurs.as_ref().map(|o| o.span),
                group_value_len_check,
                variable_child_state: VariableChildState::StaticSoFar,
            });
        }
        EntryKind::Elementary => {
            let odo_anchor = entry.occurs.as_ref().map_or(entry.span, |o| o.span);
            finalize_elementary_entry_in_stack(
                (redef_target, lvl, entry.span, odo_anchor),
                (ty, aligned_offset, occurs_mult, own_odo),
                stack,
                out,
                ctx,
            );
        }
    }
}

/// Applies `REDEFINES` size checks and updates the enclosing group's cursor/ODO state for an elementary item.
///
/// # Arguments
///
/// * `redef_meta` - `(redef_target, lvl, span, odo_anchor)` tuple.
/// * `sizing` - `(ty, aligned_offset, occurs_mult, own_odo)` tuple.
/// * `stack` - Active ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn finalize_elementary_entry_in_stack(
    redef_meta: (Option<DataItemId>, u8, SourceSpan, SourceSpan),
    sizing: (&HirType, u32, u32, OwnOdoPresence),
    stack: &mut [AncestorFrame],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (redef_target, lvl, span, odo_anchor) = redef_meta;
    let (ty, aligned_offset, occurs_mult, own_odo) = sizing;
    if ctx.dialect.pointer_width == coblang_common::PointerByteWidth::Bytes8 {
        maybe_upgrade_ibm_comp_redefined_by_pointer(
            redef_target,
            ty,
            &mut out.items,
            ctx.dialect.base_dialect,
        );
    }
    let total_sz = ty
        .static_byte_size_for_target(ctx.dialect.pointer_width)
        .saturating_mul(occurs_mult);
    check_redefines_size(redef_target, lvl, total_sz, span, &out.items, ctx);
    if let Some(top) = stack.last_mut() {
        let end_off = aligned_offset.saturating_add(total_sz);
        if redef_target.is_none() || end_off > top.cursor_offset {
            top.cursor_offset = top.cursor_offset.max(end_off);
        }
        if matches!(own_odo, OwnOdoPresence::Present) {
            top.variable_child_state = top.variable_child_state.record_odo(odo_anchor);
        }
    }
}

/// Promotes a 4-byte `BINARY`/`COMP` item to 8-byte native full-range when redefined by `POINTER` under `-dialect ibm`.
///
/// # Arguments
///
/// * `redef_target` - Optional redefined [`DataItemId`].
/// * `redefining_ty` - Type of the redefining item.
/// * `items` - Solved [`HirDataItem`] table.
/// * `dialect` - Active base [`Dialect`].
pub(super) fn maybe_upgrade_ibm_comp_redefined_by_pointer(
    redef_target: Option<DataItemId>,
    redefining_ty: &HirType,
    items: &mut [HirDataItem],
    dialect: Dialect,
) {
    if dialect != Dialect::Ibm
        || !matches!(redefining_ty, HirType::Pointer | HirType::ProgramPointer)
    {
        return;
    }
    if let Some(target) = redef_target.and_then(|tid| items.get_mut(tid.as_u32() as usize))
        && target.dimensions.is_empty()
        && let HirType::BinaryInt {
            byte_width: 4,
            digits,
            scale,
            sign,
            ..
        } = target.ty
    {
        target.ty = HirType::BinaryInt {
            byte_width: 8,
            digits,
            scale,
            sign,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        target.total_byte_size = 8;
    }
}

/// Returns the canonical diagnostic `USAGE` name used in group-usage conflict messages (`syn_misc/0128`).
///
/// # Arguments
///
/// * `u` - Candidate [`UsageKind`].
#[must_use]
pub(super) const fn canonical_group_usage_label(u: &UsageKind) -> &'static str {
    match u {
        UsageKind::Display => "DISPLAY",
        UsageKind::Display1 => "DISPLAY-1",
        UsageKind::Binary => "COMP",
        UsageKind::Comp5 => "COMP-5",
        UsageKind::PackedDecimal => "COMP-3",
        UsageKind::Comp6 => "COMP-6",
        UsageKind::CompX => "COMP-X",
        UsageKind::CompN => "COMP-N",
        UsageKind::FloatShort => "COMP-1",
        UsageKind::FloatLong => "COMP-2",
        UsageKind::FloatExtended => "FLOAT-EXTENDED",
        UsageKind::FloatDecimal16 => "FLOAT-DECIMAL-16",
        UsageKind::FloatDecimal34 => "FLOAT-DECIMAL-34",
        UsageKind::Pointer => "POINTER",
        UsageKind::ProgramPointer => "PROGRAM-POINTER",
        UsageKind::FunctionPointer => "FUNCTION-POINTER",
        UsageKind::AsyncHandle => "ASYNC-HANDLE",
        UsageKind::Index => "INDEX",
        UsageKind::National => "NATIONAL",
        UsageKind::Utf8 => "UTF-8",
        UsageKind::Bit => "BIT",
        UsageKind::ObjectReference(_) => "OBJECT REFERENCE",
        UsageKind::BinaryCharSigned | UsageKind::BinaryCharUnsigned => "BINARY-CHAR",
        UsageKind::BinaryShortSigned | UsageKind::BinaryShortUnsigned => "BINARY-SHORT",
        UsageKind::BinaryLongSigned | UsageKind::BinaryLongUnsigned => "BINARY-LONG",
        UsageKind::BinaryDoubleSigned | UsageKind::BinaryDoubleUnsigned => "BINARY-DOUBLE",
        UsageKind::BinaryCLongSigned | UsageKind::BinaryCLongUnsigned => "BINARY-C-LONG",
    }
}

/// Returns `true` when `u` is a pictureless `USAGE` that cannot be combined with any `PICTURE` clause.
///
/// # Arguments
///
/// * `u` - Candidate [`UsageKind`].
#[must_use]
pub(super) const fn usage_forbids_picture(u: &UsageKind) -> bool {
    !matches!(
        u,
        UsageKind::Display
            | UsageKind::Display1
            | UsageKind::Binary
            | UsageKind::Comp5
            | UsageKind::PackedDecimal
            | UsageKind::Comp6
            | UsageKind::CompX
            | UsageKind::CompN
            | UsageKind::National
            | UsageKind::Utf8
            | UsageKind::Bit
    )
}

/// Validates explicit group `USAGE` inheritance against child `USAGE` and `PICTURE` clauses (`syn_misc/0128`).
///
/// Returns `true` when an incompatible `PICTURE` under a pictureless group `USAGE` has already been diagnosed
/// and `compile_elementary_type` should be skipped to avoid duplicate diagnostics.
///
/// # Arguments
///
/// * `entry` - Child [`DataEntry`].
/// * `entry_kind` - Group vs elementary arity.
/// * `group_usage` - Optional `(group_sym, group_usage)` inherited from an ancestor group.
/// * `ctx` - Layout context.
pub(super) fn validate_group_usage_compatibility(
    entry: &DataEntry,
    entry_kind: EntryKind,
    group_usage: Option<&(Option<SymbolId>, UsageKind)>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> bool {
    let Some((grp_sym_opt, grp_u)) = group_usage else {
        return false;
    };
    let grp_lbl = grp_sym_opt
        .and_then(|s| ctx.interner.resolve_original(s).ok())
        .unwrap_or("FILLER")
        .to_owned();
    let child_lbl = match entry.name {
        DataEntryName::Named(s) => ctx.interner.resolve_original(s).unwrap_or("FILLER"),
        DataEntryName::Filler => "FILLER",
    }
    .to_owned();
    let grp_u_lbl = canonical_group_usage_label(grp_u);
    if let Some(child_u) = &entry.usage {
        let child_u_lbl = canonical_group_usage_label(child_u);
        if grp_u_lbl != child_u_lbl {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                format!(
                    "{grp_lbl} USAGE {grp_u_lbl} incompatible with {child_lbl} USAGE {child_u_lbl}"
                ),
            ));
        }
        return false;
    }
    if matches!(entry_kind, EntryKind::Elementary)
        && let Some((pic_sym, pic_sp)) = entry.picture
        && usage_forbids_picture(grp_u)
    {
        let orig = ctx
            .interner
            .resolve_original(pic_sym)
            .unwrap_or("")
            .to_owned();
        let sub = substitute_picture_const_repetitions(&orig, pic_sp, ctx);
        let suffix = if is_pure_char_picture(&sub) {
            "USAGE DISPLAY"
        } else {
            "PICTURE"
        };
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pic_sp),
            format!("{grp_lbl} USAGE {grp_u_lbl} incompatible with {child_lbl} {suffix}"),
        ));
        return true;
    }
    false
}

/// Returns `true` when `pic_str` consists purely of character (`X`/`A`) symbols and repetition counts.
///
/// # Arguments
///
/// * `pic_str` - Substituted `PICTURE` string.
#[must_use]
pub(super) fn is_pure_char_picture(pic_str: &str) -> bool {
    let mut saw_xa = false;
    for b in pic_str.bytes() {
        match b.to_ascii_uppercase() {
            b'X' | b'A' => saw_xa = true,
            b'(' | b')' | b'0'..=b'9' => {}
            _ => return false,
        }
    }
    saw_xa
}

/// Validates group `USAGE` compatibility and computes the initial [`HirType`] for `entry`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `shape` - `(entry_kind, own_odo)` pair.
/// * `inherited` - `(inherited_usage, inherited_sign, group_usage)` tuple.
/// * `ctx` - Layout context.
pub(super) fn resolve_checked_entry_type(
    entry: &DataEntry,
    shape: (EntryKind, OwnOdoPresence),
    inherited: InheritedEntryUsage<'_>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    let (entry_kind, _own_odo) = shape;
    let (inherited_usage, inherited_sign, group_usage) = inherited;
    if validate_group_usage_compatibility(entry, entry_kind, group_usage, ctx) {
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        }
    } else {
        build_entry_hir_type(entry, entry_kind, inherited_usage, inherited_sign, ctx)
    }
}

/// Emits `PICTURE clause required for '...'` and returns a 1-byte alphanumeric fallback type (`syn_misc/0128`).
///
/// # Arguments
///
/// * `entry` - Pictureless elementary [`DataEntry`].
/// * `ctx` - Layout context.
pub(super) fn emit_missing_picture_fallback(
    entry: &DataEntry,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    let child_lbl = match entry.name {
        DataEntryName::Named(s) => ctx.interner.resolve_original(s).unwrap_or("FILLER"),
        DataEntryName::Filler => "FILLER",
    }
    .to_owned();
    ctx.sink.emit(Diagnostic::error(
        DiagnosticCode::E0006InvalidPicture,
        Some(entry.span),
        format!("PICTURE clause required for '{child_lbl}'"),
    ));
    HirType::Alphanumeric {
        byte_len: 1,
        justified: coblang_hir::JustifiedSpec::Left,
    }
}

/// Computes the initial [`HirType`] for a group or elementary [`DataEntry`].
///
/// # Arguments
///
/// * `entry` - AST entry.
/// * `entry_kind` - Group vs elementary arity.
/// * `inherited_usage` - Effective `USAGE` clause.
/// * `inherited_sign` - Effective `SIGN` clause inherited from enclosing groups.
/// * `ctx` - Layout context.
pub(super) fn build_entry_hir_type(
    entry: &DataEntry,
    entry_kind: EntryKind,
    inherited_usage: Option<&UsageKind>,
    inherited_sign: Option<coblang_syntax::ast::SignClause>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    if matches!(entry_kind, EntryKind::Group) {
        if let Some((_, pic_sp)) = entry.picture {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(pic_sp),
                String::from("group item cannot have a `PICTURE` clause"),
            ));
        }
        HirType::Group {
            static_byte_len: 0,
            odo_presence: DynamicOdoPresence::StaticSize,
        }
    } else {
        if entry.picture.is_none() && entry.clause_counts.pic_count > 0 {
            return HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            };
        }
        if entry.picture.is_none()
            && inherited_usage.is_none()
            && entry.flags.residency != ResidencyKind::CompileTimeConstant
            && matches!(
                ctx.dialect.base_dialect,
                Dialect::Gnu
                    | Dialect::MicroFocus
                    | Dialect::Ibm
                    | Dialect::Acu
                    | Dialect::Bs2000
                    | Dialect::XOpen
            )
            && let Some(inferred_ty) = try_infer_implicit_picture_from_value(entry, ctx)
        {
            return inferred_ty;
        }
        if entry.picture.is_none()
            && entry.flags.cobol60.is_none()
            && entry.flags.residency != ResidencyKind::CompileTimeConstant
            && inherited_usage.is_none_or(|u| matches!(u, UsageKind::Display))
        {
            return emit_missing_picture_fallback(entry, ctx);
        }
        let raw_pic_owned = entry.picture.map(|(sym, sp)| {
            let orig = ctx.interner.resolve_original(sym).unwrap_or("").to_owned();
            (substitute_picture_const_repetitions(&orig, sp, ctx), sp)
        });
        let raw_pic = raw_pic_owned.as_ref().map(|(s, sp)| (s.as_str(), *sp));
        let eff_usage = if entry.usage.is_none()
            && let Some((pic_s, pic_sp)) = raw_pic
            && is_pure_char_picture(pic_s)
            && inherited_usage.is_some_and(|u| {
                !matches!(
                    u,
                    UsageKind::Display
                        | UsageKind::National
                        | UsageKind::Utf8
                        | UsageKind::CompX
                        | UsageKind::CompN
                )
            }) {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(pic_sp),
                String::from("group `USAGE` ignored on character `PICTURE` item"),
            ));
            None
        } else {
            inherited_usage
        };
        let clauses = ElementaryClauses {
            raw_pic,
            entry_span: entry.span,
            pic_ctx: ctx.pic_ctx,
            usage: eff_usage,
            sign_clause: entry.sign,
            justified: entry.justified,
            blank_zero: entry.blank_when_zero,
        };
        finalize_elementary_hir_type(entry, &clauses, inherited_sign, ctx)
    }
}

/// Compiles `clauses` (honoring ISO-2023 `BYTE-LENGTH`), checks implicit `PIC N`/`U` conformance, and applies inherited `SIGN`.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `clauses` - Assembled [`ElementaryClauses`].
/// * `inherited_sign` - Optional inherited `SIGN` clause.
/// * `ctx` - Active layout context.
pub(super) fn finalize_elementary_hir_type(
    entry: &DataEntry,
    clauses: &ElementaryClauses<'_>,
    inherited_sign: Option<coblang_syntax::ast::SignClause>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    let mut ty = if let Some((bl, bl_sp)) = entry.flags.utf8_byte_length {
        if clauses.usage != Some(&UsageKind::Utf8)
            && !clauses
                .raw_pic
                .is_some_and(|(ps, _)| ps.bytes().any(|b| b.eq_ignore_ascii_case(&b'U')))
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(bl_sp),
                String::from("`BYTE-LENGTH` clause requires `USAGE UTF-8`"),
            ));
        }
        HirType::Utf8 {
            byte_len: bl.max(1),
        }
    } else {
        compile_elementary_type_with_cobol60(
            clauses,
            entry.flags.cobol60.as_deref(),
            ctx.dialect,
            ctx.sink,
        )
    };
    if entry.usage.is_none() {
        check_implicit_pic_era_conformance(&ty, entry.span, ctx);
    }
    if entry.sign.is_none()
        && let Some(sc) = inherited_sign
        && let HirType::ZonedDecimal {
            sign: sign_slot @ coblang_hir::NumericSignSpec::EmbeddedTrailing,
            ..
        } = &mut ty
    {
        *sign_slot = crate::picture::map_sign_clause(sc);
    }
    ty
}

/// Validates standard-era conformance for implicit `PIC N` (`national-usage`) and `PIC U` (`utf8-usage`) items.
///
/// # Arguments
///
/// * `ty` - Compiled elementary [`HirType`].
/// * `span` - Entry source span.
/// * `ctx` - Active layout context.
pub(super) fn check_implicit_pic_era_conformance(
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match ty {
        HirType::National { .. }
            if ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::NationalUsage)
                .copied()
                == Some(coblang_diag::FeatureDisposition::Unconformable) =>
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "PIC N national item does not conform to {}",
                    ctx.dialect.base_dialect.display_label()
                ),
            ));
        }
        HirType::Utf8 { .. } | HirType::Utf8Chars { .. }
            if ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::Utf8Usage)
                .copied()
                == Some(coblang_diag::FeatureDisposition::Unconformable) =>
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "PIC U UTF-8 item does not conform to {}",
                    ctx.dialect.base_dialect.display_label()
                ),
            ));
        }
        _ => {}
    }
}

/// Computes inherited + own `HirOccursDim` vector and static multiplier for `entry`.
///
/// # Arguments
///
/// * `entry` - AST entry.
/// * `elem_size` - Single-element byte size.
/// * `parent_frame` - Enclosing group frame, if any.
#[must_use]
pub(super) fn compute_entry_dims(
    entry: &DataEntry,
    elem_size: u32,
    parent_frame: Option<&AncestorFrame>,
) -> (Vec<HirOccursDim>, u32) {
    let mut dims = parent_frame.map_or_else(Vec::new, |f| f.dims.clone());
    let mult = entry.occurs.as_ref().map_or(1, |occ| {
        let max_val = match occ.max {
            OccursUpperBound::Bounded(m) => m,
            OccursUpperBound::Unbounded => 1,
        };
        dims.push(HirOccursDim {
            min: occ.min,
            max: match occ.max {
                OccursUpperBound::Bounded(m) => m,
                OccursUpperBound::Unbounded => u32::MAX,
            },
            element_byte_stride: elem_size,
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
        });
        max_val.max(1)
    });
    (dims, mult)
}

/// Checks `-Wredefinition` and `TALLY`/custom-register rules when registering a named data item.
///
/// # Arguments
///
/// * `reg` - Symbol, hierarchy, and visibility metadata.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn check_and_register_data_symbol(
    reg: &DataSymbolRegistration<'_>,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let DataSymbolRegistration {
        sym,
        item_id,
        parent_id,
        qualifiers,
        visibility,
        span,
    } = *reg;
    let canon = ctx.interner.resolve_canonical(sym).unwrap_or("");
    let is_custom_reg = ctx.dialect.custom_registers.contains(canon);
    if canon == "TALLY"
        && ctx.dialect.base_dialect == Dialect::Ibm
        && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("cannot redefine special register `TALLY` in strict IBM dialect"),
        ));
    }
    let dup_sibling = out.items.iter().any(|it| {
        it.parent == parent_id
            && same_logical_section(it.section, ctx.section)
            && it.name == Some(sym)
    });
    let dup_same_quals = ctx
        .symtab
        .scope(ctx.scope)
        .and_then(|sc| sc.by_name.get(&sym))
        .is_some_and(|list| {
            list.iter().any(|cand| {
                cand.qualifiers == qualifiers
                    && !matches!(
                        cand.target,
                        ResolvedSymbol::DataItem(rid)
                            if out
                                .items
                                .get(rid.as_u32() as usize)
                                .is_some_and(|it| it.section == HirStorageSection::SpecialRegister)
                    )
            })
        });
    let dup_ancestor = qualifiers.contains(&sym);
    let shadows_custom_reg = parent_id.is_none() && is_custom_reg;
    if dup_sibling || dup_same_quals || dup_ancestor || shadows_custom_reg {
        let lbl = ctx.interner.resolve_original(sym).unwrap_or("item");
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            WarningGroup::Redefinition,
            Some(span),
            format!("redefinition of `{lbl}`"),
        ));
    }
    if !is_custom_reg
        && let Some(sc) = ctx.symtab.scope_mut(ctx.scope)
        && let Some(existing) = sc.by_name.get_mut(&sym)
    {
        existing.retain(|cand| {
            !matches!(
                cand.target,
                ResolvedSymbol::DataItem(rid)
                    if out
                        .items
                        .get(rid.as_u32() as usize)
                        .is_some_and(|it| it.section == HirStorageSection::SpecialRegister)
            )
        });
    }
    ctx.symtab.insert_symbol(
        ctx.scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(item_id),
            qualifiers: qualifiers.to_vec(),
            visibility,
        },
    );
}

/// Appends a newly solved [`HirDataItem`] to `out.items` and registers its symbol in `ctx.symtab`.
///
/// # Arguments
///
/// * `entry` - AST entry.
/// * `scope_link` - `(parent_id, visibility)` pair.
/// * `ty` - Solved [`HirType`].
/// * `placement` - `(aligned_offset, occurs_mult, redef_target)`.
/// * `dims_and_quals` - `(dimensions, qualifiers)` pair.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn record_data_item(
    entry: &DataEntry,
    scope_link: (Option<DataItemId>, GlobalVisibility),
    ty: &HirType,
    placement: (u32, u32, Option<DataItemId>),
    dims_and_quals: (Vec<HirOccursDim>, Vec<SymbolId>),
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> DataItemId {
    let (parent_id, visibility) = scope_link;
    let (aligned_offset, occurs_mult, redef_target) = placement;
    let (dims, qualifiers) = dims_and_quals;
    let next_idx_offset = u32::try_from(out.items.len()).unwrap_or(0);
    let item_id = DataItemId::new(next_idx_offset);
    if let Some(occ) = &entry.occurs {
        let dim_idx = dims.len().saturating_sub(1);
        out.pending_occurs.push((item_id, dim_idx, occ.clone()));
    }
    let item_name = match entry.name {
        DataEntryName::Named(sym) => Some(sym),
        DataEntryName::Filler => None,
    };
    if let Some(sym) = item_name {
        check_and_register_data_symbol(
            &DataSymbolRegistration {
                sym,
                item_id,
                parent_id,
                qualifiers: &qualifiers,
                visibility,
                span: entry.span,
            },
            out,
            ctx,
        );
    }
    if let Some(p_item) = parent_id.and_then(|pid| out.items.get_mut(pid.as_u32() as usize)) {
        p_item.children.push(item_id);
    }
    let initial_value = entry
        .value
        .as_ref()
        .and_then(|vc| vc.values.first())
        .and_then(|vr| encode_item_initial_value(&vr.low, vr.span, ty, ctx));
    record_table_init_values(entry, item_id, out, ctx);
    let parent_sec = parent_id
        .and_then(|pid| out.items.get(pid.as_u32() as usize))
        .map(|p| p.section);
    let eff_section = resolve_effective_item_section(entry, item_name, parent_sec, ctx);
    if matches!(
        eff_section,
        HirStorageSection::ExternalWorkingStorage { .. }
    ) && entry.value.is_some()
    {
        let lbl = item_name
            .and_then(|s| ctx.interner.resolve_original(s).ok())
            .unwrap_or("FILLER")
            .to_owned();
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            Some(entry.span),
            format!("initial VALUE clause ignored for EXTERNAL item '{lbl}'"),
        ));
    }
    if entry.flags.length_mode != coblang_syntax::ast::LengthVariability::Fixed {
        if entry.flags.length_mode == coblang_syntax::ast::LengthVariability::AnyNumeric {
            validate_any_numeric_picture(entry.span, ty, item_name, ctx.interner, ctx.sink);
        } else {
            validate_any_length_picture(entry, ty, item_name, ctx);
        }
        out.dynamic_length_items.insert(item_id);
    }
    record_object_ref_modifiers(entry, item_id, ty, out, ctx);
    record_function_pointer_meta(entry, item_id, parent_id, out);
    out.items.push(HirDataItem {
        id: item_id,
        scope: ctx.scope,
        name: item_name,
        level: entry.level,
        parent: parent_id,
        children: Vec::new(),
        section: eff_section,
        ty: ty.clone(),
        byte_offset: ByteOffset::new(aligned_offset),
        total_byte_size: ty
            .static_byte_size_for_target(ctx.dialect.pointer_width)
            .saturating_mul(occurs_mult),
        dimensions: dims,
        redefines: redef_target,
        strong_typedef: entry.clause_counts.instantiated_strong_type,
        initial_value,
        span: entry.span,
    });
    item_id
}
