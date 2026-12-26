//! Cohesive `era_rules` submodule for `layout`.

use super::const_eval::emit_value_type_warning_or_error;
use super::occurs_odo::is_strict_descendant_of;
use super::{
    AncestorFrame, OdoObjectBinding, SectionLayoutCtx, SolvedDataLayout, SolvedVaryingSpec,
    SyncDialectRule,
};
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};
use coblang_common::{
    ByteOffset, DataItemId, Dialect, LevelNumber, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, OdoComplexity, RelaxedSyntaxMode,
    SymbolInterner, WarningGroup,
};
use coblang_hir::{
    BinaryEndianness, DataCategory, HirConstValue, HirDataItem, HirDecimalSign, HirFigurative,
    HirSortDirection, HirStorageSection, HirTableKey, HirType, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    DataDivision, DataEntry, FigurativeValue, GlobalVisibility, KeyOrder, OccursClause,
    OccursUpperBound, SyncAlignment, UsageKind, ValueAtom,
};
use std::collections::BTreeSet;

/// Validates a `VALUE` atom assigned to a [`DataCategory::National`] (`PIC N`) item.
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target national [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
pub(super) fn check_national_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_) => {
            emit_value_type_warning_or_error(span, String::from("national value is expected"), ctx);
        }
        ValueAtom::String { bytes, prefix } => {
            let cap_bytes = ty.static_byte_size() as usize;
            if matches!(
                prefix,
                coblang_syntax::StringPrefix::NationalN
                    | coblang_syntax::StringPrefix::NationalHexNX
            ) {
                if bytes.len() > cap_bytes {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0004Truncate,
                        WarningGroup::Obsolete,
                        Some(span),
                        format!(
                            "`VALUE` size ({}) exceeds national item size ({cap_bytes})",
                            bytes.len()
                        ),
                    ));
                }
            } else {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(span),
                    String::from("alphanumeric literal used for national item"),
                ));
            }
        }
        _ => {}
    }
}

/// Validates a `VALUE` atom assigned to a [`DataCategory::NumericEdited`] item (`syn_value/0011`).
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target numeric-edited [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
pub(super) fn check_numeric_edited_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::String { bytes, .. } => {
            let cap = ty.static_byte_size() as usize;
            if bytes.len() > cap {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(span),
                    format!(
                        "`VALUE` literal length ({}) exceeds item size ({cap})",
                        bytes.len()
                    ),
                ));
            }
        }
        ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_) => {
            if matches!(ctx.dialect.base_dialect, Dialect::Cobol85 | Dialect::Ibm) {
                if ctx.dialect.explicit_relax_syntax
                    == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
                {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::Obsolete,
                        Some(span),
                        String::from("numeric literal in `VALUE` of numeric-edited item"),
                    ));
                } else {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0009DialectUnconformable,
                        Some(span),
                        String::from(
                            "numeric literal in `VALUE` of numeric-edited item does not conform",
                        ),
                    ));
                }
            }
        }
        _ => {}
    }
}

/// Checks whether non-zero digits of a numeric `VALUE` fit inside `ty` (including `P` scaling).
///
/// # Arguments
///
/// * `all_digits` - Unscaled digit string.
/// * `lit_scale` - Literal scale factor.
/// * `ty` - Target [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
pub(super) fn check_numeric_value_fit(
    all_digits: &str,
    lit_scale: i16,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (cap_digits, cap_scale) = match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. } => (i16::from(digits.get()), scale.get()),
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            trunc,
            ..
        } => {
            let eff_digits = match trunc {
                TruncationPolicy::TruncateToPic => digits.get(),
                TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc => {
                    match *byte_width {
                        1 => 3,
                        2 => 5,
                        3 => 8,
                        4 => 10,
                        5..=7 => 18,
                        8 => 20,
                        _ => 38,
                    }
                }
            };
            (i16::from(eff_digits), scale.get())
        }
        _ => return,
    };

    let min_exp = -i32::from(cap_scale);
    let max_exp = i32::from(cap_digits) - 1 - i32::from(cap_scale);
    let total_len = i32::try_from(all_digits.len()).unwrap_or(0);
    let outside_window = all_digits.bytes().enumerate().any(|(idx, b)| {
        if b == b'0' || !b.is_ascii_digit() {
            return false;
        }
        let idx_i32 = i32::try_from(idx).unwrap_or(0);
        let exp = (total_len - 1 - idx_i32) - i32::from(lit_scale);
        exp < min_exp || exp > max_exp
    });

    if outside_window {
        emit_value_type_warning_or_error(
            span,
            String::from(
                "numeric `VALUE` literal exceeds `PICTURE` integer or fractional capacity",
            ),
            ctx,
        );
    }
}

