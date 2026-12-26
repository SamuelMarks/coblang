//! Cohesive `lower_sort_merge` submodule for `m14_fileio`.

use super::declarative_routing::{is_integer_numeric_type, record_relative_offset};
use super::indexed_keys::end_token_span;
use super::lower_io_verbs::{find_connector, resolve_path_item};
use super::{FileResolveEnv, resolve_decl_set_for_file};
use crate::lower_hir::{
    UnitLowerCtx, lower_expr_with_cat, lower_move_stmt, lower_stmt_slice, resolve_place,
    simple_place_for_item,
};
use crate::m8_flow::{const_int_expr, resolve_perform_proc_bounds};
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{
    DataItemId, Dialect, FileConnectorId, LevelNumber, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, ExplicitSyntaxRelaxation,
    FeatureDisposition, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, DynamicOdoPresence, HirAdvancingSide, HirConnectorKind, HirDataItem, HirExpr,
    HirFileConnector, HirPlace, HirSortDirection, HirSortInput, HirSortKeyDesc, HirSortOutput,
    HirSortTransferFile, HirStmt, HirStorageSection, HirType, HirWriteAdvancing,
};
use coblang_syntax::ast::{
    BoundSide, CorrespondingMode, DataRef, DataRefModifier, Expr, FileControlEntry, KeyOrder,
    QualifiedName, Stmt, ValueAtom, WriteTargetMode,
};

/// Checks if `kref` names a synthetic split-key alias (`0` for primary, `1..` for alternate).
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `kref` - Candidate `KEY IS` data reference.
/// * `ctx` - Unit lowering context.
pub(super) fn match_split_key_alias(
    fc_id: FileConnectorId,
    kref: &DataRef,
    ctx: &UnitLowerCtx<'_>,
) -> Option<u16> {
    if !kref.subscripts.is_empty() || kref.refmod.is_some() {
        return None;
    }
    find_connector(ctx.files, fc_id).and_then(|fc| {
        if fc.primary_split_name == Some(kref.name.base) {
            return Some(0);
        }
        for (idx, ak) in fc.alternate_keys.iter().enumerate() {
            if ak.split_name == Some(kref.name.base) {
                return u16::try_from(idx.saturating_add(1)).ok();
            }
        }
        None
    })
}

/// Matches a key [`HirPlace`] to primary key (`0`) or 1-based alternate key (`1..=k`) by item ID or byte offset.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `kplace` - Resolved key [`HirPlace`].
/// * `ctx` - Unit lowering context.
pub(super) fn match_indexed_key_slot(
    fc_id: FileConnectorId,
    kplace: &HirPlace,
    ctx: &UnitLowerCtx<'_>,
) -> u16 {
    match_indexed_key_slot_in_slices(fc_id, kplace.item, ctx.files, &ctx.layout.items)
}

/// Matches `kplace_item` to primary key (`0`) or 1-based alternate key (`1..=k`) across explicit connector/item slices.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `kplace_item` - Candidate key [`DataItemId`].
/// * `files` - Unit [`HirFileConnector`] slice.
/// * `items` - Unit [`HirDataItem`] layout slice.
pub(super) fn match_indexed_key_slot_in_slices(
    fc_id: FileConnectorId,
    kplace_item: DataItemId,
    files: &[HirFileConnector],
    items: &[HirDataItem],
) -> u16 {
    let Some(fc) = find_connector(files, fc_id) else {
        return 0;
    };
    if fc.primary_key_items.contains(&kplace_item) {
        return 0;
    }
    for (idx, ak) in fc.alternate_keys.iter().enumerate() {
        if ak.key_items.contains(&kplace_item) {
            return u16::try_from(idx.saturating_add(1)).unwrap_or(0);
        }
    }
    if let Some(kit) = items.get(kplace_item.as_u32() as usize)
        && kit.section == HirStorageSection::FileSection(fc_id)
    {
        let off = record_relative_offset(kit, items);
        if fc
            .primary_key_segments
            .first()
            .is_some_and(|s| s.offset == off)
        {
            return 0;
        }
        for (idx, ak) in fc.alternate_keys.iter().enumerate() {
            if ak.segments.first().is_some_and(|s| s.offset == off) {
                return u16::try_from(idx.saturating_add(1)).unwrap_or(0);
            }
        }
    }
    0
}

