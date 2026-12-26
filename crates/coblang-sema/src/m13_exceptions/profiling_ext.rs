//! Cohesive `profiling_ext` submodule for `m13_exceptions`.

use super::arith_and_bounds_ec::stmt_primary_span;
use super::debug_and_trace::make_rt_hook_stmt;
use super::profiling::{is_user_entry_stmt, sync_iso2023_io_stmt_block, trace_verb_label};
use super::{
    DumpItemAttr, DumpTreeWalkCtx, DumpVarHookSpec, MemGuardHookSpec, UnitDebugFeatureFlags,
    UnitDebugInstrumentationPlan,
};
use crate::lower_hir::UnitLowerCtx;
use coblang_common::{
    ByteOffset, DataItemId, FileConnectorId, LevelNumber, ProcedureId, ProgramUnitId, SourceSpan,
};
use coblang_hir::{
    BinaryEndianness, Comp6Mode, ExceptionCheckMask, HirDataItem, HirDebugContents,
    HirDebugTraceStmt, HirDeclRef, HirOccursDim, HirParagraph, HirPlace, HirStmt,
    HirStorageSection, HirType, JustifiedSpec, NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_rt_core::exceptions::DumpValueSpec;
use coblang_syntax::ast::{ProcedureDivision, Stmt};
use std::collections::BTreeMap;

/// Prepends a `SYNC_IO` hook at the start of a non-empty inline conditional handler and recurses into it.
///
/// # Arguments
///
/// * `handler` - Mutable inline conditional handler statement list.
/// * `fc` - Target [`FileConnectorId`].
/// * `verb` - Canonical COBOL I/O verb name.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `span` - Statement source span.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn prepend_and_sync_handler(
    handler: &mut Vec<HirStmt>,
    fc: FileConnectorId,
    verb: &str,
    proc_lbl: &str,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
) {
    if !handler.is_empty() {
        let mut next = Vec::with_capacity(handler.len() + 1);
        maybe_push_io_sync(fc, verb, proc_lbl, span, plan, &mut next);
        next.extend(sync_iso2023_io_stmt_block(
            std::mem::take(handler),
            proc_lbl,
            plan,
        ));
        *handler = next;
    }
}

/// Appends a `__M13_RT__:SYNC_IO:{verb}` [`HirStmt::DebugTrace`] hook if `fc` has a `Cobol2023` `FILE STATUS` item.
///
/// # Arguments
///
/// * `fc` - Target [`FileConnectorId`].
/// * `verb` - Canonical COBOL I/O verb name.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `span` - Statement source span.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn maybe_push_io_sync(
    fc: FileConnectorId,
    verb: &str,
    proc_lbl: &str,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    if let Some((fname, st_pl)) = plan.iso2023_io_status_hooks.get(&fc) {
        let dummy_decl = HirDeclRef {
            owner_unit: ProgramUnitId::new(0),
            proc_start: ProcedureId::new(0),
            proc_end: ProcedureId::new(0),
        };
        out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: dummy_decl,
            line_text: format!("__M13_RT__:SYNC_IO:{verb}"),
            name_text: format!("{proc_lbl}\t{fname}"),
            subscripts: Vec::new(),
            contents: HirDebugContents::PlaceValue(st_pl.clone()),
            span,
        })));
    }
}