/// Checks `low <= high` on `88` `VALUE low THRU high` ranges.
///
/// # Arguments
///
/// * `low` - Lower bound atom.
/// * `high` - Upper bound atom.
/// * `span` - Range span.
/// * `ctx` - Layout context.
pub(super) fn check_range_ordering(
    low: &ValueAtom,
    high: &ValueAtom,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match (low, high) {
        (ValueAtom::Integer(lo_s), ValueAtom::Integer(hi_s)) => {
            if let (Ok(l), Ok(h)) = (
                ctx.interner
                    .resolve_original(*lo_s)
                    .unwrap_or("0")
                    .parse::<i128>(),
                ctx.interner
                    .resolve_original(*hi_s)
                    .unwrap_or("0")
                    .parse::<i128>(),
            ) && l > h
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    format!("`THRU` range lower bound ({l}) exceeds upper bound ({h})"),
                ));
            }
        }
        (ValueAtom::String { bytes: lb, .. }, ValueAtom::String { bytes: hb, .. }) if lb > hb => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("`THRU` string range lower bound exceeds upper bound"),
            ));
        }
        _ => {}
    }
}

/// Validates a resolved `OCCURS DEPENDING ON` object item and propagates it across `out.items`.
///
/// # Arguments
///
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `binding` - Resolved `DEPENDING ON` coordinates.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_and_bind_odo_object(
    out: &mut SolvedDataLayout,
    binding: &OdoObjectBinding,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let OdoObjectBinding {
        table_id,
        dim_idx,
        odo_id,
        base,
        dep_sp,
    } = *binding;
    let allow_float_odo = matches!(
        dialect.base_dialect,
        Dialect::Gnu | Dialect::Default | Dialect::Acu | Dialect::MicroFocus
    ) || dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed;
    let is_int = out
        .items
        .get(odo_id.as_u32() as usize)
        .is_some_and(|odo_item| match &odo_item.ty {
            HirType::ZonedDecimal { scale, .. }
            | HirType::PackedDecimal { scale, .. }
            | HirType::BinaryInt { scale, .. } => scale.get() == 0,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. } => allow_float_odo,
            _ => false,
        });
    if !is_int {
        let lbl = interner.resolve_original(base).unwrap_or("ODO object");
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dep_sp),
            format!(
                "'{lbl}' is not numeric (`DEPENDING ON` object must be an elementary integer data item)"
            ),
        ));
    }
    let is_table_odo = out
        .items
        .get(odo_id.as_u32() as usize)
        .is_some_and(|odo_item| !odo_item.dimensions.is_empty());
    if is_table_odo && dialect.complex_odo == OdoComplexity::SimpleIsoOnly {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(dep_sp),
            String::from("`DEPENDING ON` object cannot itself be subscripted/table-bound"),
        ));
    }
    if dialect.odo_slide == coblang_diag::OdoSlidePolicy::SlideVariablyLocated
        && let Some(odo_sp) = variably_located_item_span(odo_id, &out.items)
    {
        let lbl = interner.resolve_original(base).unwrap_or("ODO object");
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(odo_sp),
            format!("`{lbl}` does not have a fixed location"),
        ));
    }
    propagate_depending_on(&mut out.items, table_id, dim_idx, odo_id);
}

