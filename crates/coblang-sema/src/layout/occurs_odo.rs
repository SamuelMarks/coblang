//! Cohesive `occurs_odo` submodule for `layout`.

use super::redefines_and_renames::{same_logical_section, validate_renames_header};
use super::{AncestorFrame, ConstExprTok, RenamesEndpointRole, SectionLayoutCtx, SolvedDataLayout};
use crate::symbols::{ResolvedSymbol, SymbolCandidate};
use coblang_common::{
    ByteOffset, DataItemId, Dialect, LevelNumber, ScaleFactor, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DynamicOdoPresence, HirConstValue, HirDataItem, HirDecimalSign, HirStorageSection, HirType,
};
use coblang_syntax::ast::{DataEntry, OccursClause, OccursUpperBound, ResidencyKind};

/// Resolves a `RENAMES` endpoint path (`from` or `thru`), preferring descendants of `anchor` when unqualified.
///
/// # Arguments
///
/// * `path` - Qualified endpoint symbol path.
/// * `anchor` - Optional associated `01`/`77` record anchor.
/// * `role` - Start (`RENAMES`) vs end (`THRU`) endpoint role.
/// * `span` - `RENAMES` clause span.
/// * `items` - Solved items slice.
/// * `ctx` - Layout context.
pub(super) fn resolve_renames_endpoint(
    path: &[SymbolId],
    anchor: Option<DataItemId>,
    role: RenamesEndpointRole,
    span: SourceSpan,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<(DataItemId, HirDataItem)> {
    let (&base, quals) = path.split_first()?;
    if quals.is_empty()
        && let Some(anc) = anchor
    {
        let scoped: Vec<DataItemId> = items
            .iter()
            .filter(|it| {
                it.name == Some(base)
                    && it.level != LevelNumber::Renames66
                    && root_anchor_of_item(it.id, items) == anc
            })
            .map(|it| it.id)
            .collect();
        if let [single] = scoped.as_slice() {
            return items
                .get(single.as_u32() as usize)
                .map(|it| (*single, it.clone()));
        }
    }
    match ctx
        .symtab
        .resolve_symbol(ctx.scope, base, quals, span, ctx.interner, ctx.sink)
    {
        Some(ResolvedSymbol::DataItem(id)) => {
            items.get(id.as_u32() as usize).map(|it| (id, it.clone()))
        }
        Some(ResolvedSymbol::Condition88(_)) => {
            let msg = match role {
                RenamesEndpointRole::ThruEnd => {
                    "`RENAMES THRU` may not reference a level `88` condition-name"
                }
                RenamesEndpointRole::FromStart => {
                    "`RENAMES` may not reference a level `88` condition-name"
                }
            };
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(msg),
            ));
            None
        }
        Some(ResolvedSymbol::Constant(_)) => {
            let lbl = ctx.interner.resolve_original(base).unwrap_or("const");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("a constant may not be used in `RENAMES` (`{lbl}`)"),
            ));
            None
        }
        _ => None,
    }
}

