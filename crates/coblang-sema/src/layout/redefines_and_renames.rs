//! Cohesive `redefines_and_renames` submodule for `layout`.

use super::era_rules::align_offset_up;
use super::{
    AncestorFrame, EntryKind, OdoNesting, OwnOdoPresence, SectionLayoutCtx, SolvedDataLayout,
    VariableChildState,
};
use coblang_common::{DataItemId, Dialect, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, OdoComplexity, RedefinesChainPolicy, WarningGroup,
};
use coblang_hir::{
    DynamicOdoPresence, HirConstValue, HirDataItem, HirDecimalSign, HirExternalCaseMode,
    HirStorageSection, HirType,
};
use coblang_syntax::ast::{
    DataEntry, DataEntryName, ExternalLinkage, OccursClause, OccursUpperBound, ResidencyKind,
    UsageKind, ValueAtom,
};
use std::collections::BTreeSet;

/// Records `USAGE OBJECT REFERENCE` modifiers (`FACTORY OF`, `ONLY`) on `item_id` and diagnoses `ONLY` without a class-name.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `ty` - Solved [`HirType`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn record_object_ref_modifiers(
    entry: &DataEntry,
    item_id: DataItemId,
    ty: &HirType,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let HirType::ObjectRef { class_sym } = ty {
        if class_sym.is_none()
            && let Some(only_sp) = entry.flags.obj_ref_modifiers.explicit_only_span
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(only_sp),
                String::from("`OBJECT REFERENCE ONLY` requires an explicit class-name"),
            ));
        }
        let _ignored = out
            .obj_ref_modifiers
            .insert(item_id, entry.flags.obj_ref_modifiers);
    }
}

/// Records ISO-2014 `USAGE FUNCTION-POINTER` membership and optional function prototype binding on `item_id`.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `parent_id` - Optional parent group [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
pub(super) fn record_function_pointer_meta(
    entry: &DataEntry,
    item_id: DataItemId,
    parent_id: Option<DataItemId>,
    out: &mut SolvedDataLayout,
) {
    if entry.usage == Some(UsageKind::AsyncHandle)
        || parent_id.is_some_and(|pid| out.async_handle_items.contains(&pid))
    {
        let _ignored = out.async_handle_items.insert(item_id);
    }
    if entry.usage == Some(UsageKind::FunctionPointer)
        || parent_id.is_some_and(|pid| out.fn_ptr_items.contains(&pid))
    {
        let _ignored = out.fn_ptr_items.insert(item_id);
        if let Some(psym) = entry
            .flags
            .fn_ptr_prototype
            .or_else(|| parent_id.and_then(|pid| out.fn_ptr_prototypes.get(&pid).copied()))
        {
            let _ignored = out.fn_ptr_prototypes.insert(item_id, psym);
        }
    }
}