/// Resolves deferred `OCCURS DEPENDING ON` objects, `VARYING` items, dynamic-length ancestors, and `KEY` lists.
///
/// # Arguments
///
/// * `_data` - Enclosing [`DataDivision`] AST node.
/// * `scope` - Active [`ScopeId`] for resolving `DEPENDING ON` and `VARYING` symbols.
/// * `out` - Mutable [`SolvedDataLayout`] receiving bound ODO/key/varying metadata.
/// * `dialect` - Active [`DialectConfig`].
/// * `symtab` - Mutable [`SymbolTable`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_odo_targets(
    _data: &DataDivision,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    dialect: &DialectConfig,
    symtab: &mut SymbolTable,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let pending = core::mem::take(&mut out.pending_occurs);
    for (table_id, dim_idx, occ) in pending {
        resolve_occurs_varying_specs(table_id, dim_idx, &occ, scope, out, symtab);
        if let Some(ref ds) = occ.meta.dynamic_spec {
            crate::cobol2014::bind_dynamic_capacity_table(
                (table_id, dim_idx),
                &occ,
                ds,
                scope,
                out,
                (symtab, interner),
                sink,
            );
        } else if occ.max == OccursUpperBound::Unbounded {
            let mut cur_opt = Some(table_id);
            while let Some(cid) = cur_opt {
                out.dynamic_length_items.insert(cid);
                cur_opt = out
                    .items
                    .get(cid.as_u32() as usize)
                    .and_then(|it| it.parent);
            }
        }
        let dep_sp = occ.meta.depending_on_span.unwrap_or(occ.span);
        if let Some(path) = &occ.depending_on
            && let Some((&base, quals)) = path.split_first()
        {
            match symtab.resolve_symbol(scope, base, quals, dep_sp, interner, sink) {
                Some(ResolvedSymbol::DataItem(odo_id)) => {
                    validate_and_bind_odo_object(
                        out,
                        &OdoObjectBinding {
                            table_id,
                            dim_idx,
                            odo_id,
                            base,
                            dep_sp,
                        },
                        dialect,
                        interner,
                        sink,
                    );
                }
                Some(ResolvedSymbol::Condition88(_)) => {
                    let orig = interner.resolve_original(base).unwrap_or("item");
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(dep_sp),
                        format!("condition-name not allowed here: '{orig}'"),
                    ));
                }
                _ => {}
            }
        }

        if !occ.keys.is_empty() {
            let resolved_keys = resolve_occurs_key_list(
                &out.items,
                table_id,
                &occ.keys,
                &occ.meta.key_spans,
                occ.span,
                interner,
                sink,
            );
            let _ignored = out
                .items
                .get_mut(table_id.as_u32() as usize)
                .and_then(|it| it.dimensions.get_mut(dim_idx))
                .map(|dim| dim.keys = resolved_keys);
        }
    }

    let pending_l = core::mem::take(&mut out.pending_pic_l);
    for (pic_id, path, dep_sp, ord) in pending_l {
        if let Some((&base, quals)) = path.split_first()
            && let Some(ResolvedSymbol::DataItem(odo_id)) =
                symtab.resolve_symbol(scope, base, quals, dep_sp, interner, sink)
        {
            let is_num = out
                .items
                .get(odo_id.as_u32() as usize)
                .is_some_and(|it| it.ty.category() == DataCategory::Numeric);
            if is_num {
                let _ignored = out.pic_l_depending.insert(pic_id, (odo_id, ord));
            } else {
                let orig = interner.resolve_original(base).unwrap_or("item");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dep_sp),
                    format!("'{orig}' is not numeric"),
                ));
            }
        }
    }
}