/// Maps a resolved [`HirType`] to its [`DumpValueSpec`] for `-fdump` formatting.
///
/// # Arguments
///
/// * `ty` - Resolved item [`HirType`].
/// * `target_endianness` - Active [`coblang_common::TargetEndianness`] for `BinaryEndianness::Native`.
#[must_use]
pub(super) fn hir_type_to_dump_spec(
    ty: &HirType,
    target_endianness: coblang_common::TargetEndianness,
) -> DumpValueSpec {
    match ty {
        HirType::Group { .. } => DumpValueSpec::Group,
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => {
            let (signed, leading_sign, separate_sign) = match sign {
                NumericSignSpec::Unsigned => (false, false, false),
                NumericSignSpec::EmbeddedTrailing => (true, false, false),
                NumericSignSpec::EmbeddedLeading => (true, true, false),
                NumericSignSpec::SeparateTrailing => (true, false, true),
                NumericSignSpec::SeparateLeading => (true, true, true),
            };
            DumpValueSpec::ZonedDecimal {
                digits: digits.get(),
                scale: u8::try_from(scale.get().max(0)).unwrap_or(0),
                signed,
                leading_sign,
                separate_sign,
            }
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => DumpValueSpec::PackedDecimal {
            digits: digits.get(),
            scale: u8::try_from(scale.get().max(0)).unwrap_or(0),
            signed: *sign == Signedness::Signed,
            comp6: *unsigned_comp6 == Comp6Mode::UnsignedComp6,
        },
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        } => {
            let sc_u8 = u8::try_from(scale.get().max(0)).unwrap_or(0);
            let min_d = if *trunc == TruncationPolicy::FullBinaryRange && *byte_width == 1 {
                3_u8
            } else {
                1_u8
            };
            let disp_digits = digits.get().max(min_d);
            let big_endian = match endian {
                BinaryEndianness::BigEndian => true,
                BinaryEndianness::Native => target_endianness.is_big_endian(),
            };
            DumpValueSpec::BinaryInt {
                digits: disp_digits,
                scale: sc_u8,
                signed: *sign == Signedness::Signed,
                big_endian,
            }
        }
        HirType::Pointer | HirType::ProgramPointer => DumpValueSpec::Pointer,
        HirType::Index => DumpValueSpec::BinaryInt {
            digits: 9,
            scale: 0,
            signed: true,
            big_endian: target_endianness.is_big_endian(),
        },
        _ => DumpValueSpec::Alphanumeric,
    }
}

/// Collects non-synthesized data items (including `FILLER` and `OCCURS` expansions) in `ctx.layout.items` for `-fdump`.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `out` - Output [`DumpVarHookSpec`] vector.
/// * `fd_names_out` - Output `FileConnectorId -> original_fd_name` map.
pub(super) fn collect_unit_dump_vars(
    ctx: &UnitLowerCtx<'_>,
    out: &mut Vec<DumpVarHookSpec>,
    fd_names_out: &mut BTreeMap<FileConnectorId, String>,
) {
    let fd_scope_ok = ctx
        .dialect
        .dump_divisions_mask
        .contains(coblang_diag::DumpDivisionScope::File);
    for fc in ctx.files.iter() {
        let fd_orig = ctx
            .interner
            .resolve_original(fc.name)
            .unwrap_or("FILE")
            .to_owned();
        if fd_scope_ok && let Some(st_id) = fc.status_item {
            let st_ty = ctx.layout.items.get(st_id.as_u32() as usize).map_or(
                HirType::Alphanumeric {
                    byte_len: 2,
                    justified: JustifiedSpec::Left,
                },
                |it| it.ty.clone(),
            );
            out.push(DumpVarHookSpec {
                section_code: 0,
                level_flags: DumpValueSpec::Alphanumeric.to_packed_bits(1),
                slot_and_offset: 0,
                is_dynamic_base: false,
                display_name: format!("\x01FD_STATUS\t{fd_orig}"),
                place: HirPlace {
                    item: st_id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: Vec::new(),
                    refmod: None,
                    effective_ty: st_ty,
                    check_mask: ExceptionCheckMask::NONE,
                    span: fc.span,
                },
            });
        }
        let _ignored = fd_names_out.insert(fc.id, fd_orig);
    }

    let walk_ctx = DumpTreeWalkCtx {
        ctx,
        fd_names: fd_names_out,
    };
    let mut next_slot_id = 1_u32;
    for item in &ctx.layout.items {
        if item.parent.is_none() && item.ty != HirType::Index {
            collect_root_indexed_by_dump_vars(item, &walk_ctx, &mut next_slot_id, out);
            collect_dump_item_recursive(item, &[], 0, &walk_ctx, &mut next_slot_id, out);
        }
    }
}