/// Encodes a Data Division `VALUE` [`ValueAtom`] into a [`HirConstValue`] tailored to `ty`
/// (handling HP3000 `%octal` numeric vs `NUL`-padded character semantics and ISO-2002 `PIC 1(n)` left-aligned bits).
///
/// # Arguments
///
/// * `atom` - Parsed [`ValueAtom`].
/// * `val_span` - Source span of `atom`.
/// * `ty` - Resolved target [`HirType`].
/// * `ctx` - Active [`SectionLayoutCtx`].
pub(super) fn encode_item_initial_value(
    atom: &ValueAtom,
    val_span: SourceSpan,
    ty: &HirType,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<HirConstValue> {
    if let (
        HirType::Bit { bit_len },
        ValueAtom::String {
            bytes,
            prefix:
                prefix @ (coblang_syntax::StringPrefix::BitB | coblang_syntax::StringPrefix::BitHexBX),
        },
    ) = (ty, atom)
    {
        let mut bits = crate::lower_hir::unpack_bit_literal_chars(bytes, *prefix, val_span);
        let n = (*bit_len as usize).max(1);
        bits.resize(n, b'0');
        return Some(HirConstValue::Bytes(
            crate::lower_hir::pack_bit_chars_to_bytes(&bits),
        ));
    }
    if let ValueAtom::String {
        bytes,
        prefix: coblang_syntax::StringPrefix::HpOctal,
    } = atom
    {
        if matches!(
            ty,
            HirType::BinaryInt { .. }
                | HirType::PackedDecimal { .. }
                | HirType::FloatBinary { .. }
                | HirType::FloatDecimal { .. }
        ) {
            let num = crate::m17_charset::hp_octal_bytes_to_u128(bytes);
            let sym = ctx.interner.intern(&num.to_string()).ok()?;
            return Some(HirConstValue::Decimal {
                text: sym,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            });
        }
        if matches!(ty, HirType::Alphanumeric { .. } | HirType::Group { .. }) {
            let cap = ty.static_byte_size_for_target(ctx.dialect.pointer_width) as usize;
            let mut padded = bytes.clone();
            if padded.len() < cap {
                padded.resize(cap, 0x00);
            }
            return Some(HirConstValue::Bytes(padded));
        }
        return Some(HirConstValue::Bytes(bytes.clone()));
    }
    crate::m17_charset::atom_to_hir_const_m17(atom, ctx.scope, ctx.symtab, ctx.dialect)
}

/// Infers an implicit elementary `PICTURE` from `entry.value` on relaxed/vendor dialects (`syn_value/0013`).
///
/// # Arguments
///
/// * `entry` - Pictureless elementary [`DataEntry`].
/// * `ctx` - Layout context.
pub(super) fn try_infer_implicit_picture_from_value(
    entry: &DataEntry,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<HirType> {
    let vr = entry.value.as_ref().and_then(|vc| vc.values.first())?;
    let name_lbl = match entry.name {
        DataEntryName::Named(sym) => ctx.interner.resolve_original(sym).unwrap_or("FILLER"),
        DataEntryName::Filler => "FILLER",
    }
    .to_owned();
    let entry_start = SourceSpan::new(
        entry.span.file_id,
        entry.span.start,
        coblang_common::ByteLength::new(1),
        entry.span.expansion_id,
    );
    match &vr.low {
        ValueAtom::String { bytes, .. } => {
            let len = bytes.len().max(1);
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0004Truncate,
                WarningGroup::Obsolete,
                Some(entry_start),
                format!("defining implicit picture size {len} for '{name_lbl}'"),
            ));
            Some(HirType::Alphanumeric {
                byte_len: u32::try_from(len).unwrap_or(1),
                justified: coblang_hir::JustifiedSpec::Left,
            })
        }
        _ => None,
    }
}

/// Checks ISO simple-ODO prohibition on variably-located siblings following an `OCCURS DEPENDING ON` child.
///
/// # Arguments
///
/// * `entry` - Candidate sibling [`DataEntry`].
/// * `parent_frame` - Mutable enclosing group frame, if any.
/// * `ctx` - Layout context.
pub(super) fn check_odo_variably_located_sibling(
    entry: &DataEntry,
    parent_frame: Option<&mut AncestorFrame>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let Some(pf) = parent_frame
        && let VariableChildState::SeenVariableChild(odo_span) = pf.variable_child_state
        && entry.redefines.is_none()
        && ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
        && ctx.dialect.odo_slide == coblang_diag::OdoSlidePolicy::FixedMaxOffsets
    {
        pf.variable_child_state = VariableChildState::DiagnosedVariableChild;
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(odo_span),
            String::from(
                "variably-located item after `OCCURS DEPENDING ON` is not permitted in active dialect",
            ),
        ));
    }
}