/// Resolves `OCCURS ... VARYING` clauses on `(table_id, dim_idx)` into `out.occurs_varying`, synthesizing
/// implicit 64-bit integer index items when an index symbol was not explicitly declared in `DATA DIVISION`.
///
/// # Arguments
///
/// * `table_id` - Owning `OCCURS` table [`DataItemId`].
/// * `dim_idx` - Dimension index on `table_id`.
/// * `occ` - Parsed [`OccursClause`].
/// * `scope` - Active [`ScopeId`].
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `symtab` - Mutable [`SymbolTable`].
pub(super) fn resolve_occurs_varying_specs(
    table_id: DataItemId,
    dim_idx: usize,
    occ: &OccursClause,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    symtab: &mut SymbolTable,
) {
    if occ.meta.varying_specs.is_empty() {
        return;
    }
    let mut solved = Vec::with_capacity(occ.meta.varying_specs.len());
    for vspec in &occ.meta.varying_specs {
        let index_item = if let Some(ResolvedSymbol::DataItem(existing_id)) =
            symtab.resolve_symbol_silent(scope, vspec.index_sym, &[])
        {
            existing_id
        } else {
            let new_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
            out.items.push(HirDataItem {
                id: new_id,
                scope,
                name: Some(vspec.index_sym),
                level: LevelNumber::Independent77,
                parent: None,
                children: Vec::new(),
                section: HirStorageSection::WorkingStorage,
                ty: HirType::BinaryInt {
                    byte_width: 8,
                    digits: coblang_common::DigitCount::try_new(18)
                        .unwrap_or(coblang_common::DigitCount::ONE),
                    scale: ScaleFactor::ZERO,
                    sign: Signedness::Signed,
                    endian: BinaryEndianness::Native,
                    trunc: TruncationPolicy::FullBinaryRange,
                },
                byte_offset: ByteOffset::ZERO,
                total_byte_size: 8,
                dimensions: Vec::new(),
                redefines: None,
                strong_typedef: None,
                initial_value: None,
                span: occ.span,
            });
            symtab.insert_symbol(
                scope,
                vspec.index_sym,
                SymbolCandidate {
                    target: ResolvedSymbol::DataItem(new_id),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
            new_id
        };
        solved.push(SolvedVaryingSpec {
            index_item,
            from: vspec.from.clone(),
            by: vspec.by.clone(),
        });
    }
    let _ignored = out.occurs_varying.insert((table_id, dim_idx), solved);
}

/// Stamps `depending_on = Some(odo_id)` onto `table_id` and all subordinate descendants at `dim_idx`.
///
/// # Arguments
///
/// * `items` - Program data items slice.
/// * `table_id` - Root table item handle.
/// * `dim_idx` - Dimension index on `table_id`.
/// * `odo_id` - Resolved `DEPENDING ON` object handle.
pub(super) fn propagate_depending_on(
    items: &mut [HirDataItem],
    table_id: DataItemId,
    dim_idx: usize,
    odo_id: DataItemId,
) {
    let mut work = vec![table_id];
    while let Some(cur_id) = work.pop() {
        let children = items
            .get_mut(cur_id.as_u32() as usize)
            .map_or_default(|item| {
                let _ignored = item
                    .dimensions
                    .get_mut(dim_idx)
                    .map(|d| d.depending_on = Some(odo_id));
                item.children.clone()
            });
        work.extend_from_slice(&children);
    }
}

/// Returns `Some(span)` when `item_id` follows an earlier `OCCURS DEPENDING ON` sibling inside the same `01` record.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] arena.
#[must_use]
pub(super) fn variably_located_item_span(
    item_id: DataItemId,
    items: &[HirDataItem],
) -> Option<SourceSpan> {
    items.get(item_id.as_u32() as usize).and_then(|item| {
        let mut root_id = item_id;
        let mut ancestors = BTreeSet::new();
        let mut cur = item.parent;
        while let Some(pid) = cur {
            let _ignored = ancestors.insert(pid);
            root_id = pid;
            cur = items.get(pid.as_u32() as usize).and_then(|it| it.parent);
        }
        if root_id == item_id {
            return None;
        }
        let start = (root_id.as_u32() as usize).saturating_add(1);
        let end = item_id.as_u32() as usize;
        for cand in items.get(start..end).unwrap_or(&[]) {
            if !ancestors.contains(&cand.id)
                && cand.redefines.is_none()
                && is_strict_descendant_of(cand.id, root_id, items)
                && cand.dimensions.iter().any(|d| d.depending_on.is_some())
            {
                return Some(item.span);
            }
        }
        None
    })
}

/// Resolves `OCCURS` `ASCENDING`/`DESCENDING KEY` symbol paths within `table_id`'s subtree.
///
/// # Arguments
///
/// * `items` - Program data items slice.
/// * `table_id` - Owning table item handle.
/// * `specs` - AST key specifications on `OCCURS`.
/// * `key_spans` - Per-spec key-path start spans.
/// * `fallback_span` - `OCCURS` clause span fallback.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink for unresolved table keys.
pub(super) fn resolve_occurs_key_list(
    items: &[HirDataItem],
    table_id: DataItemId,
    specs: &[coblang_syntax::ast::OccursKeySpec],
    key_spans: &[Vec<SourceSpan>],
    fallback_span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Vec<HirTableKey> {
    let mut subtree = Vec::new();
    let mut work = vec![table_id];
    while let Some(cid) = work.pop() {
        subtree.push(cid);
        let children = items
            .get(cid.as_u32() as usize)
            .map_or(&[][..], |it| it.children.as_slice());
        for &ch in children.iter().rev() {
            work.push(ch);
        }
    }
    let mut out_keys = Vec::new();
    for (spec_idx, spec) in specs.iter().enumerate() {
        let direction = match spec.order {
            KeyOrder::Ascending => HirSortDirection::Ascending,
            KeyOrder::Descending => HirSortDirection::Descending,
        };
        let sp_list = key_spans.get(spec_idx).map_or(&[][..], Vec::as_slice);
        for (path_idx, path) in spec.keys.iter().enumerate() {
            let key_sp = sp_list.get(path_idx).copied().unwrap_or(fallback_span);
            let Some((&leaf_sym, quals)) = path.split_first() else {
                continue;
            };
            if let Some(&matched_id) = subtree.iter().find(|&&id| {
                items
                    .get(id.as_u32() as usize)
                    .is_some_and(|it| it.name == Some(leaf_sym))
                    && item_matches_qualifiers(items, id, quals)
            }) {
                let table_dims = items
                    .get(table_id.as_u32() as usize)
                    .map_or(0, |it| it.dimensions.len());
                let key_dims = items
                    .get(matched_id.as_u32() as usize)
                    .map_or(0, |it| it.dimensions.len());
                if key_dims > table_dims {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(key_sp),
                        String::from("a subscripted data-item cannot be used here"),
                    ));
                } else {
                    out_keys.push(HirTableKey {
                        direction,
                        key_item: matched_id,
                    });
                }
            } else {
                let lbl = interner.resolve_original(leaf_sym).unwrap_or("key");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(key_sp),
                    format!("`OCCURS KEY` `{lbl}` is not defined within table entry"),
                ));
            }
        }
    }
    out_keys
}