/// Resolves and validates a level-`66 RENAMES` entry.
///
/// # Arguments
///
/// * `entry` - AST `66` entry.
/// * `root_01` - Enclosing `01` record `DataItemId`.
/// * `renames_anchor` - Preceding `01` or `77` anchor `DataItemId`.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn handle_renames_66(
    entry: &DataEntry,
    root_01: Option<DataItemId>,
    renames_anchor: Option<DataItemId>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some((sym, ren)) = validate_renames_header(entry, ctx.sink) else {
        return;
    };
    let Some((from_id, from_item)) = resolve_renames_endpoint(
        &ren.from,
        renames_anchor,
        RenamesEndpointRole::FromStart,
        ren.span,
        &out.items,
        ctx,
    ) else {
        return;
    };
    check_renames_target_level(from_item.level, ren.span, ctx);
    let from_anchor = root_anchor_of_item(from_id, &out.items);
    if Some(from_anchor) != renames_anchor {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES` item must immediately follow its associated record"),
        ));
    }
    if !from_item.dimensions.is_empty() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("cannot use `RENAMES` on or subordinate to an `OCCURS` table"),
        ));
    }

    let start_off = from_item.byte_offset.as_u32();
    let (end_off, end_id) = resolve_renames_thru_end(
        ren,
        from_id,
        from_anchor,
        start_off,
        start_off.saturating_add(from_item.total_byte_size),
        &out.items,
        ctx,
    );
    validate_renames_spanned_items(
        from_id,
        end_id,
        ren.span,
        &out.items,
        &out.pending_occurs,
        ctx.sink,
    );

    let span_len = end_off.saturating_sub(start_off).max(1);
    let renames_ty = if ren.thru.is_none()
        && from_item.dimensions.is_empty()
        && !matches!(from_item.ty, HirType::Group { .. })
    {
        from_item.ty
    } else {
        HirType::Group {
            static_byte_len: span_len,
            odo_presence: DynamicOdoPresence::StaticSize,
        }
    };
    let eff_parent = root_01.or(renames_anchor);
    let item_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
    out.items.push(HirDataItem {
        id: item_id,
        scope: ctx.scope,
        name: Some(sym),
        level: LevelNumber::Renames66,
        parent: eff_parent,
        children: Vec::new(),
        section: ctx.section,
        ty: renames_ty,
        byte_offset: ByteOffset::new(start_off),
        total_byte_size: span_len,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: entry.span,
    });
    if entry.flags.residency == ResidencyKind::ConstantSection
        || eff_parent.is_some_and(|pid| out.constant_section_items.contains(&pid))
        || out.constant_section_items.contains(&from_id)
    {
        out.constant_section_items.insert(item_id);
    }
    register_renames_symbol(sym, item_id, eff_parent, entry.span, out, ctx);
}

/// Registers a solved level-`66 RENAMES` symbol in `ctx.symtab`, emitting `-Wredefinition` on duplicate sibling names.
///
/// # Arguments
///
/// * `sym` - `RENAMES` item [`SymbolId`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `eff_parent` - Enclosing `01` or `77` anchor [`DataItemId`].
/// * `span` - Entry span.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn register_renames_symbol(
    sym: SymbolId,
    item_id: DataItemId,
    eff_parent: Option<DataItemId>,
    span: SourceSpan,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let qualifiers: Vec<SymbolId> = eff_parent
        .and_then(|rid| out.items.get(rid.as_u32() as usize))
        .and_then(|r| r.name)
        .into_iter()
        .collect();
    if out.items.iter().any(|it| {
        it.id != item_id
            && it.parent == eff_parent
            && same_logical_section(it.section, ctx.section)
            && it.name == Some(sym)
    }) {
        let lbl = ctx.interner.resolve_original(sym).unwrap_or("renames");
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            WarningGroup::Redefinition,
            Some(span),
            format!("redefinition of `{lbl}`"),
        ));
    }
    ctx.symtab.insert_symbol(
        ctx.scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(item_id),
            qualifiers,
            visibility: ctx.inherited_global,
        },
    );
}

/// Checks `renames-uncommon-levels` dialect disposition for `01`, `66`, and `77` `RENAMES` targets.
///
/// # Arguments
///
/// * `level` - Target item [`LevelNumber`].
/// * `span` - `RENAMES` clause span.
/// * `ctx` - Layout context.
pub(super) fn check_renames_target_level(
    level: LevelNumber,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if level == LevelNumber::Condition88 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("`RENAMES` may not reference a level `88` condition-name"),
        ));
        return;
    }
    if !matches!(
        level,
        LevelNumber::Hierarchy(1) | LevelNumber::Independent77 | LevelNumber::Renames66
    ) {
        return;
    }
    let default_disp = match ctx.dialect.base_dialect {
        Dialect::Cobol60
        | Dialect::Cobol61
        | Dialect::Cobol61Extended
        | Dialect::Cobol65
        | Dialect::Cobol68
        | Dialect::Cobol74
        | Dialect::Cobol85
        | Dialect::Cobol2002
        | Dialect::Cobol2014
        | Dialect::Cobol2023 => coblang_diag::FeatureDisposition::Unconformable,
        Dialect::Gnu
        | Dialect::Default
        | Dialect::MicroFocus
        | Dialect::Ibm
        | Dialect::Bs2000
        | Dialect::Acu
        | Dialect::XOpen => coblang_diag::FeatureDisposition::Ok,
    };
    let disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::RenamesUncommonLevels)
        .copied()
        .unwrap_or(default_disp);
    match disp {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("invalid target level (`01`, `66`, or `77`) for `66 RENAMES`"),
            ));
        }
        coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from("`RENAMES` of `01`, `66`, or `77` level item used"),
            ));
        }
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Walks parent pointers to return the outermost enclosing `01`/`77` [`DataItemId`] of `id`.
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `items` - Solved items slice.
#[must_use]
pub(super) fn root_anchor_of_item(id: DataItemId, items: &[HirDataItem]) -> DataItemId {
    let mut cur = id;
    while let Some(p) = items.get(cur.as_u32() as usize).and_then(|it| it.parent) {
        cur = p;
    }
    cur
}

/// Returns `true` when `candidate` is strictly subordinate to `ancestor` in `items`.
///
/// # Arguments
///
/// * `candidate` - Potential descendant [`DataItemId`].
/// * `ancestor` - Potential ancestor [`DataItemId`].
/// * `items` - Solved items slice.
#[must_use]
pub(super) fn is_strict_descendant_of(
    candidate: DataItemId,
    ancestor: DataItemId,
    items: &[HirDataItem],
) -> bool {
    let mut cur = items
        .get(candidate.as_u32() as usize)
        .and_then(|it| it.parent);
    while let Some(pid) = cur {
        if pid == ancestor {
            return true;
        }
        cur = items.get(pid.as_u32() as usize).and_then(|it| it.parent);
    }
    false
}

/// Validates that no item within `[from_id ..= end_id]` (plus descendants of `end_id`) is a pointer/object-ref or ODO table.
///
/// # Arguments
///
/// * `from_id` - `RENAMES` start [`DataItemId`].
/// * `end_id` - `RENAMES` end [`DataItemId`].
/// * `span` - `RENAMES` clause span.
/// * `items` - Solved items slice.
/// * `pending_occurs` - Deferred `OCCURS` clauses awaiting `resolve_odo_targets`.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_renames_spanned_items(
    from_id: DataItemId,
    end_id: DataItemId,
    span: SourceSpan,
    items: &[HirDataItem],
    pending_occurs: &[(DataItemId, usize, OccursClause)],
    sink: &mut DiagnosticSink,
) {
    let lo = from_id.as_u32() as usize;
    let mut hi = end_id.as_u32() as usize;
    while let Some(next_id) = items
        .get(hi + 1)
        .map(|it| it.id)
        .filter(|&cid| is_strict_descendant_of(cid, end_id, items))
    {
        hi = next_id.as_u32() as usize;
    }
    let mut reported_ptr = false;
    let mut reported_odo = false;
    for it in items.get(lo..=hi).into_iter().flatten() {
        if !reported_ptr
            && matches!(
                it.ty,
                HirType::Pointer | HirType::ProgramPointer | HirType::ObjectRef { .. }
            )
        {
            reported_ptr = true;
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("`RENAMES` range may not contain a `POINTER` or `OBJECT REFERENCE`"),
            ));
        }
        let has_odo = pending_occurs
            .iter()
            .any(|(tid, _, occ)| *tid == it.id && occ.depending_on.is_some());
        if !reported_odo && has_odo {
            reported_odo = true;
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("`RENAMES` range may not contain an `OCCURS DEPENDING` table"),
            ));
        }
    }
}

/// Computes the exclusive end byte offset and end item of `66 RENAMES from [THRU thru]`.
///
/// # Arguments
///
/// * `ren` - `RENAMES` AST range.
/// * `from_id` - Start item [`DataItemId`].
/// * `from_anchor` - Root `01`/`77` anchor of `from_id`.
/// * `start_off` - Start byte offset.
/// * `default_end` - End byte offset when `THRU` is omitted.
/// * `items` - Solved items slice.
/// * `ctx` - Layout context.
pub(super) fn resolve_renames_thru_end(
    ren: &coblang_syntax::ast::RenamesRange,
    from_id: DataItemId,
    from_anchor: DataItemId,
    start_off: u32,
    default_end: u32,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) -> (u32, DataItemId) {
    let Some(thru_path) = &ren.thru else {
        return (default_end, from_id);
    };
    let Some((thru_id, thru_item)) = resolve_renames_endpoint(
        thru_path,
        Some(from_anchor),
        RenamesEndpointRole::ThruEnd,
        ren.span,
        items,
        ctx,
    ) else {
        return (default_end, from_id);
    };
    check_renames_target_level(thru_item.level, ren.span, ctx);
    let thru_anchor = root_anchor_of_item(thru_id, items);
    if thru_anchor != from_anchor {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES` start and `THRU` items must belong to the same record"),
        ));
        return (default_end, from_id);
    }
    if !thru_item.dimensions.is_empty() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES THRU` item cannot have or be subordinate to `OCCURS`"),
        ));
    }
    if thru_id == from_id || is_strict_descendant_of(thru_id, from_id, items) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`THRU` item may not be identical or subordinate to start item"),
        ));
        (default_end, from_id)
    } else if thru_id.as_u32() < from_id.as_u32() || (thru_item.byte_offset.as_u32() < start_off) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES ... THRU` end item must follow start item"),
        ));
        (default_end, from_id)
    } else {
        (
            thru_item
                .byte_offset
                .as_u32()
                .saturating_add(thru_item.total_byte_size),
            thru_id,
        )
    }
}