/// Resolves the effective [`HirStorageSection`] of `entry` (handling `BASED` and `EXTERNAL` flags).
///
/// # Arguments
///
/// * `entry` - Current [`DataEntry`].
/// * `item_name` - Optional item [`SymbolId`].
/// * `parent_sec` - Enclosing parent's storage section, if any.
/// * `ctx` - Layout context.
pub(super) fn resolve_effective_item_section(
    entry: &DataEntry,
    item_name: Option<SymbolId>,
    parent_sec: Option<HirStorageSection>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirStorageSection {
    let lvl = entry.level.as_u8();
    if entry.flags.residency == ResidencyKind::Based && lvl != 1 && lvl != 77 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("BASED only allowed at 01/77 level"),
        ));
    }
    if entry.flags.residency == ResidencyKind::Based
        || parent_sec == Some(HirStorageSection::BasedStorage)
    {
        HirStorageSection::BasedStorage
    } else if let ExternalLinkage::External(opt_alias) = entry.flags.external {
        if lvl != 1 && lvl != 77 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("EXTERNAL only allowed at 01/77 level"),
            ));
        }
        resolve_external_section(opt_alias, item_name, entry.span, ctx)
    } else if let Some(HirStorageSection::ExternalWorkingStorage {
        external_name,
        case_mode,
    }) = parent_sec
    {
        HirStorageSection::ExternalWorkingStorage {
            external_name,
            case_mode,
        }
    } else {
        ctx.section
    }
}

/// Records multi-occurrence table-format `VALUES` constants for `item_id` when more than one literal is declared.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn record_table_init_values(
    entry: &DataEntry,
    item_id: DataItemId,
    out: &mut SolvedDataLayout,
    ctx: &SectionLayoutCtx<'_>,
) {
    if let Some(vc) = entry.value.as_ref()
        && vc.values.len() > 1
    {
        let multi: Vec<HirConstValue> = vc
            .values
            .iter()
            .filter_map(|vr| {
                crate::m17_charset::atom_to_hir_const_m17(
                    &vr.low,
                    ctx.scope,
                    ctx.symtab,
                    ctx.dialect,
                )
            })
            .collect();
        if multi.len() > 1 {
            out.table_init_values.insert(item_id, multi);
        }
    }
}

/// Resolves an `IS EXTERNAL [AS "alias"]` clause into [`HirStorageSection::ExternalWorkingStorage`],
/// diagnosing unnamed `FILLER` entries lacking an `AS` alias.
///
/// # Arguments
///
/// * `opt_alias` - Optional `AS "literal"` symbol.
/// * `item_name` - Declared item identifier (`None` for `FILLER`).
/// * `span` - Declaration span.
/// * `ctx` - Layout context.
pub(super) fn resolve_external_section(
    opt_alias: Option<SymbolId>,
    item_name: Option<SymbolId>,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirStorageSection {
    if let Some(alias_sym) = opt_alias {
        HirStorageSection::ExternalWorkingStorage {
            external_name: alias_sym,
            case_mode: HirExternalCaseMode::ExactAlias,
        }
    } else if let Some(name_sym) = item_name {
        HirStorageSection::ExternalWorkingStorage {
            external_name: name_sym,
            case_mode: HirExternalCaseMode::CanonicalUpper,
        }
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("EXTERNAL FILLER item requires an explicit AS literal"),
        ));
        ctx.section
    }
}