/// Checks whether `quals` appear in order along `item_id`'s parent chain.
///
/// # Arguments
///
/// * `items` - Program data items slice.
/// * `item_id` - Candidate leaf [`DataItemId`].
/// * `quals` - Outer-ward `OF`/`IN` qualifier symbols.
#[must_use]
pub(super) fn item_matches_qualifiers(
    items: &[HirDataItem],
    item_id: DataItemId,
    quals: &[SymbolId],
) -> bool {
    let mut cur = items
        .get(item_id.as_u32() as usize)
        .and_then(|it| it.parent);
    for &q in quals {
        let mut found = false;
        while let Some(pid) = cur {
            let parent_opt = items.get(pid.as_u32() as usize);
            cur = parent_opt.and_then(|p| p.parent);
            if parent_opt.is_some_and(|p| p.name == Some(q)) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

/// Registers `INDEXED BY` index-names as implicit `HirType::Index` items in `out` and `ctx.symtab`.
///
/// # Arguments
///
/// * `names` - `INDEXED BY` symbol slice.
/// * `occ_span` - Span of the `OCCURS` clause.
/// * `idx_scope` - `(table_item_id, table_qualifiers, visibility)` tuple.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn register_indexed_by(
    names: &[SymbolId],
    occ_span: SourceSpan,
    idx_scope: (Option<DataItemId>, &[SymbolId], GlobalVisibility),
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Vec<DataItemId> {
    let (_table_parent, table_quals, visibility) = idx_scope;
    let mut ids = Vec::with_capacity(names.len());
    let mut seen_on_clause = BTreeSet::new();
    for &idx_sym in names {
        let id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
        ids.push(id);
        let dup_same_clause = !seen_on_clause.insert(idx_sym);
        let dup_unqualifiable = ctx
            .symtab
            .scope(ctx.scope)
            .and_then(|s| s.by_name.get(&idx_sym))
            .is_some_and(|list| list.iter().any(|c| c.qualifiers == table_quals));
        if dup_same_clause || dup_unqualifiable {
            let lbl = ctx.interner.resolve_original(idx_sym).unwrap_or("index");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(occ_span),
                format!("duplicate index-name `{lbl}`"),
            ));
        } else if ctx
            .symtab
            .scope(ctx.scope)
            .is_some_and(|s| s.by_name.contains_key(&idx_sym))
        {
            let lbl = ctx.interner.resolve_original(idx_sym).unwrap_or("index");
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(occ_span),
                format!("redefinition of `{lbl}`"),
            ));
        }
        let idx_default_num = ctx
            .dialect
            .default_byte
            .map_or(1_i64, |fb| i64::from(i32::from_ne_bytes([fb; 4])));
        let idx_sign = if idx_default_num < 0 {
            HirDecimalSign::Negative
        } else {
            HirDecimalSign::UnsignedOrEmbedded
        };
        let init_val = ctx
            .interner
            .intern(&idx_default_num.unsigned_abs().to_string())
            .ok()
            .map(|text| HirConstValue::Decimal {
                text,
                scale: ScaleFactor::ZERO,
                sign: idx_sign,
            });
        let idx_sec = if ctx.section == HirStorageSection::LocalStorage {
            HirStorageSection::LocalStorage
        } else {
            HirStorageSection::WorkingStorage
        };
        out.items.push(HirDataItem {
            id,
            scope: ctx.scope,
            name: Some(idx_sym),
            level: LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: idx_sec,
            ty: HirType::Index,
            byte_offset: ByteOffset::ZERO,
            total_byte_size: ctx.dialect.pointer_width.as_u32(),
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: init_val,
            span: occ_span,
        });
        ctx.symtab.insert_symbol(
            ctx.scope,
            idx_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(id),
                qualifiers: table_quals.to_vec(),
                visibility,
            },
        );
    }
    ids
}