/// Validates `ANY LENGTH` (and `ANY NUMERIC`) elementary `PICTURE` category and unit-length constraints (`syn_misc/0111`).
///
/// # Arguments
///
/// * `entry` - AST data entry carrying a non-fixed `length_mode`.
/// * `ty` - Solved [`HirType`].
/// * `item_name` - Optional item [`SymbolId`].
/// * `ctx` - Layout context.
pub(super) fn validate_any_length_picture(
    entry: &DataEntry,
    ty: &HirType,
    item_name: Option<SymbolId>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if entry.flags.length_mode != coblang_syntax::ast::LengthVariability::AnyLength {
        return;
    }
    let lbl = item_name
        .and_then(|s| ctx.interner.resolve_original(s).ok())
        .unwrap_or("FILLER")
        .to_owned();
    match ty {
        HirType::Alphanumeric { byte_len: 1, .. }
        | HirType::Utf8 { byte_len: 1 }
        | HirType::Utf8Chars { max_chars: 1, .. }
        | HirType::National { char_len: 1, .. }
        | HirType::Bit { bit_len: 1 } => {}
        HirType::Alphanumeric { .. }
        | HirType::Utf8 { .. }
        | HirType::Utf8Chars { .. }
        | HirType::National { .. }
        | HirType::Bit { .. } => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(entry.span),
                format!("'{lbl}' ANY LENGTH has invalid definition"),
            ));
        }
        _ => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(entry.span),
                format!("'{lbl}' ANY LENGTH must be PIC X, PIC U, PIC N or PIC 1"),
            ));
        }
    }
}