/// Resolves `{BEFORE|AFTER} ADVANCING ...` into [`HirWriteAdvancing`], including `PAGE` and `SPECIAL-NAMES` mnemonics.
///
/// # Arguments
///
/// * `side` - `Before` vs `After`.
/// * `adv_expr` - Parsed advancing expression.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_write_advancing(
    side: BoundSide,
    adv_expr: &Expr,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirWriteAdvancing {
    let hir_side = match side {
        BoundSide::Before => HirAdvancingSide::Before,
        BoundSide::After => HirAdvancingSide::After,
    };
    if let Expr::Data(dref) = adv_expr
        && dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
    {
        let word = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
        if word == "PAGE" {
            return HirWriteAdvancing::Page { side: hir_side };
        }
        if let Some(dev) = ctx.device_map.iter().find(|d| d.mnemonic == dref.name.base) {
            let sys = ctx
                .interner
                .resolve_canonical(dev.system_device)
                .unwrap_or("");
            if sys == "CSP" {
                return HirWriteAdvancing::Lines {
                    side: hir_side,
                    count: const_int_expr("0", adv_expr.span(), ctx),
                };
            }
            return HirWriteAdvancing::Page { side: hir_side };
        }
    }
    let (cnt_hir, _) = lower_expr_with_cat(adv_expr, ctx);
    HirWriteAdvancing::Lines {
        side: hir_side,
        count: cnt_hir,
    }
}

/// Resolves an `SD` file symbol to its [`FileConnectorId`], rejecting `FD` connectors.
///
/// # Arguments
///
/// * `fsym` - `SD` file connector symbol.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_sd_file_sym(
    fsym: SymbolId,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<FileConnectorId> {
    resolve_sd_file_sym_with_spans(fsym, span, span, ctx)
}

/// Resolves an `SD` file symbol using `lookup_span` for symbol lookup and `kind_span` for connector-kind errors.
///
/// # Arguments
///
/// * `fsym` - `SD` file connector symbol.
/// * `lookup_span` - Span used when reporting undefined symbol diagnostics.
/// * `kind_span` - Span used when reporting non-file / non-`SD` diagnostics.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_sd_file_sym_with_spans(
    fsym: SymbolId,
    lookup_span: SourceSpan,
    kind_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<FileConnectorId> {
    let lbl = ctx.interner.resolve_original(fsym).unwrap_or("file");
    let fid_and_kind = ctx
        .symtab
        .resolve_symbol(ctx.scope, fsym, &[], lookup_span, ctx.interner, ctx.sink)
        .and_then(|rs| match rs {
            ResolvedSymbol::File(fid) => find_connector(ctx.files, fid).map(|fc| (fid, fc.kind)),
            _ => None,
        });
    let Some((fid, kind)) = fid_and_kind else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(kind_span),
            format!("'{lbl}' is not a file name"),
        ));
        return None;
    };
    if kind != HirConnectorKind::Sd {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(kind_span),
            String::from("must be an SD filename"),
        ));
        return None;
    }
    Some(fid)
}

/// Resolves a file symbol to its [`FileConnectorId`].
///
/// # Arguments
///
/// * `fsym` - File connector symbol.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_file_sym(
    fsym: SymbolId,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<FileConnectorId> {
    let lbl = ctx.interner.resolve_original(fsym).unwrap_or("file");
    let resolved_fid = ctx
        .symtab
        .resolve_symbol(ctx.scope, fsym, &[], span, ctx.interner, ctx.sink)
        .and_then(|rs| match rs {
            ResolvedSymbol::File(fid) => find_connector(ctx.files, fid).map(|_| fid),
            _ => None,
        });
    if let Some(fid) = resolved_fid {
        Some(fid)
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("'{lbl}' is not a file name"),
        ));
        None
    }
}