/// Builds the ancestor qualifier chain (`[immediate_parent, ..., root_01, optional_fd]`) from `stack`.
///
/// # Arguments
///
/// * `stack` - Ancestor group stack.
/// * `file_qual` - Optional enclosing `FD` file name symbol.
#[must_use]
pub(super) fn build_qualifiers(
    stack: &[AncestorFrame],
    file_qual: Option<SymbolId>,
) -> Vec<SymbolId> {
    let mut quals: Vec<SymbolId> = stack.iter().rev().filter_map(|f| f.name).collect();
    if let Some(fq) = file_qual {
        quals.push(fq);
    }
    quals
}

/// Converts a [`ValueAtom`] into [`HirConstValue`].
///
/// # Arguments
///
/// * `atom` - AST value atom.
/// * `scope` - Lookup scope for constant identifiers.
/// * `symtab` - Symbol table.
#[must_use]
pub fn atom_to_hir_const(
    atom: &ValueAtom,
    scope: ScopeId,
    symtab: &SymbolTable,
) -> Option<HirConstValue> {
    match atom {
        ValueAtom::String { bytes, .. } => Some(HirConstValue::Bytes(bytes.clone())),
        ValueAtom::Integer(sym) => Some(HirConstValue::Decimal {
            text: *sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        }),
        ValueAtom::Decimal {
            digits,
            scale,
            sign,
        } => {
            let hsign = match sign {
                coblang_syntax::LiteralSign::Unsigned => HirDecimalSign::UnsignedOrEmbedded,
                coblang_syntax::LiteralSign::Positive => HirDecimalSign::Positive,
                coblang_syntax::LiteralSign::Negative => HirDecimalSign::Negative,
            };
            Some(HirConstValue::Decimal {
                text: *digits,
                scale: *scale,
                sign: hsign,
            })
        }
        ValueAtom::Float(sym) => Some(HirConstValue::Float(*sym)),
        ValueAtom::Figurative(fig) => {
            let hf = match fig {
                FigurativeValue::Zero => HirFigurative::Zero,
                FigurativeValue::Space => HirFigurative::Space,
                FigurativeValue::HighValue => HirFigurative::HighValue,
                FigurativeValue::LowValue => HirFigurative::LowValue,
                FigurativeValue::Quote => HirFigurative::Quote,
                FigurativeValue::Null => HirFigurative::Null,
                FigurativeValue::All(b) => HirFigurative::All(b.clone()),
            };
            Some(HirConstValue::Figurative(hf))
        }
        ValueAtom::Identifier(sym) => match symtab.resolve_symbol_silent(scope, *sym, &[]) {
            Some(ResolvedSymbol::Constant(c)) => Some(c),
            _ => None,
        },
    }
}