/// Emits `INDEX` [`DumpVarHookSpec`] entries (`level == 0`) for every `INDEXED BY` variable owned by `root` or its descendants.
///
/// # Arguments
///
/// * `item` - Current [`HirDataItem`] inside a top-level Data Division tree.
/// * `wctx` - Shared [`DumpTreeWalkCtx`].
/// * `next_slot_id` - Monotonic 1-based slot identifier counter.
/// * `out` - Output [`DumpVarHookSpec`] accumulator.
pub(super) fn collect_root_indexed_by_dump_vars(
    item: &HirDataItem,
    wctx: &DumpTreeWalkCtx<'_, '_>,
    next_slot_id: &mut u32,
    out: &mut Vec<DumpVarHookSpec>,
) {
    use coblang_diag::DumpDivisionScope as Scope;
    let (sec_code, scope, fd_name) = match item.section {
        HirStorageSection::FileSection(fc_id) => (
            0_i64,
            Scope::File,
            wctx.fd_names.get(&fc_id).map_or("FILE", String::as_str),
        ),
        HirStorageSection::WorkingStorage
        | HirStorageSection::ExternalWorkingStorage { .. }
        | HirStorageSection::InheritedGlobal { .. }
        | HirStorageSection::BasedStorage => (1_i64, Scope::WorkingStorage, ""),
        HirStorageSection::LocalStorage => (2_i64, Scope::LocalStorage, ""),
        HirStorageSection::Linkage => (3_i64, Scope::Linkage, ""),
        _ => return,
    };
    if !wctx.ctx.dialect.dump_divisions_mask.contains(scope) {
        return;
    }
    let parent_dims = item
        .parent
        .and_then(|pid| wctx.ctx.layout.items.get(pid.as_u32() as usize))
        .map_or(0, |p| p.dimensions.len());
    let own_dims = item.dimensions.get(parent_dims..).unwrap_or(&[]);
    let idx_spec =
        hir_type_to_dump_spec(&HirType::Index, wctx.ctx.dialect.target_arch.endianness());
    let level_flags = idx_spec.to_packed_bits(0);
    for dim in own_dims {
        for idx_item in dim
            .indexed_by
            .iter()
            .filter_map(|idx_id| wctx.ctx.layout.items.get(idx_id.as_u32() as usize))
        {
            let idx_orig = idx_item
                .name
                .and_then(|s| wctx.ctx.interner.resolve_original(s).ok())
                .unwrap_or("INDEX");
            let slot_id = *next_slot_id;
            *next_slot_id = next_slot_id.saturating_add(1);
            out.push(DumpVarHookSpec {
                section_code: sec_code,
                level_flags,
                slot_and_offset: i64::from(slot_id),
                is_dynamic_base: false,
                display_name: format!("{fd_name}\t{idx_orig}\t"),
                place: HirPlace {
                    item: idx_item.id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: Vec::new(),
                    refmod: None,
                    effective_ty: HirType::Index,
                    check_mask: ExceptionCheckMask::NONE,
                    span: idx_item.span,
                },
            });
        }
    }
    for ch in item
        .children
        .iter()
        .filter_map(|cid| wctx.ctx.layout.items.get(cid.as_u32() as usize))
    {
        collect_root_indexed_by_dump_vars(ch, wctx, next_slot_id, out);
    }
}

/// Recursively expands `item` (and its `OCCURS` dimensions + non-`REDEFINES` children) into `out`.
///
/// # Arguments
///
/// * `item` - Current [`HirDataItem`].
/// * `inherited_subs` - Active 1-based ancestor subscripts.
/// * `inherited_off` - Accumulated byte offset from ancestor `OCCURS` strides.
/// * `wctx` - Shared [`DumpTreeWalkCtx`].
/// * `next_slot_id` - Monotonic 1-based slot identifier counter.
/// * `out` - Output [`DumpVarHookSpec`] accumulator.
pub(super) fn collect_dump_item_recursive(
    item: &HirDataItem,
    inherited_subs: &[u32],
    inherited_off: u32,
    wctx: &DumpTreeWalkCtx<'_, '_>,
    next_slot_id: &mut u32,
    out: &mut Vec<DumpVarHookSpec>,
) {
    use coblang_diag::DumpDivisionScope as Scope;
    if item.redefines.is_some() {
        return;
    }
    let orig_name = if let Some(sym) = item.name {
        let orig = wctx.ctx.interner.resolve_original(sym).unwrap_or("");
        if orig.is_empty() | orig.starts_with("__") | orig.eq_ignore_ascii_case("DEBUG-ITEM") {
            return;
        }
        orig
    } else {
        "FILLER"
    };
    let (sec_code, scope, fd_name, is_dyn) = match item.section {
        HirStorageSection::FileSection(fc_id) => (
            0_i64,
            Scope::File,
            wctx.fd_names.get(&fc_id).map_or("FILE", String::as_str),
            false,
        ),
        HirStorageSection::WorkingStorage
        | HirStorageSection::ExternalWorkingStorage { .. }
        | HirStorageSection::InheritedGlobal { .. } => (1_i64, Scope::WorkingStorage, "", false),
        HirStorageSection::BasedStorage => (1_i64, Scope::WorkingStorage, "", true),
        HirStorageSection::LocalStorage => (2_i64, Scope::LocalStorage, "", false),
        HirStorageSection::Linkage => (3_i64, Scope::Linkage, "", true),
        _ => return,
    };
    if !wctx.ctx.dialect.dump_divisions_mask.contains(scope) {
        return;
    }
    let level_u8 = item.level.as_u8();
    let val_spec = hir_type_to_dump_spec(&item.ty, wctx.ctx.dialect.target_arch.endianness());
    let level_flags = val_spec.to_packed_bits(level_u8);
    let own_dims = item.dimensions.get(inherited_subs.len()..).unwrap_or(&[]);
    expand_own_dump_dims(
        DumpItemAttr {
            item,
            orig_name,
            fd_name,
            sec_code,
            level_flags,
            is_dyn,
        },
        own_dims,
        inherited_subs,
        inherited_off,
        wctx,
        next_slot_id,
        out,
    );
}