/// Validates the `FROM` clause of `WRITE FILE f` / `REWRITE FILE f` (`0023` & `0034`).
///
/// # Arguments
///
/// * `verb` - `"WRITE"` or `"REWRITE"`.
/// * `from` - Optional `FROM` source expression.
/// * `rec_place` - Resolved destination `01` record place.
/// * `span` - Statement span (covering lookahead end).
/// * `ctx` - Unit lowering context.
pub(super) fn validate_file_mode_from_clause(
    verb: &str,
    from: Option<&Expr>,
    rec_place: &HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(fexpr) = from else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb} FILE requires a FROM clause"),
        ));
        return;
    };
    if let Expr::Literal {
        atom: ValueAtom::String { bytes, .. },
        span: lit_span,
    } = fexpr
        && matches!(
            rec_place.effective_ty.category(),
            DataCategory::Numeric | DataCategory::NumericEdited
        )
    {
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() || !trimmed.iter().all(u8::is_ascii_digit) {
            let msg = if ctx.dialect.base_dialect == Dialect::MicroFocus {
                String::from("source is non-numeric - substituting zero")
            } else {
                String::from("numeric value is expected")
            };
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(*lit_span),
                msg,
            ));
        }
    }
    if ctx.dialect.explicit_relax_syntax == ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        || ctx.dialect.base_dialect == Dialect::MicroFocus
    {
        return;
    }
    match fexpr {
        Expr::Literal {
            atom: ValueAtom::Figurative(_),
            ..
        } => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(end_token_span(span)),
                String::from("figurative constants not allowed in FROM clause"),
            ));
        }
        Expr::Literal {
            atom: ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_),
            span: lit_span,
        } => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(*lit_span),
                String::from(
                    "literal in FROM clause must be alphanumeric, utf-8, national or boolean",
                ),
            ));
        }
        _ => {}
    }
}

/// Resolves a `WRITE` / `REWRITE` / `RELEASE` target (`01` record or `WRITE FILE file-name`) to `(FileConnectorId, HirPlace, Option<&DataRef>)`.
///
/// # Arguments
///
/// * `target` - AST record or file reference.
/// * `mode` - `RecordName` vs `FileName`.
/// * `forbid_report_verb` - Verb label (`Some("WRITE")` or `Some("REWRITE")`) that forbids `REPORT` files, or `None` for `RELEASE`.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_write_target<'a>(
    target: &'a DataRef,
    mode: WriteTargetMode,
    forbid_report_verb: Option<&str>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(FileConnectorId, HirPlace, Option<&'a DataRef>)> {
    if mode == WriteTargetMode::FileName {
        return resolve_write_file_name_target(target, forbid_report_verb, span, ctx);
    }

    let verb_lbl = forbid_report_verb.unwrap_or("RELEASE");
    if let Some(ResolvedSymbol::Condition88(_)) =
        ctx.symtab
            .resolve_symbol_silent(ctx.scope, target.name.base, &target.name.qualifiers)
    {
        let lbl = ctx
            .interner
            .resolve_original(target.name.base)
            .unwrap_or("item");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("condition-name not allowed here: '{lbl}'"),
        ));
        return None;
    }
    if matches!(
        ctx.symtab
            .resolve_symbol_silent(ctx.scope, target.name.base, &target.name.qualifiers),
        Some(ResolvedSymbol::File(_))
    ) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb_lbl} requires a record name as subject"),
        ));
        return None;
    }

    let (pl, pl_level, root_id, root_sec) = resolve_place(target, ctx).and_then(|pl| {
        ctx.layout
            .items
            .get(pl.item.as_u32() as usize)
            .and_then(|pl_it| {
                let rid = find_root_item(pl.item, &ctx.layout.items);
                ctx.layout
                    .items
                    .get(rid.as_u32() as usize)
                    .map(|rit| (pl, pl_it.level, rid, rit.section))
            })
    })?;
    let fc_id = match root_sec {
        HirStorageSection::FileSection(fid) => find_connector(ctx.files, fid).map(|_| fid)?,
        HirStorageSection::InheritedGlobal { .. } => ctx
            .files
            .iter()
            .find_map(|f| f.records.contains(&root_id).then_some(f.id))?,
        _ => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("{verb_lbl} subject does not refer to a record name"),
            ));
            return None;
        }
    };
    if let Some(verb) = forbid_report_verb
        && find_connector(ctx.files, fc_id)
            .is_some_and(|fc| ctx.report_catalog.report_file_syms.contains(&fc.name))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("{verb} not allowed on REPORT files"),
        ));
        return None;
    }
    if pl_level != LevelNumber::Hierarchy(1) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb_lbl} subject does not refer to a record name"),
        ));
    }
    Some((fc_id, pl, Some(target)))
}