/// Returns `true` if the next non-`88` entry in `entries[idx + 1..]` has hierarchy level `> lvl`.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Current entry index.
/// * `lvl` - Current numeric level.
#[must_use]
pub(super) fn has_subordinate_hierarchy_child(entries: &[DataEntry], idx: usize, lvl: u8) -> bool {
    let parent_from_typedef = entries.get(idx).is_some_and(|e| {
        e.clause_counts.typedef_origin
            != coblang_syntax::ast::data_div::TypedefExpansionOrigin::SourceEntry
    });
    let mut scan = idx + 1;
    while let Some(next) = entries.get(scan) {
        if parent_from_typedef
            && next.clause_counts.typedef_origin
                != coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        {
            return false;
        }
        match next.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => scan += 1,
            LevelNumber::Hierarchy(next_lvl) => return next_lvl > lvl,
            _ => return false,
        }
    }
    false
}

/// Returns `true` if `entries[idx]` (`77`) is illegally followed by a `02`..`49` subordinate entry.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Current `77` entry index.
#[must_use]
pub(super) fn next_non_88_is_subordinate(entries: &[DataEntry], idx: usize) -> bool {
    let mut scan = idx + 1;
    while let Some(next) = entries.get(scan) {
        match next.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => scan += 1,
            LevelNumber::Hierarchy(lvl) => return lvl > 1,
            LevelNumber::Renames66 | LevelNumber::Independent77 => return false,
        }
    }
    false
}

/// Rounds `offset` up to the next multiple of `align` (`align <= 1` returns `offset` unchanged).
///
/// # Arguments
///
/// * `offset` - Unaligned byte offset.
/// * `align` - Byte alignment boundary.
#[must_use]
pub(super) const fn align_offset_up(offset: u32, align: u32) -> u32 {
    if align <= 1 {
        offset
    } else {
        let rem = offset % align;
        if rem == 0 {
            offset
        } else {
            offset.saturating_add(align - rem)
        }
    }
}

/// Applies dialect-exact `SYNCHRONIZED` alignment padding to `offset` via [`SyncDialectRule`].
///
/// # Arguments
///
/// * `offset` - Unaligned byte offset.
/// * `sync` - Effective `SYNCHRONIZED` mode.
/// * `usage` - Effective `USAGE` kind on the item, if any.
/// * `ty` - Target [`HirType`].
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub(super) fn apply_sync_alignment(
    offset: u32,
    sync: SyncAlignment,
    usage: Option<&UsageKind>,
    ty: &HirType,
    dialect: &DialectConfig,
) -> u32 {
    let rule = SyncDialectRule::from_dialect_config(dialect);
    let align = rule.alignment_for_item_with_ptr_width(sync, usage, ty, dialect.pointer_width);
    align_offset_up(offset, align)
}