/// Expands `own_dims` for `attr.item`, emitting a [`DumpVarHookSpec`] and recursing into `item.children` for each occurrence.
///
/// # Arguments
///
/// * `attr` - Invariant [`DumpItemAttr`] metadata for the current item.
/// * `own_dims` - Remaining own `OCCURS` dimensions on `attr.item`.
/// * `cur_subs` - Active 1-based subscripts accumulated so far.
/// * `cur_off` - Accumulated byte offset from `OCCURS` strides.
/// * `wctx` - Shared [`DumpTreeWalkCtx`].
/// * `next_slot_id` - Monotonic 1-based slot identifier counter.
/// * `out` - Output [`DumpVarHookSpec`] accumulator.
pub(super) fn expand_own_dump_dims(
    attr: DumpItemAttr<'_>,
    own_dims: &[HirOccursDim],
    cur_subs: &[u32],
    cur_off: u32,
    wctx: &DumpTreeWalkCtx<'_, '_>,
    next_slot_id: &mut u32,
    out: &mut Vec<DumpVarHookSpec>,
) {
    if let Some((dim, rest_dims)) = own_dims.split_first() {
        let bound = dim.max.min(256);
        let mut sub_buf = cur_subs.to_vec();
        for occ in 0..bound {
            sub_buf.push(occ + 1);
            let next_off = cur_off.saturating_add(occ.saturating_mul(dim.element_byte_stride));
            expand_own_dump_dims(attr, rest_dims, &sub_buf, next_off, wctx, next_slot_id, out);
            let _ignored = sub_buf.pop();
        }
        return;
    }
    let DumpItemAttr {
        item,
        orig_name,
        fd_name,
        sec_code,
        level_flags,
        is_dyn,
    } = attr;
    let slot_id = *next_slot_id;
    *next_slot_id = next_slot_id.saturating_add(1);
    let slot_and_offset = (i64::from(cur_off) << 32) | i64::from(slot_id);
    let mut subs_csv = String::new();
    for (i, &s) in cur_subs.iter().enumerate() {
        if i > 0 {
            subs_csv.push(',');
        }
        subs_csv.push_str(&s.to_string());
    }
    out.push(DumpVarHookSpec {
        section_code: sec_code,
        level_flags,
        slot_and_offset,
        is_dynamic_base: is_dyn,
        display_name: format!("{fd_name}\t{orig_name}\t{subs_csv}"),
        place: HirPlace {
            item: item.id,
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: item.ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span: item.span,
        },
    });
    for child in item
        .children
        .iter()
        .filter_map(|cid| wctx.ctx.layout.items.get(cid.as_u32() as usize))
    {
        collect_dump_item_recursive(child, cur_subs, cur_off, wctx, next_slot_id, out);
    }
}