/// Closes any open group frames on `stack` whose level is `>= target_level`, finalizing group sizes and strides.
///
/// # Arguments
///
/// * `stack` - Open ancestor stack.
/// * `target_level` - Incoming entry level (`1` closes everything).
/// * `items` - Program `HirDataItem` arena.
/// * `ctx` - Layout context receiving group `REDEFINES` diagnostics.
pub(super) fn close_stack_to_level(
    stack: &mut Vec<AncestorFrame>,
    target_level: u8,
    items: &mut [HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    while let Some(closed) = stack.pop_if(|f| f.level >= target_level) {
        let raw_elem_len = closed
            .cursor_offset
            .saturating_sub(closed.start_offset)
            .max(1);
        let parent_dim_len = stack.last().map_or(0, |p| p.dims.len());
        let closed_idx = closed.item_id.as_u32() as usize;
        let mut group_had_own_occurs = false;
        let mut final_elem_len = raw_elem_len;
        let elem_odo_presence = if closed.variable_child_state.is_variable() {
            DynamicOdoPresence::HasDynamicOdo
        } else {
            DynamicOdoPresence::StaticSize
        };
        let odo_presence = if closed.variable_child_state.is_variable()
            || matches!(closed.own_odo, OwnOdoPresence::Present)
        {
            DynamicOdoPresence::HasDynamicOdo
        } else {
            DynamicOdoPresence::StaticSize
        };
        let child_odo_span = match closed.variable_child_state {
            VariableChildState::SeenVariableChild(sp) => Some(sp),
            VariableChildState::StaticSoFar | VariableChildState::DiagnosedVariableChild => {
                closed.own_occurs_span
            }
        };
        let mut redef_check: Option<(Option<DataItemId>, u8, u32, SourceSpan)> = None;
        items.get_mut(closed_idx).into_iter().for_each(|grp_item| {
            let mut mult = 1_u32;
            let elem_len = if grp_item.dimensions.len() > parent_dim_len {
                group_had_own_occurs = true;
                let padded_elem = align_offset_up(raw_elem_len, closed.occurs_sync_align);
                final_elem_len = padded_elem;
                grp_item
                    .dimensions
                    .last_mut()
                    .into_iter()
                    .for_each(|own_dim| {
                        own_dim.element_byte_stride = padded_elem;
                        if own_dim.max != u32::MAX {
                            mult = own_dim.max.max(1);
                        }
                    });
                padded_elem
            } else {
                raw_elem_len
            };
            let total = elem_len.saturating_mul(mult);
            grp_item.ty = HirType::Group {
                static_byte_len: elem_len,
                odo_presence: elem_odo_presence,
            };
            grp_item.total_byte_size = total;
            if let Some((val_sp, val_len)) = closed.group_value_len_check
                && val_len > total as usize
            {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(val_sp),
                    format!("`VALUE` literal length ({val_len}) exceeds group size ({total})"),
                ));
            }
            if grp_item.redefines.is_some() {
                redef_check = Some((grp_item.redefines, closed.level, total, grp_item.span));
            }
            if let Some(parent_top) = stack.last_mut() {
                let end_off = closed.start_offset.saturating_add(total);
                if grp_item.redefines.is_none() || end_off > parent_top.cursor_offset {
                    parent_top.cursor_offset = parent_top.cursor_offset.max(end_off);
                }
                if odo_presence == DynamicOdoPresence::HasDynamicOdo
                    && let Some(odo_sp) = child_odo_span
                {
                    parent_top.variable_child_state =
                        parent_top.variable_child_state.record_odo(odo_sp);
                }
            }
        });
        validate_closed_group_constraints(&closed, odo_presence, redef_check, items, ctx);
        if group_had_own_occurs {
            for desc in items.get_mut(closed_idx + 1..).unwrap_or(&mut []) {
                if let Some(inherited_dim) = desc.dimensions.get_mut(parent_dim_len) {
                    inherited_dim.element_byte_stride = final_elem_len;
                }
            }
        }
    }
}