/// Validates an `ANY NUMERIC` elementary item (`PIC 9` of length 1, `syn_misc/0111`).
///
/// # Arguments
///
/// * `span` - Entry source span.
/// * `ty` - Solved [`HirType`].
/// * `item_name` - Optional item [`SymbolId`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_any_numeric_picture(
    span: SourceSpan,
    ty: &HirType,
    item_name: Option<SymbolId>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let is_ok = matches!(
        ty,
        HirType::ZonedDecimal {
            digits,
            scale,
            ..
        } if digits.get() == 1 && scale.get() == 0
    );
    if !is_ok {
        let lbl = item_name
            .and_then(|s| interner.resolve_original(s).ok())
            .unwrap_or("FILLER");
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            format!("'{lbl}' ANY NUMERIC must be PIC 9"),
        ));
    }
}

/// Returns `true` if `section` permits `78 VALUE NEXT` or `78 VALUE START OF` (`FILE`, `LINKAGE`, or `EXTERNAL`).
///
/// # Arguments
///
/// * `section` - Resolved [`HirStorageSection`] of the target item.
pub(super) const fn is_valid_next_or_start_section(section: HirStorageSection) -> bool {
    matches!(
        section,
        HirStorageSection::FileSection(_)
            | HirStorageSection::Linkage
            | HirStorageSection::ExternalWorkingStorage { .. }
    )
}