/// Allocates 8-byte `-fmemory-check` canary `HirDataItem`s after top-level Working-Storage items.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `span` - Synthetic unit header [`SourceSpan`].
/// * `out` - Output [`MemGuardHookSpec`] vector.
pub(super) fn allocate_unit_mem_guards(
    ctx: &mut UnitLowerCtx<'_>,
    span: SourceSpan,
    out: &mut Vec<MemGuardHookSpec>,
) {
    let mut roots_to_guard = Vec::new();
    for item in &ctx.layout.items {
        if item.parent.is_none()
            && (item.section == HirStorageSection::WorkingStorage)
            && matches!(
                item.level,
                LevelNumber::Hierarchy(1) | LevelNumber::Independent77
            )
            && let Some(sym) = item.name
        {
            let orig = ctx.interner.resolve_original(sym).unwrap_or("");
            if !orig.is_empty() & !orig.starts_with("__") & !orig.eq_ignore_ascii_case("DEBUG-ITEM")
            {
                roots_to_guard.push((item.id, orig.to_owned(), item.total_byte_size.max(1)));
            }
        }
    }
    let guard_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let pointer_only =
        ctx.dialect.memory_check_policy == coblang_diag::MemoryCheckPolicy::PointerOnly;
    for (root_id, root_name, cur_sz) in roots_to_guard {
        let cid_u32 = u32::try_from(ctx.layout.items.len()).unwrap_or(0);
        let canary_id = DataItemId::new(cid_u32);
        let _ignored = ctx
            .layout
            .items
            .get_mut(root_id.as_u32() as usize)
            .map(|root_mut| {
                root_mut.total_byte_size = cur_sz.saturating_add(8);
                root_mut.children.push(canary_id);
            });
        ctx.layout.items.push(HirDataItem {
            id: canary_id,
            scope: ctx.scope,
            name: None,
            level: LevelNumber::Hierarchy(49),
            parent: Some(root_id),
            children: Vec::new(),
            section: HirStorageSection::WorkingStorage,
            ty: guard_ty.clone(),
            byte_offset: ByteOffset::new(cur_sz),
            total_byte_size: 8,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span,
        });
        out.push(MemGuardHookSpec {
            after_item_name: if pointer_only {
                String::from("*")
            } else {
                root_name
            },
            canary_place: HirPlace {
                item: canary_id,
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: guard_ty.clone(),
                check_mask: ExceptionCheckMask::NONE,
                span,
            },
        });
    }
}

/// Checks whether `stmts` contains at least one AST `CALL` statement.
///
/// # Arguments
///
/// * `stmts` - AST statement slice.
#[must_use]
pub(super) fn ast_stmts_have_call(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|st| match st {
        Stmt::Call { .. } => true,
        Stmt::If {
            then_body,
            else_body,
            ..
        } => ast_stmts_have_call(then_body) || ast_stmts_have_call(else_body),
        Stmt::PerformInline { body, .. } => ast_stmts_have_call(body),
        Stmt::Evaluate {
            branches,
            when_other,
            ..
        } => {
            branches.iter().any(|w| ast_stmts_have_call(&w.body)) || ast_stmts_have_call(when_other)
        }
        _ => false,
    })
}