/// Validates nested `ODO`-in-`OCCURS` and `REDEFINES` size/variable-length rules when closing a group frame.
///
/// # Arguments
///
/// * `closed` - Popped [`AncestorFrame`].
/// * `odo_presence` - Whether the group or any descendant has dynamic `ODO`.
/// * `redef_check` - Optional `(redef_target, lvl, total_sz, grp_span)` tuple.
/// * `items` - Program `HirDataItem` arena.
/// * `ctx` - Layout context.
pub(super) fn validate_closed_group_constraints(
    closed: &AncestorFrame,
    odo_presence: DynamicOdoPresence,
    redef_check: Option<(Option<DataItemId>, u8, u32, SourceSpan)>,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let diagnose_parent_occurs = matches!(closed.own_odo, OwnOdoPresence::Present)
        || ctx.dialect.odo_slide == coblang_diag::OdoSlidePolicy::FixedMaxOffsets;
    if let Some(occ_sp) = closed.own_occurs_span
        && closed.variable_child_state.is_variable()
        && ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
        && diagnose_parent_occurs
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(occ_sp),
            String::from(
                "group with `OCCURS` clause cannot contain a subordinate `OCCURS DEPENDING ON` item",
            ),
        ));
    }
    if let Some((redef_target, lvl, total_sz, grp_span)) = redef_check {
        if odo_presence == DynamicOdoPresence::HasDynamicOdo {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(grp_span),
                String::from(
                    "`REDEFINES` group cannot have variable length (`OCCURS DEPENDING ON`)",
                ),
            ));
        }
        check_redefines_size(redef_target, lvl, total_sz, grp_span, items, ctx);
    }
}

/// Returns `true` when `lhs` and `rhs` belong to the same Data Division section (treating `WorkingStorage` and `ExternalWorkingStorage` as siblings).
///
/// # Arguments
///
/// * `lhs` - First storage section.
/// * `rhs` - Second storage section.
pub(super) fn same_logical_section(lhs: HirStorageSection, rhs: HirStorageSection) -> bool {
    lhs == rhs
        || matches!(
            (lhs, rhs),
            (
                HirStorageSection::WorkingStorage
                    | HirStorageSection::ExternalWorkingStorage { .. },
                HirStorageSection::WorkingStorage
                    | HirStorageSection::ExternalWorkingStorage { .. },
            )
        )
}

/// Validates and resolves `REDEFINES target` to `(Option<DataItemId>, starting_byte_offset)`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl` - Numeric hierarchy level.
/// * `parent_frame` - Enclosing group frame.
/// * `items` - Solved items slice.
/// * `dynamic_length_items` - Items declared with `ANY LENGTH` / `ANY NUMERIC` / `DYNAMIC LENGTH`.
/// * `ctx` - Layout context.
pub(super) fn resolve_redefines_and_offset(
    entry: &DataEntry,
    lvl: u8,
    parent_frame: Option<&AncestorFrame>,
    items: &[HirDataItem],
    dynamic_length_items: &BTreeSet<DataItemId>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (Option<DataItemId>, u32) {
    let default_off = parent_frame.map_or(0, |f| f.cursor_offset);
    let Some(target_sym) = entry.redefines else {
        return (None, default_off);
    };
    if entry.clause_counts.redefines_not_first {
        emit_free_redefines_position_diag(entry.span, ctx);
    }
    if matches!(ctx.section, HirStorageSection::FileSection(_)) && lvl == 1 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` is not permitted at `01` level in `FILE SECTION`"),
        ));
    }

    let parent_id = parent_frame.map(|f| f.item_id);
    let expected_sec = parent_id
        .and_then(|pid| items.get(pid.as_u32() as usize))
        .map_or(ctx.section, |p| p.section);
    let sibling_opt = items.iter().rev().find(|it| {
        it.parent == parent_id
            && same_logical_section(it.section, expected_sec)
            && it.name == Some(target_sym)
    });

    let Some(target_item) = sibling_opt else {
        let label = ctx
            .interner
            .resolve_original(target_sym)
            .unwrap_or("target");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            format!("`REDEFINES` target `{label}` not found at same level in current group"),
        ));
        return (None, default_off);
    };

    let own_parent_dims = parent_frame.map_or(0, |f| f.dims.len());
    validate_redefines_target_item(
        entry,
        target_item,
        own_parent_dims,
        dynamic_length_items,
        ctx,
    );
    if subtree_contains_strong_typedef(target_item.id, items) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("cannot `REDEFINES` a `STRONG` typed item or group containing one"),
        ));
    }

    let root_target = target_item.redefines.unwrap_or(target_item.id);
    let start_idx = (target_item.id.as_u32() as usize).saturating_add(1);
    let has_intervention = items.get(start_idx..).unwrap_or(&[]).iter().any(|sib| {
        sib.parent == parent_id
            && same_logical_section(sib.section, expected_sec)
            && sib.level == entry.level
            && sib.redefines != Some(root_target)
    });
    if has_intervention && ctx.dialect.base_dialect != Dialect::MicroFocus {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` must immediately follow the original definition"),
        ));
    }
    (Some(root_target), target_item.byte_offset.as_u32())
}