/// Resolves a `WRITE FILE <file-name>` target connector and synthesized record-buffer [`HirPlace`].
///
/// # Arguments
///
/// * `target` - AST file reference.
/// * `forbid_report_verb` - Optional verb label (`Some("WRITE")`) rejecting `REPORT` files.
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_write_file_name_target<'a>(
    target: &'a DataRef,
    forbid_report_verb: Option<&str>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(FileConnectorId, HirPlace, Option<&'a DataRef>)> {
    let fc_id = resolve_file_sym(target.name.base, span, ctx)?;
    find_connector(ctx.files, fc_id).and_then(|fc| {
        let (fc_name, recs_len, max_rec, first_rec_id) = (
            fc.name,
            fc.records.len(),
            fc.max_record_bytes,
            fc.records.first().copied(),
        );
        let verb = forbid_report_verb.unwrap_or("WRITE");
        if ctx.report_catalog.report_file_syms.contains(&fc_name) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("{verb} not allowed on REPORT files"),
            ));
            return None;
        }
        let mut pl = first_rec_id
            .and_then(|r0| ctx.layout.items.get(r0.as_u32() as usize))
            .map(|it| simple_place_for_item(it, span))?;
        if recs_len > 1 {
            pl.effective_ty = HirType::Group {
                static_byte_len: max_rec,
                odo_presence: DynamicOdoPresence::StaticSize,
            };
        }
        Some((fc_id, pl, None))
    })
}

/// Walks `parent` links to find the root `01`/`77` [`DataItemId`].
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `items` - Program data-item arena.
pub(super) fn find_root_item(mut id: DataItemId, items: &[HirDataItem]) -> DataItemId {
    while let Some(parent) = items.get(id.as_u32() as usize).and_then(|it| it.parent) {
        id = parent;
    }
    id
}

/// Builds pre-write `MOVE src TO record` statements for `WRITE/REWRITE/RELEASE ... FROM src`.
///
/// # Arguments
///
/// * `from` - Optional `FROM` source expression.
/// * `rec_dref_opt` - Original `01` record `DataRef` (`None` when `WRITE FILE file-name` was used).
/// * `fc_id` - Owning [`FileConnectorId`].
/// * `rec_place` - Resolved destination `01` record place.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(super) fn build_from_moves(
    from: Option<&Expr>,
    rec_dref_opt: Option<&DataRef>,
    fc_id: FileConnectorId,
    rec_place: &HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirStmt> {
    let mut moves = Vec::new();
    let Some(from_expr) = from else {
        return moves;
    };
    if let Some(rec_dref) = rec_dref_opt {
        lower_move_stmt(
            CorrespondingMode::Standard,
            from_expr,
            std::slice::from_ref(rec_dref),
            span,
            &mut moves,
            ctx,
        );
        return moves;
    }
    let single_rec_sym = matches!(from_expr, Expr::Literal { .. })
        .then(|| find_connector(ctx.files, fc_id))
        .flatten()
        .and_then(|fc| match fc.records.as_slice() {
            [r0] => ctx
                .layout
                .items
                .get(r0.as_u32() as usize)
                .and_then(|it| it.name),
            _ => None,
        });
    if let Some(rec_sym) = single_rec_sym {
        let synth_dref = DataRef {
            name: QualifiedName {
                base: rec_sym,
                qualifiers: Vec::new(),
                span,
            },
            subscripts: Vec::new(),
            refmod: None,
            modifier: DataRefModifier::Plain,
            span,
        };
        lower_move_stmt(
            CorrespondingMode::Standard,
            from_expr,
            std::slice::from_ref(&synth_dref),
            span,
            &mut moves,
            ctx,
        );
        return moves;
    }
    let (src_hir, _) = lower_expr_with_cat(from_expr, ctx);
    let mut dst_pl = rec_place.clone();
    if let HirExpr::Place(src_pl) = &src_hir {
        dst_pl.effective_ty = HirType::Group {
            static_byte_len: src_pl.effective_ty.static_byte_size().max(1),
            odo_presence: DynamicOdoPresence::StaticSize,
        };
    }
    moves.push(HirStmt::Move {
        src: src_hir,
        dst: dst_pl,
        span,
    });
    moves
}