/// Appends a trailing 136-byte `*INIT` internal call-table canary after the last Working-Storage
/// `01`/`77` root when `-debug` is active alongside `LINKAGE`/`BASED` items and `CALL` (`run_misc/0211`).
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `span` - Synthetic unit header [`SourceSpan`].
/// * `out` - Output [`MemGuardHookSpec`] vector.
pub(super) fn allocate_unit_init_call_guard(
    ctx: &mut UnitLowerCtx<'_>,
    proc_div: &ProcedureDivision,
    span: SourceSpan,
    out: &mut Vec<MemGuardHookSpec>,
) {
    let has_ptr_section = ctx.layout.items.iter().any(|it| {
        matches!(
            it.section,
            HirStorageSection::Linkage | HirStorageSection::BasedStorage
        )
    });
    if !has_ptr_section {
        return;
    }
    let has_call = proc_div
        .initial_sentences
        .iter()
        .any(|s| ast_stmts_have_call(&s.statements))
        || proc_div.paragraphs.iter().any(|p| {
            p.sentences
                .iter()
                .any(|s| ast_stmts_have_call(&s.statements))
        })
        || proc_div.sections.iter().any(|sec| {
            sec.initial_sentences
                .iter()
                .any(|s| ast_stmts_have_call(&s.statements))
                || sec.paragraphs.iter().any(|p| {
                    p.sentences
                        .iter()
                        .any(|s| ast_stmts_have_call(&s.statements))
                })
        });
    if !has_call {
        return;
    }
    let last_ws_root = ctx
        .layout
        .items
        .iter()
        .rev()
        .find(|item| {
            item.parent.is_none()
                && item.section == HirStorageSection::WorkingStorage
                && matches!(
                    item.level,
                    LevelNumber::Hierarchy(1) | LevelNumber::Independent77
                )
                && item
                    .name
                    .and_then(|s| ctx.interner.resolve_original(s).ok())
                    .is_some_and(|orig| {
                        !orig.starts_with("__") && !orig.eq_ignore_ascii_case("DEBUG-ITEM")
                    })
        })
        .map(|item| (item.id, item.total_byte_size.max(1)));
    let Some((root_id, cur_sz)) = last_ws_root else {
        return;
    };
    let guard_ty = HirType::Alphanumeric {
        byte_len: 136,
        justified: JustifiedSpec::Left,
    };
    let cid_u32 = u32::try_from(ctx.layout.items.len()).unwrap_or(0);
    let canary_id = DataItemId::new(cid_u32);
    let _ignored = ctx
        .layout
        .items
        .get_mut(root_id.as_u32() as usize)
        .map(|root_mut| {
            root_mut.total_byte_size = cur_sz.saturating_add(136);
            root_mut.children.push(canary_id);
        });
    ctx.layout.items.push(HirDataItem {
        id: canary_id,
        scope: ctx.scope,
        name: None,
        level: LevelNumber::Hierarchy(49),
        parent: Some(root_id),
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: guard_ty.clone(),
        byte_offset: ByteOffset::new(cur_sz),
        total_byte_size: 136,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span,
    });
    out.push(MemGuardHookSpec {
        after_item_name: String::from("*INIT"),
        canary_place: HirPlace {
            item: canary_id,
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: guard_ty,
            check_mask: ExceptionCheckMask::NONE,
            span,
        },
    });
}

/// Injects `DUMP:{ENTER,VAR,LOC,LEAVE}` and `MEM:{INIT,CHECK}` hooks into `entry_stmts` and `procedures`.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable top-level `PROCEDURE DIVISION` entry statements.
/// * `procedures` - Mutable unit [`HirParagraph`] list.
/// * `normal_proc_cnt` - Exclusive upper bound of non-declarative `ProcedureId`s.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn apply_dump_and_memcheck_instrumentation(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    plan: &UnitDebugInstrumentationPlan,
) {
    let dummy_decl = HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    };
    let u_span = plan.unit_decl_span;
    let norm_len = (normal_proc_cnt as usize).min(procedures.len());
    let entry_span = entry_stmts
        .iter()
        .find(|s| is_user_entry_stmt(s))
        .map(stmt_primary_span)
        .or_else(|| procedures.first().filter(|_| norm_len > 0).map(|p| p.span))
        .unwrap_or(u_span);
    let mut prologue = Vec::new();
    let flag_ch = if plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::DUMP_ENABLED)
    {
        '1'
    } else {
        '0'
    };
    prologue.push(make_rt_hook_stmt(
        format!("DUMP:ENTER:{flag_ch}"),
        format!("{}\tJan 25 2002 12:00:00", plan.unit_orig_name),
        entry_span,
    ));
    for dv in &plan.dump_vars {
        prologue.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: dummy_decl,
            line_text: format!(
                "__M13_RT__:DUMP:VAR:{}:{}:{}",
                dv.section_code, dv.level_flags, dv.slot_and_offset
            ),
            name_text: dv.display_name.clone(),
            subscripts: Vec::new(),
            contents: HirDebugContents::PlaceValue(dv.place.clone()),
            span: dv.place.span,
        })));
    }
    for mg in &plan.mem_guards {
        prologue.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: dummy_decl,
            line_text: String::from("__M13_RT__:MEM:INIT"),
            name_text: mg.after_item_name.clone(),
            subscripts: Vec::new(),
            contents: HirDebugContents::PlaceValue(mg.canary_place.clone()),
            span: u_span,
        })));
    }

    let inst_entry = instrument_dump_mem_block(std::mem::take(entry_stmts), "", plan);
    prologue.extend(inst_entry);
    *entry_stmts = prologue;

    let mut cur_sec: Option<String> = None;
    for para in procedures.iter_mut().take(norm_len) {
        let p_orig = plan
            .proc_orig_names
            .get(&para.id)
            .cloned()
            .unwrap_or_default();
        let proc_lbl = if para.kind == coblang_hir::HirProcKind::SectionHeader {
            cur_sec = Some(p_orig.clone());
            p_orig
        } else if let Some(ref s) = cur_sec {
            format!("{p_orig} OF {s}")
        } else {
            p_orig
        };
        para.statements =
            instrument_dump_mem_block(std::mem::take(&mut para.statements), &proc_lbl, plan);
    }

    let tail = match procedures
        .get_mut(norm_len.wrapping_sub(1))
        .filter(|_| norm_len > 0)
    {
        Some(p) => &mut p.statements,
        None => entry_stmts,
    };
    if !matches!(
        tail.last(),
        Some(HirStmt::Return { .. } | HirStmt::Jump { .. })
    ) {
        tail.push(make_rt_hook_stmt(
            String::from("DUMP:LOC"),
            String::from("\x01FALLTHROUGH\t"),
            u_span,
        ));
    }
}