/// Validates level, `OCCURS`, `ODO`, `ANY LENGTH`, and direct-chain rules on `target_item` for `REDEFINES`.
///
/// # Arguments
///
/// * `entry` - Redefining [`DataEntry`].
/// * `target_item` - Resolved redefined [`HirDataItem`].
/// * `own_parent_dims` - Enclosing group `OCCURS` depth.
/// * `dynamic_length_items` - Items with `ANY LENGTH` / `DYNAMIC LENGTH`.
/// * `ctx` - Layout context.
pub(super) fn validate_redefines_target_item(
    entry: &DataEntry,
    target_item: &HirDataItem,
    own_parent_dims: usize,
    dynamic_length_items: &BTreeSet<DataItemId>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if target_item.level != entry.level {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` item and target must have identical level numbers"),
        ));
    }
    if target_item.dimensions.len() > own_parent_dims {
        if matches!(
            ctx.dialect.base_dialect,
            Dialect::Gnu | Dialect::Default | Dialect::MicroFocus | Dialect::Acu
        ) {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(entry.span),
                String::from("the original definition should not have an `OCCURS` clause"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("cannot `REDEFINES` an item with an `OCCURS` clause"),
            ));
        }
    }
    let target_has_odo = matches!(
        target_item.ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) || target_item
        .dimensions
        .last()
        .is_some_and(|d| d.depending_on.is_some());
    if target_has_odo {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from(
                "the original definition cannot have variable occurrence (`OCCURS DEPENDING ON`)",
            ),
        ));
    }
    if dynamic_length_items.contains(&target_item.id) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("the original definition should not have an `ANY LENGTH` clause"),
        ));
    }
    if target_item.redefines.is_some()
        && ctx.dialect.indirect_redefines == RedefinesChainPolicy::DirectOnly
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from(
                "indirect `REDEFINES` of a redefining item is not permitted in active dialect",
            ),
        ));
    }
}

/// Returns `true` when `root_id` or any of its descendants in `items` carries a nominal `STRONG` `TYPEDEF`.
///
/// # Arguments
///
/// * `root_id` - Candidate root [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] table.
#[must_use]
pub(super) fn subtree_contains_strong_typedef(root_id: DataItemId, items: &[HirDataItem]) -> bool {
    let mut stack = vec![root_id];
    while let Some(cid) = stack.pop() {
        for it in items.iter().skip(cid.as_u32() as usize).take(1) {
            if it.strong_typedef.is_some() {
                return true;
            }
            stack.extend_from_slice(&it.children);
        }
    }
    false
}

/// Emits a diagnostic for `REDEFINES` placed after `PIC`/`USAGE`/etc. according to `free-redefines-position`.
///
/// # Arguments
///
/// * `span` - Entry span.
/// * `ctx` - Layout context.
pub(super) fn emit_free_redefines_position_diag(span: SourceSpan, ctx: &mut SectionLayoutCtx<'_>) {
    let default_disp = match ctx.dialect.base_dialect {
        Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023 => {
            coblang_diag::FeatureDisposition::Error
        }
        _ => coblang_diag::FeatureDisposition::Warning,
    };
    let disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::FreeRedefinesPosition)
        .copied()
        .unwrap_or(default_disp);
    match disp {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("`REDEFINES` clause must immediately follow entry-name"),
            ));
        }
        coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(span),
                String::from("`REDEFINES` clause not following entry-name used"),
            ));
        }
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Checks redefining item size against the redefined target size.
///
/// # Arguments
///
/// * `redef_target` - Optional target `DataItemId`.
/// * `lvl` - Numeric hierarchy level.
/// * `own_size` - Total size of redefining item.
/// * `span` - Entry span.
/// * `items` - Solved items slice.
/// * `ctx` - Layout context.
pub(super) fn check_redefines_size(
    redef_target: Option<DataItemId>,
    lvl: u8,
    own_size: u32,
    span: SourceSpan,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some(target) = redef_target.and_then(|tid| items.get(tid.as_u32() as usize)) else {
        return;
    };
    if own_size <= target.total_byte_size {
        return;
    }
    let is_external_01 = matches!(
        target.section,
        HirStorageSection::ExternalWorkingStorage { .. }
    );
    if lvl == 1 && !is_external_01 {
        let grp = if ctx.dialect.base_dialect == Dialect::Cobol85 {
            WarningGroup::Redefinition
        } else {
            WarningGroup::DialectExtension
        };
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            grp,
            Some(span),
            format!(
                "size of `01` redefining item ({own_size}) is larger than redefined item ({})",
                target.total_byte_size
            ),
        ));
        return;
    }
    match ctx.dialect.larger_redefines {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!(
                    "redefining item size ({own_size}) exceeds redefined item size ({})",
                    target.total_byte_size
                ),
            ));
        }
        coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(span),
                format!(
                    "size of redefining item ({own_size}) is larger than redefined item ({})",
                    target.total_byte_size
                ),
            ));
        }
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Validates `OCCURS` placement (`01`/`77`/`66`/`88`, `0` count, `min > max`, `UNBOUNDED`, nested `ODO`).
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl` - Numeric level.
/// * `entry_kind` - Whether this entry is a group or elementary item.
/// * `parent_frame` - Enclosing group frame.
/// * `ctx` - Layout context.
pub(super) fn validate_occurs_rules(
    entry: &DataEntry,
    lvl: u8,
    entry_kind: EntryKind,
    parent_frame: Option<&AncestorFrame>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some(occ) = &entry.occurs else {
        return;
    };
    validate_top_level_and_bounds_occurs(entry, occ, lvl, ctx);

    if occ.depending_on.is_some() && !occ.meta.has_to_clause {
        if matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
        ) && ctx.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::DefaultStandard
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(occ.span),
                String::from("`OCCURS DEPENDING ON` without `TO` phrase does not conform"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(occ.span),
                String::from("`OCCURS DEPENDING ON` without `TO` phrase used"),
            ));
        }
    } else if occ.meta.has_to_clause && occ.depending_on.is_none() {
        if ctx.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(occ.span),
                String::from("`TO` phrase without `DEPENDING` phrase"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(occ.span),
                String::from("`TO` phrase without `DEPENDING` phrase"),
            ));
        }
    }

    if let Some(ibk_sp) = occ.meta.indexed_before_key_span {
        if ctx.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(ibk_sp),
                String::from("`INDEXED BY` should follow `ASCENDING`/`DESCENDING KEY`"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(ibk_sp),
                String::from("`INDEXED BY` should follow `ASCENDING`/`DESCENDING KEY`"),
            ));
        }
    }

    if occ.depending_on.is_some()
        && parent_frame.is_some_and(|f| matches!(f.odo_nesting, OdoNesting::UnderOdo))
        && (ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
            || (ctx.dialect.base_dialect == Dialect::Gnu
                && ctx.dialect.odo_slide != coblang_diag::OdoSlidePolicy::SlideVariablyLocated
                && matches!(entry_kind, EntryKind::Elementary)))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(occ.span),
            String::from("nested `OCCURS DEPENDING ON` is not permitted in active dialect"),
        ));
    }
}