/// Builds post-read `MOVE fd_record TO dst` statements for `READ/RETURN ... INTO dst`.
///
/// # Arguments
///
/// * `fc_id` - Source [`FileConnectorId`].
/// * `into_opt` - Optional `INTO` destination `DataRef`.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(super) fn build_into_moves(
    fc_id: FileConnectorId,
    into_opt: Option<&DataRef>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirStmt> {
    let mut moves = Vec::new();
    let Some(dst_ref) = into_opt else {
        return moves;
    };
    let Some(dst_place) = resolve_place(dst_ref, ctx) else {
        return moves;
    };
    let Some((recs_len, max_rec, first_rec_item)) =
        find_connector(ctx.files, fc_id).and_then(|fc| {
            let &r0 = fc.records.first()?;
            ctx.layout
                .items
                .get(r0.as_u32() as usize)
                .map(|it| (fc.records.len(), fc.max_record_bytes, it))
        })
    else {
        return moves;
    };
    let mut src_place = simple_place_for_item(first_rec_item, span);
    if recs_len > 1 || src_place.effective_ty.category() == DataCategory::Group {
        let odo = match src_place.effective_ty {
            HirType::Group { odo_presence, .. } => odo_presence,
            _ => DynamicOdoPresence::StaticSize,
        };
        src_place.effective_ty = HirType::Group {
            static_byte_len: max_rec,
            odo_presence: odo,
        };
    }
    moves.push(HirStmt::Move {
        src: HirExpr::Place(src_place),
        dst: dst_place,
        span,
    });
    moves
}

/// Resolves `SORT`/`MERGE` `ASCENDING`/`DESCENDING KEY` fields into [`HirSortKeyDesc`]s.
///
/// # Arguments
///
/// * `keys` - AST key clauses.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_sort_keys(
    keys: &[(KeyOrder, Vec<DataRef>)],
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirSortKeyDesc> {
    let mut out = Vec::new();
    for (order, krefs) in keys {
        let direction = match order {
            KeyOrder::Ascending => HirSortDirection::Ascending,
            KeyOrder::Descending => HirSortDirection::Descending,
        };
        for kref in krefs {
            if let Some((pl, it)) = resolve_place(kref, ctx).and_then(|pl| {
                ctx.layout
                    .items
                    .get(pl.item.as_u32() as usize)
                    .map(|it| (pl, it))
            }) {
                out.push(HirSortKeyDesc {
                    direction,
                    offset: record_relative_offset(it, &ctx.layout.items),
                    length: pl.effective_ty.static_byte_size().max(1),
                    ty: pl.effective_ty,
                });
            }
        }
    }
    out
}

/// Resolves statement-level `[COLLATING] SEQUENCE` (falling back to `PROGRAM COLLATING SEQUENCE`).
///
/// # Arguments
///
/// * `col_sym` - Optional explicit alphabet symbol.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_stmt_collation(
    col_sym: Option<SymbolId>,
    ctx: &UnitLowerCtx<'_>,
) -> Option<usize> {
    col_sym.map_or(ctx.prog_collating_seq, |sym| {
        ctx.alphabets.iter().position(|a| a.name == sym)
    })
}

/// Resolves `SORT` `USING` files or `INPUT PROCEDURE` into [`HirSortInput`].
///
/// # Arguments
///
/// * `using_files` - `USING` file symbols.
/// * `input_proc` - Optional `(start, thru)` procedure range.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_sort_input(
    using_files: &[SymbolId],
    input_proc: Option<&(QualifiedName, Option<QualifiedName>)>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirSortInput> {
    if let Some((start_qn, thru_opt)) = input_proc {
        let (start, end) = resolve_perform_proc_bounds(start_qn, thru_opt.as_ref(), ctx)?;
        Some(HirSortInput::Procedure { start, end })
    } else {
        let mut files = Vec::with_capacity(using_files.len());
        for &fsym in using_files {
            if let Some(fid) = resolve_file_sym(fsym, span, ctx) {
                files.push(HirSortTransferFile {
                    file: fid,
                    decls: resolve_decl_set_for_file(fid, ctx),
                });
            }
        }
        Some(HirSortInput::Using(files))
    }
}