/// Appends `DUMP:VAR` refresh hooks for pointer-backed (`BasedStorage` / `Linkage`) items after pointer mutations.
///
/// # Arguments
///
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `span` - Mutating statement [`SourceSpan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn append_dynamic_dump_var_refresh(
    plan: &UnitDebugInstrumentationPlan,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
) {
    let dummy_decl = HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    };
    for dv in &plan.dump_vars {
        if dv.is_dynamic_base {
            out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                section: dummy_decl,
                line_text: format!(
                    "__M13_RT__:DUMP:VAR:{}:{}:{}",
                    dv.section_code, dv.level_flags, dv.slot_and_offset
                ),
                name_text: dv.display_name.clone(),
                subscripts: Vec::new(),
                contents: HirDebugContents::PlaceValue(dv.place.clone()),
                span,
            })));
        }
    }
}

/// Recursively instruments a statement block with `DUMP:LOC`, `DUMP:LEAVE`, and `MEM:CHECK` hooks.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn instrument_dump_mem_block(
    stmts: Vec<HirStmt>,
    proc_lbl: &str,
    plan: &UnitDebugInstrumentationPlan,
) -> Vec<HirStmt> {
    let has_init_call_guard = plan.mem_guards.iter().any(|g| g.after_item_name == "*INIT");
    let want_mem = !plan.mem_guards.is_empty() && !has_init_call_guard;
    let mut out = Vec::with_capacity(stmts.len() * 2);
    for stmt in stmts {
        match stmt {
            HirStmt::DisplayGuarded {
                operands,
                device,
                advancing,
                on_exception,
                not_on_exception,
                span,
            } => {
                out.push(make_rt_hook_stmt(
                    String::from("DUMP:LOC"),
                    format!("{proc_lbl}\tDISPLAY"),
                    span,
                ));
                out.push(HirStmt::DisplayGuarded {
                    operands,
                    device,
                    advancing,
                    on_exception: instrument_dump_mem_block(on_exception, proc_lbl, plan),
                    not_on_exception: instrument_dump_mem_block(not_on_exception, proc_lbl, plan),
                    span,
                });
            }
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: instrument_dump_mem_block(body, proc_lbl, plan),
                    span,
                });
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                out.push(make_rt_hook_stmt(
                    String::from("DUMP:LOC"),
                    format!("{proc_lbl}\tIF"),
                    span,
                ));
                out.push(HirStmt::If {
                    cond,
                    then_body: instrument_dump_mem_block(then_body, proc_lbl, plan),
                    else_body: instrument_dump_mem_block(else_body, proc_lbl, plan),
                    span,
                });
            }
            HirStmt::Loop {
                kind,
                test_before,
                until,
                body,
                cycle_step,
                span,
            } => {
                out.push(HirStmt::Loop {
                    kind,
                    test_before,
                    until,
                    body: instrument_dump_mem_block(body, proc_lbl, plan),
                    cycle_step: instrument_dump_mem_block(cycle_step, proc_lbl, plan),
                    span,
                });
            }
            HirStmt::PerformRange {
                start_proc,
                end_proc,
                span,
            } => {
                emit_perform_range_dump_mem(
                    start_proc, end_proc, span, proc_lbl, want_mem, &mut out,
                );
            }
            other => {
                emit_other_dump_mem_stmt(
                    other,
                    proc_lbl,
                    (has_init_call_guard, want_mem),
                    plan,
                    &mut out,
                );
            }
        }
    }
    out
}

/// Wraps an out-of-line [`HirStmt::PerformRange`] with `DUMP:LOC` stack push/pop and optional `MEM:CHECK` hooks.
///
/// # Arguments
///
/// * `start_proc` - First performed [`ProcedureId`].
/// * `end_proc` - Last performed [`ProcedureId`].
/// * `span` - Statement [`SourceSpan`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `want_mem` - Whether post-statement `MEM:CHECK` hooks are active.
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_perform_range_dump_mem(
    start_proc: ProcedureId,
    end_proc: ProcedureId,
    span: SourceSpan,
    proc_lbl: &str,
    want_mem: bool,
    out: &mut Vec<HirStmt>,
) {
    out.push(make_rt_hook_stmt(
        String::from("DUMP:LOC"),
        format!("{proc_lbl}\tPERFORM"),
        span,
    ));
    out.push(make_rt_hook_stmt(
        String::from("DUMP:LOC"),
        String::from("\x01PUSH\t"),
        span,
    ));
    out.push(HirStmt::PerformRange {
        start_proc,
        end_proc,
        span,
    });
    out.push(make_rt_hook_stmt(
        String::from("DUMP:LOC"),
        String::from("\x01POP\t"),
        span,
    ));
    if want_mem {
        out.push(make_rt_hook_stmt(
            String::from("MEM:CHECK"),
            String::new(),
            span,
        ));
    }
}

/// Emits `DUMP:LOC`, `*INIT` call guard, `FD_OPEN`/`FD_CLOSE`, dynamic dump refresh, and `MEM:CHECK` hooks around a leaf [`HirStmt`].
///
/// # Arguments
///
/// * `other` - Leaf [`HirStmt`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `guard_flags` - `(has_init_call_guard, want_mem)` memory-check flags.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_other_dump_mem_stmt(
    other: HirStmt,
    proc_lbl: &str,
    guard_flags: (bool, bool),
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    let (has_init_call_guard, want_mem) = guard_flags;
    if let HirStmt::Return { mode, code, span } = other {
        if want_mem {
            out.push(make_rt_hook_stmt(
                String::from("MEM:CHECK"),
                String::new(),
                span,
            ));
        }
        out.push(make_rt_hook_stmt(
            String::from("DUMP:LEAVE"),
            String::new(),
            span,
        ));
        out.push(HirStmt::Return { mode, code, span });
        return;
    }
    let sp = stmt_primary_span(&other);
    let dump_enabled = plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::DUMP_ENABLED);
    let is_ptr_mut = dump_enabled
        && matches!(
            other,
            HirStmt::Allocate(_) | HirStmt::Free { .. } | HirStmt::SetPointer(_)
        );
    let fd_events: Vec<(&'static str, FileConnectorId)> = if dump_enabled {
        match &other {
            HirStmt::FileOpen(s) => s.entries.iter().map(|e| ("FD_OPEN", e.file)).collect(),
            HirStmt::FileClose(s) => s.entries.iter().map(|e| ("FD_CLOSE", e.file)).collect(),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    if !matches!(
        other,
        HirStmt::DebugTrace(_) | HirStmt::CheckException(_) | HirStmt::SetTurn(_)
    ) {
        let verb = trace_verb_label(&other).unwrap_or("STATEMENT");
        out.push(make_rt_hook_stmt(
            String::from("DUMP:LOC"),
            format!("{proc_lbl}\t{verb}"),
            sp,
        ));
    }
    if has_init_call_guard && matches!(other, HirStmt::Call(_)) {
        out.push(make_rt_hook_stmt(
            String::from("MEM:CHECK"),
            String::new(),
            sp,
        ));
    }
    out.push(other);
    for (ev_tag, fc_id) in fd_events {
        let fd_nm = plan
            .dump_file_names
            .get(&fc_id)
            .map_or("FILE", String::as_str);
        out.push(make_rt_hook_stmt(
            String::from("DUMP:LOC"),
            format!("\x01{ev_tag}\t{fd_nm}"),
            sp,
        ));
    }
    if is_ptr_mut {
        append_dynamic_dump_var_refresh(plan, sp, out);
    }
    if want_mem {
        out.push(make_rt_hook_stmt(
            String::from("MEM:CHECK"),
            String::new(),
            sp,
        ));
    }
}