/// Returns `true` if `child_id` is strictly nested inside `ancestor_id` in `items`.
///
/// # Arguments
///
/// * `child_id` - Candidate descendant [`DataItemId`].
/// * `ancestor_id` - Candidate ancestor [`DataItemId`].
/// * `items` - Partial or complete [`HirDataItem`] table.
pub(super) fn is_layout_descendant(
    child_id: DataItemId,
    ancestor_id: DataItemId,
    items: &[HirDataItem],
) -> bool {
    let mut cur_opt = items
        .get(child_id.as_u32() as usize)
        .and_then(|it| it.parent);
    while let Some(cur) = cur_opt {
        if cur == ancestor_id {
            return true;
        }
        cur_opt = items.get(cur.as_u32() as usize).and_then(|it| it.parent);
    }
    false
}

/// Computes `(static_byte_len, is_variable_len)` for `target_id` even if `target_id` is still open on `stack`.
///
/// # Arguments
///
/// * `target_id` - Target [`DataItemId`].
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ptr_width` - Active target [`coblang_common::PointerByteWidth`].
pub(super) fn inspect_const_length_target(
    target_id: DataItemId,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ptr_width: coblang_common::PointerByteWidth,
) -> (u32, bool) {
    let has_pending_odo = out.pending_occurs.iter().any(|(oid, _, occ)| {
        occ.depending_on.is_some()
            && (*oid == target_id || is_layout_descendant(*oid, target_id, &out.items))
    });
    let closed_var = out.dynamic_length_items.contains(&target_id)
        || out
            .items
            .get(target_id.as_u32() as usize)
            .is_some_and(|it| {
                matches!(
                    it.ty,
                    HirType::Group {
                        odo_presence: DynamicOdoPresence::HasDynamicOdo,
                        ..
                    }
                )
            });
    let is_var = has_pending_odo || closed_var;
    let byte_len = stack
        .iter()
        .position(|f| f.item_id == target_id)
        .map_or_else(
            || {
                out.items
                    .get(target_id.as_u32() as usize)
                    .map_or(1, |it| it.ty.static_byte_size_for_target(ptr_width).max(1))
            },
            |base_idx| {
                let open_slice = stack.get(base_idx..).unwrap_or(&[]);
                let mut end_off = open_slice.last().map_or(0, |f| f.cursor_offset);
                for frame in open_slice.iter().rev() {
                    let occ_cnt = out
                        .pending_occurs
                        .iter()
                        .find(|(oid, _, _)| *oid == frame.item_id)
                        .map_or(1, |(_, _, occ)| match occ.max {
                            OccursUpperBound::Bounded(m) => m.max(1),
                            OccursUpperBound::Unbounded => 1,
                        });
                    let elem_sz = end_off
                        .max(frame.cursor_offset)
                        .saturating_sub(frame.start_offset);
                    end_off = frame
                        .start_offset
                        .saturating_add(elem_sz.saturating_mul(occ_cnt));
                }
                let base_start = open_slice.first().map_or(0, |f| f.start_offset);
                end_off.saturating_sub(base_start).max(1)
            },
        );
    (byte_len, is_var)
}

/// Converts an unsigned integer byte offset into an unsigned [`HirConstValue::Decimal`].
///
/// # Arguments
///
/// * `val` - Unsigned byte offset.
/// * `interner` - Symbol interner.
pub(super) fn u32_to_hir_decimal(val: u32, interner: &mut SymbolInterner) -> Option<HirConstValue> {
    let sym = interner.intern(&val.to_string()).ok()?;
    Some(HirConstValue::Decimal {
        text: sym,
        scale: ScaleFactor::ZERO,
        sign: HirDecimalSign::UnsignedOrEmbedded,
    })
}

/// Evaluates `78 <name> VALUE NEXT` (`syn_misc/0101`, `run_misc/0178`).
///
/// # Arguments
///
/// * `const_orig` - Original-case constant name.
/// * `span` - Entry span.
/// * `last_data_item` - Immediately preceding concrete data item in the active section, if any.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn eval_const_next_offset(
    const_orig: &str,
    span: SourceSpan,
    last_data_item: Option<DataItemId>,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<u32> {
    let Some(prev_id) = last_data_item else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("VALUE of '{const_orig}': NEXT target is invalid"),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("no previous data-item found"),
        ));
        return None;
    };
    out.items.get(prev_id.as_u32() as usize).and_then(|prev| {
        if !is_valid_next_or_start_section(prev.section) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("VALUE of '{const_orig}': NEXT target is invalid"),
            ));
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(
                    "target must be in FILE SECTION or LINKAGE SECTION or have the EXTERNAL clause",
                ),
            ));
            return None;
        }
        Some(
            prev.byte_offset.as_u32().saturating_add(
                prev.ty
                    .static_byte_size_for_target(ctx.dialect.pointer_width),
            ),
        )
    })
}

/// Evaluates `78 <name> VALUE START OF <target>` (`syn_misc/0101`, `run_misc/0178`).
///
/// # Arguments
///
/// * `const_orig` - Original-case constant name.
/// * `target_sym` - Target field [`SymbolId`].
/// * `span` - Entry span.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn eval_const_start_of(
    const_orig: &str,
    target_sym: SymbolId,
    span: SourceSpan,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<u32> {
    let target_orig = ctx
        .interner
        .resolve_original(target_sym)
        .unwrap_or("target")
        .to_owned();
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, target_sym, &[], span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    out.items.get(tid.as_u32() as usize).and_then(|item| {
        if !is_valid_next_or_start_section(item.section) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("VALUE of '{const_orig}': START OF target '{target_orig}' is invalid"),
            ));
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(
                    "target must be in FILE SECTION or LINKAGE SECTION or have the EXTERNAL clause",
                ),
            ));
            return None;
        }
        Some(item.byte_offset.as_u32())
    })
}

/// Evaluates `LENGTH OF <target>` inside a `78` or `01 CONSTANT` expression (`syn_misc/0123`, `run_misc/0178`).
///
/// # Arguments
///
/// * `const_orig` - Original-case constant name.
/// * `target_sym` - Target data item [`SymbolId`].
/// * `span` - Entry span.
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn eval_const_length_of(
    const_orig: &str,
    target_sym: SymbolId,
    span: SourceSpan,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<i128> {
    let target_orig = ctx
        .interner
        .resolve_original(target_sym)
        .unwrap_or("target")
        .to_owned();
    let disallow_len = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::LengthInDataDivision)
        .map_or(
            ctx.dialect.base_dialect == Dialect::Ibm
                && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict,
            |d| {
                matches!(
                    d,
                    coblang_diag::FeatureDisposition::Error
                        | coblang_diag::FeatureDisposition::Unconformable
                )
            },
        );
    if disallow_len {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("LENGTH OF '{target_orig}' not allowed outside of Procedure Division"),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("constant item '{const_orig}' requires a VALUE clause"),
        ));
        return None;
    }
    if let Ok(target_canon) = ctx.interner.resolve_canonical(target_sym) {
        let builtin_len = match target_canon {
            "POINTER" | "PROGRAM-POINTER" | "FUNCTION-POINTER" => {
                Some(i128::from(ctx.dialect.pointer_width.as_u8()))
            }
            "BINARY-DOUBLE" | "FLOAT-LONG" => Some(8_i128),
            "SIGNED-LONG" | "UNSIGNED-LONG" | "BINARY-C-LONG" => {
                Some(i128::from(ctx.dialect.data_model.c_long_byte_width()))
            }
            "BINARY-LONG" | "SIGNED-INT" | "UNSIGNED-INT" | "FLOAT-SHORT" => Some(4_i128),
            "BINARY-SHORT" | "SIGNED-SHORT" | "UNSIGNED-SHORT" => Some(2_i128),
            "BINARY-CHAR" => Some(1_i128),
            _ => None,
        };
        if let Some(bl) = builtin_len {
            return Some(bl);
        }
    }
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, target_sym, &[], span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    let (byte_len, is_var) =
        inspect_const_length_target(tid, stack, out, ctx.dialect.pointer_width);
    if is_var {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("variable length item not allowed here"),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("constant item '{const_orig}' requires a VALUE clause"),
        ));
        return None;
    }
    Some(i128::from(byte_len))
}

/// Parses a numeric literal text (integer or decimal) into a truncated `i128` value.
///
/// # Arguments
///
/// * `txt` - Literal source text (e.g. `"12.35"`, `"-4"`, `"+12"`).
pub(super) fn parse_truncated_i128(txt: &str) -> Option<i128> {
    let trimmed = txt.trim();
    let int_part = trimmed.split(['.', ',']).next().unwrap_or(trimmed);
    if int_part.is_empty() || int_part == "+" || int_part == "-" {
        return Some(0);
    }
    int_part.parse::<i128>().ok()
}

/// Evaluates a tokenized constant expression using either left-to-right (`78`) or standard (`01 CONSTANT`) precedence.
///
/// # Arguments
///
/// * `tokens` - Token slice.
/// * `pos` - Current cursor index into `tokens`.
/// * `left_to_right` - `true` for `78 VALUE` left-to-right precedence, `false` for `01 CONSTANT` normal precedence.
pub(super) fn eval_const_int_expr(
    tokens: &[ConstExprTok],
    pos: &mut usize,
    left_to_right: bool,
) -> Option<i128> {
    if left_to_right {
        let mut acc = eval_const_int_primary(tokens, pos, left_to_right)?;
        while let Some(op) = tokens.get(*pos) {
            match op {
                ConstExprTok::Add => {
                    *pos += 1;
                    acc = acc.saturating_add(eval_const_int_primary(tokens, pos, left_to_right)?);
                }
                ConstExprTok::Sub => {
                    *pos += 1;
                    acc = acc.saturating_sub(eval_const_int_primary(tokens, pos, left_to_right)?);
                }
                ConstExprTok::Mul => {
                    *pos += 1;
                    acc = acc.saturating_mul(eval_const_int_primary(tokens, pos, left_to_right)?);
                }
                ConstExprTok::Div => {
                    *pos += 1;
                    let rhs = eval_const_int_primary(tokens, pos, left_to_right)?;
                    acc = acc.checked_div(rhs).unwrap_or(0);
                }
                _ => break,
            }
        }
        Some(acc)
    } else {
        let mut acc = eval_const_int_term(tokens, pos)?;
        while let Some(op) = tokens.get(*pos) {
            match op {
                ConstExprTok::Add => {
                    *pos += 1;
                    acc = acc.saturating_add(eval_const_int_term(tokens, pos)?);
                }
                ConstExprTok::Sub => {
                    *pos += 1;
                    acc = acc.saturating_sub(eval_const_int_term(tokens, pos)?);
                }
                _ => break,
            }
        }
        Some(acc)
    }
}

/// Evaluates `*` and `/` terms under standard `01 CONSTANT` operator precedence.
///
/// # Arguments
///
/// * `tokens` - Token slice.
/// * `pos` - Current cursor index into `tokens`.
pub(super) fn eval_const_int_term(tokens: &[ConstExprTok], pos: &mut usize) -> Option<i128> {
    let mut acc = eval_const_int_primary(tokens, pos, false)?;
    while let Some(op) = tokens.get(*pos) {
        match op {
            ConstExprTok::Mul => {
                *pos += 1;
                acc = acc.saturating_mul(eval_const_int_primary(tokens, pos, false)?);
            }
            ConstExprTok::Div => {
                *pos += 1;
                let rhs = eval_const_int_primary(tokens, pos, false)?;
                acc = acc.checked_div(rhs).unwrap_or(0);
            }
            _ => break,
        }
    }
    Some(acc)
}

/// Evaluates a primary integer constant atom, unary sign, or parenthesized subexpression.
///
/// # Arguments
///
/// * `tokens` - Token slice.
/// * `pos` - Current cursor index into `tokens`.
/// * `left_to_right` - Active precedence mode for parenthesized subexpressions.
pub(super) fn eval_const_int_primary(
    tokens: &[ConstExprTok],
    pos: &mut usize,
    left_to_right: bool,
) -> Option<i128> {
    match tokens.get(*pos)? {
        ConstExprTok::Int(v) => {
            *pos += 1;
            Some(*v)
        }
        ConstExprTok::Add => {
            *pos += 1;
            eval_const_int_primary(tokens, pos, left_to_right)
        }
        ConstExprTok::Sub => {
            *pos += 1;
            eval_const_int_primary(tokens, pos, left_to_right).map(i128::saturating_neg)
        }
        ConstExprTok::LParen => {
            *pos += 1;
            let inner = eval_const_int_expr(tokens, pos, left_to_right)?;
            if matches!(tokens.get(*pos), Some(ConstExprTok::RParen)) {
                *pos += 1;
            }
            Some(inner)
        }
        _ => None,
    }
}