/// Resolves `SORT`/`MERGE` `GIVING` files or `OUTPUT PROCEDURE` into [`HirSortOutput`].
///
/// # Arguments
///
/// * `giving_files` - `GIVING` file symbols.
/// * `output_proc` - Optional `(start, thru)` procedure range.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(super) fn resolve_sort_output(
    giving_files: &[SymbolId],
    output_proc: Option<&(QualifiedName, Option<QualifiedName>)>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirSortOutput> {
    if let Some((start_qn, thru_opt)) = output_proc {
        let (start, end) = resolve_perform_proc_bounds(start_qn, thru_opt.as_ref(), ctx)?;
        Some(HirSortOutput::Procedure { start, end })
    } else {
        let mut files = Vec::with_capacity(giving_files.len());
        for &fsym in giving_files {
            if let Some(fid) = resolve_file_sym(fsym, span, ctx) {
                files.push(HirSortTransferFile {
                    file: fid,
                    decls: resolve_decl_set_for_file(fid, ctx),
                });
            }
        }
        Some(HirSortOutput::Giving(files))
    }
}

/// Looks up the synthesized `SORT-RETURN` special-register [`DataItemId`] in `ctx.scope`.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
pub(super) fn lookup_sort_return_item(ctx: &UnitLowerCtx<'_>) -> Option<DataItemId> {
    lookup_sort_return_in_symtab(ctx.symtab, ctx.scope, ctx.interner)
}

/// Resolves `"SORT-RETURN"` to a [`DataItemId`] inside `scope` when bound to a data item.
///
/// # Arguments
///
/// * `symtab` - Program symbol table.
/// * `scope` - Lexical scope to search.
/// * `interner` - Symbol interner.
pub(super) fn lookup_sort_return_in_symtab(
    symtab: &SymbolTable,
    scope: ScopeId,
    interner: &SymbolInterner,
) -> Option<DataItemId> {
    let sr_sym = interner.lookup("SORT-RETURN").unwrap_or(SymbolId::new(0));
    match symtab.resolve_symbol_silent(scope, sr_sym, &[]) {
        Some(ResolvedSymbol::DataItem(id)) => Some(id),
        _ => None,
    }
}

/// Helper lowering a statement slice into a newly allocated `Vec<HirStmt>`.
///
/// # Arguments
///
/// * `stmts` - AST statements.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_stmt_slice_to_vec(stmts: &[Stmt], ctx: &mut UnitLowerCtx<'_>) -> Vec<HirStmt> {
    let mut v = Vec::new();
    lower_stmt_slice(stmts, &mut v, ctx);
    v
}

/// Emits era-aware diagnostics on `VALUE OF` and `I-O-CONTROL` (`MULTIPLE FILE TAPE`, `RERUN`) clauses,
/// suppressing spurious `"is obsolete in GnuCOBOL"` warnings in `COBOL-60`..=`COBOL-74`.
///
/// # Arguments
///
/// * `clause_lbl` - Canonical clause label (`"VALUE OF"`, `"MULTIPLE FILE TAPE"`, `"RERUN"`).
/// * `span` - Clause source span.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn emit_pre85_or_obsolete_file_clause(
    clause_lbl: &str,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if dialect.base_dialect.is_pre_cobol85() {
        return;
    }
    let rule_key = if clause_lbl == "VALUE OF" {
        coblang_diag::FeatureRuleKey::ValueOfClause
    } else {
        coblang_diag::FeatureRuleKey::MultipleFileTapeClause
    };
    let disp = dialect
        .feature_rules
        .get(&rule_key)
        .copied()
        .unwrap_or(FeatureDisposition::Obsolete);
    let disp_lbl = if matches!(dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
        "GnuCOBOL"
    } else {
        dialect.base_dialect.display_label()
    };
    if matches!(
        disp,
        FeatureDisposition::Unconformable | FeatureDisposition::Error
    ) && !(dialect.is_cobc_flavor() && dialect.base_dialect == Dialect::Cobol2002)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!("{clause_lbl} does not conform to {disp_lbl}"),
        ));
    } else if disp == FeatureDisposition::Obsolete {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0002Obsolete,
            WarningGroup::Obsolete,
            Some(span),
            format!("{clause_lbl} is obsolete in {disp_lbl}"),
        ));
    }
}