/// Returns `true` when `ty` is an unsigned numeric representation.
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
#[must_use]
pub(super) const fn is_unsigned_numeric(ty: &HirType) -> bool {
    match ty {
        HirType::ZonedDecimal { sign, .. } => {
            matches!(sign, coblang_hir::NumericSignSpec::Unsigned)
        }
        HirType::PackedDecimal { sign, .. } | HirType::BinaryInt { sign, .. } => {
            matches!(sign, Signedness::Unsigned)
        }
        _ => false,
    }
}

/// Replaces `(...)` repetition factors containing level-`78` integer constants with decimal counts.
///
/// # Arguments
///
/// * `raw` - Raw `PICTURE` string.
/// * `span` - `PICTURE` clause source span.
/// * `ctx` - Active section layout context.
#[must_use]
pub(super) fn substitute_picture_const_repetitions(
    raw: &str,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) -> String {
    if !raw.contains('(') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find('(') {
        out.push_str(rest.get(..=open).unwrap_or(""));
        let after_open = rest.get(open + 1..).unwrap_or("");
        let Some(close) = after_open.find(')') else {
            out.push_str(after_open);
            return out;
        };
        let inner = after_open.get(..close).unwrap_or("").trim();
        if !inner.is_empty() && !inner.bytes().all(|b| b.is_ascii_digit()) {
            if let Some(val) = eval_pic_const_expr(inner, ctx) {
                if val > 0 {
                    out.push_str(&val.to_string());
                } else {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        format!("'{inner}' is not an unsigned positive integer"),
                    ));
                    out.push('1');
                }
            } else if ctx
                .interner
                .lookup(inner)
                .and_then(|sym| ctx.symtab.resolve_symbol_silent(ctx.scope, sym, &[]))
                .is_some_and(|r| matches!(r, ResolvedSymbol::Constant(_)))
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    format!("'{inner}' is not an unsigned positive integer"),
                ));
                out.push('1');
            } else {
                out.push_str(after_open.get(..close).unwrap_or(""));
            }
        } else {
            out.push_str(after_open.get(..close).unwrap_or(""));
        }
        out.push(')');
        rest = after_open.get(close + 1..).unwrap_or("");
    }
    out.push_str(rest);
    out
}

/// Evaluates an additive/multiplicative integer expression over literals and level-`78` constants inside `PIC (...)`.
///
/// # Arguments
///
/// * `expr` - Trimmed expression inside `(...)`.
/// * `ctx` - Active section layout context.
#[must_use]
pub(super) fn eval_pic_const_expr(expr: &str, ctx: &SectionLayoutCtx<'_>) -> Option<i128> {
    let s = expr.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((lhs, rhs)) = s.rsplit_once('+')
        && !lhs.trim().is_empty()
    {
        return eval_pic_const_expr(lhs, ctx)?.checked_add(eval_pic_const_expr(rhs, ctx)?);
    }
    if let Some((lhs, rhs)) = s.rsplit_once('*') {
        return eval_pic_const_expr(lhs, ctx)?.checked_mul(eval_pic_const_expr(rhs, ctx)?);
    }
    if let Ok(v) = s.parse::<i128>() {
        return Some(v);
    }
    let sym = ctx.interner.lookup(s)?;
    let ResolvedSymbol::Constant(cval) = ctx.symtab.resolve_symbol_silent(ctx.scope, sym, &[])?
    else {
        return None;
    };
    let HirConstValue::Decimal { text, scale, sign } = cval else {
        return Some(0);
    };
    if scale.get() != 0 {
        return Some(0);
    }
    let orig = ctx.interner.resolve_original(text).unwrap_or("").trim();
    let is_neg = sign == HirDecimalSign::Negative || orig.starts_with('-');
    let mag = orig.trim_start_matches(['+', '-']).parse::<i128>().ok()?;
    Some(if is_neg { -mag } else { mag })
}