/// Validates top-level (`01`/`77`) `OCCURS` disposition and numeric/unbounded `OCCURS` bounds.
///
/// # Arguments
///
/// * `entry` - Owning AST [`DataEntry`].
/// * `occ` - Parsed [`OccursClause`].
/// * `lvl` - Numeric level (`1`..=`49` or `77`).
/// * `ctx` - Layout context.
pub(super) fn validate_top_level_and_bounds_occurs(
    entry: &DataEntry,
    occ: &OccursClause,
    lvl: u8,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if matches!(lvl, 1 | 77) {
        let default_disp = if matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
        ) {
            coblang_diag::FeatureDisposition::Unconformable
        } else {
            coblang_diag::FeatureDisposition::Ok
        };
        let disp = ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::TopLevelOccursClause)
            .copied()
            .unwrap_or(default_disp);
        match disp {
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable => {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(occ.span),
                    format!(
                        "`OCCURS` clause is not permitted at level `{lvl:02}` in active dialect"
                    ),
                ));
            }
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Archaic
            | coblang_diag::FeatureDisposition::Obsolete => {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(occ.span),
                    format!("`{lvl:02}` `OCCURS` clause used"),
                ));
            }
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
        }
    }

    match occ.max {
        OccursUpperBound::Bounded(max_n) => {
            if max_n == 0 || occ.min > max_n || (occ.meta.has_to_clause && occ.min >= max_n) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(occ.span),
                    format!("invalid `OCCURS` bounds ({} TO {max_n})", occ.min),
                ));
            }
        }
        OccursUpperBound::Unbounded => {
            if occ.meta.dynamic_spec.is_some() {
                if ctx.section == HirStorageSection::Linkage {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(occ.span),
                        String::from("`OCCURS DYNAMIC` item is not permitted in `LINKAGE SECTION`"),
                    ));
                }
            } else {
                let entry_start = SourceSpan::new(
                    entry.span.file_id,
                    entry.span.start,
                    coblang_common::ByteLength::new(1),
                    entry.span.expansion_id,
                );
                if ctx.section != HirStorageSection::Linkage {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(entry_start),
                        String::from("`OCCURS UNBOUNDED` item must be in `LINKAGE SECTION`"),
                    ));
                }
                if occ.depending_on.is_none() {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(occ.span),
                        String::from("`OCCURS UNBOUNDED` requires `DEPENDING ON`"),
                    ));
                }
                if matches!(
                    ctx.dialect.base_dialect,
                    Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014
                ) {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0009DialectUnconformable,
                        Some(occ.span),
                        String::from("`OCCURS UNBOUNDED` does not conform to active dialect"),
                    ));
                }
            }
        }
    }
}

/// Validates the clauses on a level-`66` entry and extracts `(data_name, renames_clause)`.
///
/// # Arguments
///
/// * `entry` - AST `66` entry.
/// * `sink` - [`DiagnosticSink`] receiving layout diagnostics.
pub(super) fn validate_renames_header<'a>(
    entry: &'a DataEntry,
    sink: &mut DiagnosticSink,
) -> Option<(SymbolId, &'a coblang_syntax::ast::RenamesRange)> {
    if entry.picture.is_some()
        || entry.usage.is_some()
        || entry.occurs.is_some()
        || entry.value.is_some()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from(
                "level `66 RENAMES` cannot specify `PICTURE`, `USAGE`, `OCCURS`, or `VALUE`",
            ),
        ));
    }
    let DataEntryName::Named(sym) = entry.name else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `66` entry requires a data-name before `RENAMES`"),
        ));
        return None;
    };
    let Some(ren) = &entry.renames else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `66` entry requires a `RENAMES` clause"),
        ));
        return None;
    };
    Some((sym, ren))
}