/// Emits era-aware diagnostics on `SELECT` clauses (`FILE-LIMIT`, `ACTUAL KEY`, `TRACK-AREA`, `TRACK-LIMIT`),
/// allowing `FILE-LIMIT` without warnings in `COBOL-60`..=`COBOL-68` and `ACTUAL KEY` in `COBOL-65`..=`COBOL-68`.
///
/// # Arguments
///
/// * `clause_lbl` - Canonical `SELECT` clause label.
/// * `span` - Clause source span.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn emit_select_era_or_obsolete_clause(
    clause_lbl: &str,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if clause_lbl == "FILE-LIMIT"
        && matches!(
            dialect.base_dialect,
            Dialect::Cobol60
                | Dialect::Cobol61
                | Dialect::Cobol61Extended
                | Dialect::Cobol65
                | Dialect::Cobol68
        )
    {
        return;
    }
    if clause_lbl == "ACTUAL KEY" {
        if matches!(dialect.base_dialect, Dialect::Cobol65 | Dialect::Cobol68) {
            return;
        }
        if dialect.is_strict_standard_cobol() && !dialect.is_cobc_flavor() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "ACTUAL KEY clause does not conform to {}",
                    dialect.base_dialect.display_label()
                ),
            ));
            return;
        }
    }
    if clause_lbl == "FILE-LIMIT" && dialect.is_strict_standard_cobol() && !dialect.is_cobc_flavor()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            format!(
                "FILE-LIMIT clause does not conform to {}",
                dialect.base_dialect.display_label()
            ),
        ));
        return;
    }
    let disp_lbl = if matches!(dialect.base_dialect, Dialect::Gnu | Dialect::Default) {
        "GnuCOBOL"
    } else {
        dialect.base_dialect.display_label()
    };
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0002Obsolete,
        WarningGroup::Obsolete,
        Some(span),
        format!("{clause_lbl} is obsolete in {disp_lbl}"),
    ));
}

/// Resolves and validates a CODASYL `COBOL-65`/`COBOL-68` `SELECT ... ACTUAL KEY IS data-name` target
/// as a 1-based relative/direct mass-storage key item.
///
/// # Arguments
///
/// * `sel` - AST `SELECT` entry.
/// * `fc_id` - Target [`FileConnectorId`].
/// * `fenv` - Shared file resolution context.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_and_validate_actual_key(
    sel: &FileControlEntry,
    fc_id: FileConnectorId,
    fenv: &FileResolveEnv<'_>,
    sink: &mut DiagnosticSink,
) -> Option<DataItemId> {
    let (ak_path, ak_sp) = sel.syntax_meta.actual_key.as_ref()?;
    if !matches!(
        fenv.dialect.base_dialect,
        Dialect::Cobol65 | Dialect::Cobol68
    ) && fenv
        .symtab
        .resolve_symbol_silent(
            fenv.scope,
            *ak_path.first()?,
            ak_path.get(1..).unwrap_or(&[]),
        )
        .is_none()
    {
        return None;
    }
    let kid = resolve_path_item(ak_path, *ak_sp, fenv, sink)?;
    for kit in fenv.layout.items.iter().skip(kid.as_u32() as usize).take(1) {
        let file_lbl = fenv
            .interner
            .resolve_original(sel.file_name)
            .unwrap_or("file");
        let key_lbl = kit
            .name
            .and_then(|s| fenv.interner.resolve_original(s).ok())
            .unwrap_or("key");
        if kit.section == HirStorageSection::FileSection(fc_id) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(*ak_sp),
                format!("ACTUAL KEY {key_lbl} cannot be in file record belonging to {file_lbl}"),
            ));
        }
        if kit.ty.category() != DataCategory::Numeric || !is_integer_numeric_type(&kit.ty) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(*ak_sp),
                format!("file {file_lbl}: ACTUAL KEY {key_lbl} must be an integer numeric item"),
            ));
        }
    }
    Some(kid)
}
