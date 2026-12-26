//! Cohesive `raise_resume` submodule for `m13_exceptions`.

use super::arith_and_bounds_ec::{
    check_place_hook, collect_compound_stmt_data_hooks, collect_cond_reads, collect_expr_reads,
};
use super::declaratives::{format_debug_line_tag, instrument_stmt_block};
use super::{PlaceAccessKind, UnitDebugInstrumentationPlan};
use coblang_common::{DataItemId, FileConnectorId, FileId, SourceSpan};
use coblang_hir::{
    ExceptionCheckMask, HirDebugContents, HirDebugTraceStmt, HirDeclRef, HirExpr, HirPlace, HirStmt,
};
use coblang_syntax::ast::{
    Condition, DataRef, Expr, PerformControl, ProcedureDivision, Sentence, Stmt, SubscriptItem,
};
use std::collections::{BTreeMap, BTreeSet};

/// Instruments File I/O statements (`OPEN`, `CLOSE`, `READ`, `WRITE`, `REWRITE`, `DELETE`, `START`) with `USE FOR DEBUGGING` hooks or forwards plain statements unchanged.
///
/// # Arguments
///
/// * `stmt` - Non-control-flow [`HirStmt`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn instrument_file_or_plain_debug_stmt(
    stmt: HirStmt,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    match stmt {
        HirStmt::FileOpen(spec) => {
            let span = spec.span;
            let files: Vec<FileConnectorId> = spec.entries.iter().map(|e| e.file).collect();
            out.push(HirStmt::FileOpen(spec));
            emit_file_list_debug_traces(&files, span, plan, out);
        }
        HirStmt::FileClose(spec) => {
            let span = spec.span;
            let files: Vec<FileConnectorId> = spec.entries.iter().map(|e| e.file).collect();
            out.push(HirStmt::FileClose(spec));
            emit_file_list_debug_traces(&files, span, plan, out);
        }
        HirStmt::FileRead(mut spec) => {
            spec.on_condition = instrument_stmt_block(spec.on_condition, plan);
            spec.not_on_condition = instrument_stmt_block(spec.not_on_condition, plan);
            spec.into_moves = instrument_stmt_block(spec.into_moves, plan);
            if let Some((fname, rec_pl, sec)) = plan.file_hook_info.get(&spec.file) {
                spec.into_moves.push(make_file_debug_trace(
                    fname.clone(),
                    *sec,
                    rec_pl.clone(),
                    spec.span,
                    plan,
                ));
            }
            out.push(HirStmt::FileRead(spec));
        }
        HirStmt::FileWrite(mut spec) => {
            let had_from = !spec.pre_from_moves.is_empty();
            spec.pre_from_moves = instrument_stmt_block(spec.pre_from_moves, plan);
            spec.on_event = instrument_stmt_block(spec.on_event, plan);
            spec.not_on_event = instrument_stmt_block(spec.not_on_event, plan);
            maybe_emit_direct_record_write_trace(
                had_from,
                &spec.record_place,
                spec.span,
                plan,
                out,
            );
            out.push(HirStmt::FileWrite(spec));
        }
        HirStmt::FileRewrite(mut spec) => {
            let had_from = !spec.pre_from_moves.is_empty();
            spec.pre_from_moves = instrument_stmt_block(spec.pre_from_moves, plan);
            spec.on_invalid_key = instrument_stmt_block(spec.on_invalid_key, plan);
            spec.not_on_invalid_key = instrument_stmt_block(spec.not_on_invalid_key, plan);
            maybe_emit_direct_record_write_trace(
                had_from,
                &spec.record_place,
                spec.span,
                plan,
                out,
            );
            out.push(HirStmt::FileRewrite(spec));
        }
        HirStmt::FileDelete(mut spec) => {
            spec.on_invalid_key = instrument_stmt_block(spec.on_invalid_key, plan);
            spec.not_on_invalid_key = instrument_stmt_block(spec.not_on_invalid_key, plan);
            let post_tr = attach_or_defer_file_key_trace(
                spec.file,
                spec.inline_presence,
                spec.span,
                &mut spec.on_invalid_key,
                &mut spec.not_on_invalid_key,
                plan,
            );
            out.push(HirStmt::FileDelete(spec));
            if let Some(tr) = post_tr {
                out.push(tr);
            }
        }
        HirStmt::FileStart(mut spec) => {
            spec.on_invalid_key = instrument_stmt_block(spec.on_invalid_key, plan);
            spec.not_on_invalid_key = instrument_stmt_block(spec.not_on_invalid_key, plan);
            let post_tr = attach_or_defer_file_key_trace(
                spec.file,
                spec.inline_presence,
                spec.span,
                &mut spec.on_invalid_key,
                &mut spec.not_on_invalid_key,
                plan,
            );
            out.push(HirStmt::FileStart(spec));
            if let Some(tr) = post_tr {
                out.push(tr);
            }
        }
        other => {
            out.push(other);
        }
    }
}

/// Appends file-level `USE FOR DEBUGGING` traces for each monitored [`FileConnectorId`] in `files`.
///
/// # Arguments
///
/// * `files` - Opened or closed [`FileConnectorId`] list.
/// * `span` - Statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_file_list_debug_traces(
    files: &[FileConnectorId],
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    for &fid in files {
        if let Some((fname, _, sec)) = plan.file_hook_info.get(&fid) {
            out.push(make_file_debug_trace(fname.clone(), *sec, None, span, plan));
        }
    }
}

/// Emits a pre-write `DebugTrace` on `record_place` when `WRITE` / `REWRITE` did not synthesize `FROM` moves.
///
/// # Arguments
///
/// * `had_from` - `true` when `pre_from_moves` already covered the record write.
/// * `record_place` - Target `01` file record [`HirPlace`].
/// * `span` - Statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn maybe_emit_direct_record_write_trace(
    had_from: bool,
    record_place: &HirPlace,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    if !had_from && let Some((nm, _, sec)) = plan.data_hooks.get(&record_place.item) {
        out.push(make_place_debug_trace(
            record_place.clone(),
            nm,
            *sec,
            span,
            plan,
        ));
    }
}

/// Prepends a file `DebugTrace` into `INVALID KEY` / `NOT INVALID KEY` blocks when inline handlers exist, or returns it for post-statement emission.
///
/// # Arguments
///
/// * `file` - Target [`FileConnectorId`].
/// * `inline_presence` - Whether an inline `INVALID KEY` / `NOT INVALID KEY` clause is present.
/// * `span` - Statement [`SourceSpan`].
/// * `on_invalid_key` - Mutable `INVALID KEY` handler statements.
/// * `not_on_invalid_key` - Mutable `NOT INVALID KEY` handler statements.
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
pub(super) fn attach_or_defer_file_key_trace(
    file: FileConnectorId,
    inline_presence: coblang_hir::HirInlineClausePresence,
    span: SourceSpan,
    on_invalid_key: &mut Vec<HirStmt>,
    not_on_invalid_key: &mut Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
) -> Option<HirStmt> {
    let (fname, _, sec) = plan.file_hook_info.get(&file)?;
    let tr = make_file_debug_trace(fname.clone(), *sec, None, span, plan);
    if (inline_presence == coblang_hir::HirInlineClausePresence::Present)
        | !not_on_invalid_key.is_empty()
    {
        on_invalid_key.insert(0, tr.clone());
        not_on_invalid_key.insert(0, tr);
        None
    } else {
        Some(tr)
    }
}

/// Constructs a [`HirStmt::DebugTrace`] for a monitored `FD` file connector (`OPEN`, `CLOSE`, `READ`, `DELETE`, `START`).
///
/// # Arguments
///
/// * `fname` - Canonical `DEBUG-NAME` of the file connector.
/// * `sec` - Declarative [`HirDeclRef`].
/// * `rec_place` - `Some(01_record)` on successful `READ`, `None` (`SPACES`) on `OPEN`/`CLOSE`/`DELETE`/`START`.
/// * `span` - Statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
#[must_use]
pub(super) fn make_file_debug_trace(
    fname: String,
    sec: HirDeclRef,
    rec_place: Option<HirPlace>,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
) -> HirStmt {
    HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: sec,
        line_text: format_debug_line_tag("", plan),
        name_text: fname,
        subscripts: Vec::new(),
        contents: rec_place.map_or(HirDebugContents::Spaces, HirDebugContents::PlaceValue),
        span,
    }))
}

/// Collects all monitored [`HirPlace`]s (both `WriteOnly` and `AllReferences`, per ANSI XI-1.3.2(2)(b))
/// referenced inside a `PERFORM ... UNTIL` condition.
///
/// # Arguments
///
/// * `cond` - `UNTIL` [`coblang_hir::HirCondition`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `seen` - Deduplication set per `UNTIL` condition.
/// * `out` - Output `(HirPlace, name, section)` vector.
pub(super) fn collect_cond_perform_hooks(
    cond: &coblang_hir::HirCondition,
    plan: &UnitDebugInstrumentationPlan,
    seen: &mut BTreeSet<DataItemId>,
    out: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    match cond {
        coblang_hir::HirCondition::Compare { lhs, rhs, .. } => {
            collect_expr_perform_hooks(lhs, plan, seen, out);
            collect_expr_perform_hooks(rhs, plan, seen, out);
        }
        coblang_hir::HirCondition::Not(inner) => collect_cond_perform_hooks(inner, plan, seen, out),
        coblang_hir::HirCondition::And(a, b)
        | coblang_hir::HirCondition::Xor(a, b)
        | coblang_hir::HirCondition::Or(a, b) => {
            collect_cond_perform_hooks(a, plan, seen, out);
            collect_cond_perform_hooks(b, plan, seen, out);
        }
        _ => {}
    }
}

/// Helper scanning `expr` for any monitored `DataItemId` (`WriteOnly` or `AllReferences`) inside `PERFORM ... UNTIL`.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `seen` - Deduplication set.
/// * `out` - Output `(HirPlace, name, section)` vector.
pub(super) fn collect_expr_perform_hooks(
    expr: &HirExpr,
    plan: &UnitDebugInstrumentationPlan,
    seen: &mut BTreeSet<DataItemId>,
    out: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    match expr {
        HirExpr::Place(pl) => {
            for (se, _) in &pl.subscripts {
                collect_expr_perform_hooks(se, plan, seen, out);
            }
            if let Some((nm, _, sec)) = plan.data_hooks.get(&pl.item)
                && seen.insert(pl.item)
            {
                out.push((pl.clone(), nm.clone(), *sec));
            }
        }
        HirExpr::Neg(inner) => collect_expr_perform_hooks(inner, plan, seen, out),
        HirExpr::Binary { lhs, rhs, .. } => {
            collect_expr_perform_hooks(lhs, plan, seen, out);
            collect_expr_perform_hooks(rhs, plan, seen, out);
        }
        _ => {}
    }
}

/// Constructs a [`HirStmt::DebugTrace`] for a monitored [`HirPlace`].
///
/// # Arguments
///
/// * `pl` - Accessed [`HirPlace`].
/// * `dname` - Monitored `DEBUG-NAME`.
/// * `sec` - Declarative [`HirDeclRef`].
/// * `span` - Enclosing statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
#[must_use]
pub(super) fn make_place_debug_trace(
    mut pl: HirPlace,
    dname: &str,
    sec: HirDeclRef,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
) -> HirStmt {
    let eff_name = resolve_site_debug_name(&pl, dname, plan);
    pl.check_mask = ExceptionCheckMask::NONE;
    let subs: Vec<HirExpr> = pl
        .subscripts
        .iter()
        .take(3)
        .map(|(e, _)| e.clone())
        .collect();
    HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: sec,
        line_text: format_debug_line_tag("", plan),
        name_text: eff_name,
        subscripts: subs,
        contents: HirDebugContents::PlaceValue(pl),
        span,
    }))
}

/// Looks up a site-qualified `"ID OF GROUP ..."` `DEBUG-NAME` when `pl.span` carries explicit `OF`/`IN` qualifiers.
///
/// # Arguments
///
/// * `pl` - Referenced [`HirPlace`].
/// * `dname` - Default monitored `DEBUG-NAME`.
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
#[must_use]
pub(super) fn resolve_site_debug_name(
    pl: &HirPlace,
    dname: &str,
    plan: &UnitDebugInstrumentationPlan,
) -> String {
    plan.site_qual_names
        .get(&(pl.span.file_id, pl.span.start.as_u32()))
        .cloned()
        .unwrap_or_else(|| String::from(dname))
}

/// Returns `true` when `stmt` or any nested statement/expression observes `LAST EXCEPTION`.
///
/// # Arguments
///
/// * `stmt` - Inspected [`Stmt`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn stmt_observes_last_exception(
    stmt: &Stmt,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    match stmt {
        Stmt::Raise { .. } => true,
        Stmt::Set { actions, .. } => actions.iter().any(|a| {
            matches!(a, coblang_syntax::ast::SetAction::LastExceptionOff)
                || match a {
                    coblang_syntax::ast::SetAction::ToValue { value, .. }
                    | coblang_syntax::ast::SetAction::ToEntry { entry: value, .. }
                    | coblang_syntax::ast::SetAction::StepIndex { amount: value, .. } => {
                        expr_observes_last_exception(value, interner)
                    }
                    _ => false,
                }
        }),
        Stmt::Display { operands, .. } => operands
            .iter()
            .any(|e| expr_observes_last_exception(e, interner)),
        Stmt::Move { source, .. } => expr_observes_last_exception(source, interner),
        Stmt::Compute {
            expr, size_error, ..
        } => {
            expr_observes_last_exception(expr, interner)
                || size_error
                    .on_size_error
                    .iter()
                    .chain(&size_error.not_on_size_error)
                    .any(|s| stmt_observes_last_exception(s, interner))
        }
        Stmt::If {
            condition,
            then_body,
            else_body,
            ..
        } => {
            cond_observes_last_exception(condition, interner)
                || then_body
                    .iter()
                    .chain(else_body)
                    .any(|s| stmt_observes_last_exception(s, interner))
        }
        Stmt::Evaluate {
            subjects,
            branches,
            when_other,
            ..
        } => {
            subjects.iter().any(|sub| match sub {
                coblang_syntax::ast::EvaluateSubject::Expr(e) => {
                    expr_observes_last_exception(e, interner)
                }
                coblang_syntax::ast::EvaluateSubject::Condition(c) => {
                    cond_observes_last_exception(c, interner)
                }
            }) || branches.iter().any(|wb| {
                wb.body
                    .iter()
                    .any(|s| stmt_observes_last_exception(s, interner))
            }) || when_other
                .iter()
                .any(|s| stmt_observes_last_exception(s, interner))
        }
        Stmt::PerformInline { control, body, .. } => {
            perform_ctrl_observes_last_exception(control, interner)
                || body
                    .iter()
                    .any(|s| stmt_observes_last_exception(s, interner))
        }
        Stmt::Call { handlers, .. } => handlers
            .on_event
            .iter()
            .chain(&handlers.not_on_event)
            .any(|s| stmt_observes_last_exception(s, interner)),
        _ => false,
    }
}

/// Returns `true` when `ctrl` contains `FUNCTION EXCEPTION-*`.
///
/// # Arguments
///
/// * `ctrl` - Inspected [`PerformControl`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn perform_ctrl_observes_last_exception(
    ctrl: &PerformControl,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    match ctrl {
        PerformControl::Once => false,
        PerformControl::Times(e) => expr_observes_last_exception(e, interner),
        PerformControl::Until { condition, .. } => {
            cond_observes_last_exception(condition, interner)
        }
        PerformControl::Varying { clauses, .. } => clauses.iter().any(|c| {
            expr_observes_last_exception(&c.from, interner)
                || expr_observes_last_exception(&c.by, interner)
                || cond_observes_last_exception(&c.until, interner)
        }),
    }
}

/// Returns `true` when `cond` references `FUNCTION EXCEPTION-*`.
///
/// # Arguments
///
/// * `cond` - Inspected [`Condition`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn cond_observes_last_exception(
    cond: &Condition,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    match cond {
        Condition::Relation { subject, rhs, .. } => {
            expr_observes_last_exception(subject, interner)
                || abbrev_rhs_observes_last_exception(rhs, interner)
        }
        Condition::ClassCheck { subject, .. } | Condition::SignCheck { subject, .. } => {
            expr_observes_last_exception(subject, interner)
        }
        Condition::Not { inner, .. } => cond_observes_last_exception(inner, interner),
        Condition::And { lhs, rhs, .. }
        | Condition::Xor { lhs, rhs, .. }
        | Condition::Or { lhs, rhs, .. } => {
            cond_observes_last_exception(lhs, interner)
                || cond_observes_last_exception(rhs, interner)
        }
        Condition::ConditionRef(_)
        | Condition::OmittedCheck { .. }
        | Condition::BooleanConst { .. } => false,
    }
}

/// Returns `true` when `rhs` references `FUNCTION EXCEPTION-*`.
///
/// # Arguments
///
/// * `rhs` - Inspected [`coblang_syntax::ast::AbbrevRhs`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn abbrev_rhs_observes_last_exception(
    rhs: &coblang_syntax::ast::AbbrevRhs,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    match rhs {
        coblang_syntax::ast::AbbrevRhs::Leaf { object, .. } => {
            expr_observes_last_exception(object, interner)
        }
        coblang_syntax::ast::AbbrevRhs::Binary { lhs, rhs, .. } => {
            abbrev_rhs_observes_last_exception(lhs, interner)
                || abbrev_rhs_observes_last_exception(rhs, interner)
        }
    }
}

/// Returns `true` when `expr` invokes `FUNCTION EXCEPTION-*`.
///
/// # Arguments
///
/// * `expr` - Inspected [`Expr`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(super) fn expr_observes_last_exception(
    expr: &Expr,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    match expr {
        Expr::FunctionCall { name, args, .. } => {
            interner
                .resolve_canonical(*name)
                .is_ok_and(|nm| nm.starts_with("EXCEPTION-"))
                || args.iter().any(|a| match a {
                    SubscriptItem::Expr(e) => expr_observes_last_exception(e, interner),
                    SubscriptItem::AllWildcard(_) => false,
                })
        }
        Expr::Unary { operand, .. } => expr_observes_last_exception(operand, interner),
        Expr::Binary { lhs, rhs, .. } => {
            expr_observes_last_exception(lhs, interner)
                || expr_observes_last_exception(rhs, interner)
        }
        Expr::Data(dref) => {
            interner
                .resolve_canonical(dref.name.base)
                .is_ok_and(|nm| nm == "EXCEPTION-OBJECT")
                || dref.subscripts.iter().any(|s| match s {
                    SubscriptItem::Expr(e) => expr_observes_last_exception(e, interner),
                    SubscriptItem::AllWildcard(_) => false,
                })
        }
        Expr::Literal { .. } | Expr::InlineInvoke { .. } => false,
    }
}

/// Walks all non-declarative sentences in `proc_div` to record site-qualified `DEBUG-NAME` strings
/// (`"BASE OF Q1 OF Q2"`) for every [`DataRef`] carrying `OF`/`IN` qualifiers.
///
/// # Arguments
///
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_proc_div_qualified_drefs(
    proc_div: &ProcedureDivision,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    collect_sentences_qualified_drefs(&proc_div.initial_sentences, interner, out);
    for para in &proc_div.paragraphs {
        collect_sentences_qualified_drefs(&para.sentences, interner, out);
    }
    for sec in &proc_div.sections {
        collect_sentences_qualified_drefs(&sec.initial_sentences, interner, out);
        for para in &sec.paragraphs {
            collect_sentences_qualified_drefs(&para.sentences, interner, out);
        }
    }
}

/// Walks a slice of [`Sentence`]s to extract qualified [`DataRef`] site names.
///
/// # Arguments
///
/// * `sentences` - AST [`Sentence`] slice.
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_sentences_qualified_drefs(
    sentences: &[Sentence],
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    for sent in sentences {
        for stmt in &sent.statements {
            collect_stmt_qualified_drefs(stmt, interner, out);
        }
    }
}

/// Records `dref` if qualified and recurses into its subscript / refmod expressions.
///
/// # Arguments
///
/// * `dref` - Inspected [`DataRef`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn record_dref_qualified(
    dref: &DataRef,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    if !dref.name.qualifiers.is_empty() {
        let base = interner.resolve_canonical(dref.name.base).unwrap_or("");
        let mut full = String::from(base);
        for &q in &dref.name.qualifiers {
            let qc = interner.resolve_canonical(q).unwrap_or("");
            full.push_str(" OF ");
            full.push_str(qc);
        }
        out.insert((dref.span.file_id, dref.span.start.as_u32()), full);
    }
    for sub in &dref.subscripts {
        if let SubscriptItem::Expr(e) = sub {
            collect_expr_qualified_drefs(e, interner, out);
        }
    }
    if let Some(rm) = &dref.refmod {
        collect_expr_qualified_drefs(&rm.offset, interner, out);
        if let Some(len_e) = &rm.length {
            collect_expr_qualified_drefs(len_e, interner, out);
        }
    }
}

/// Walks an [`Expr`] to record qualified [`DataRef`] site names.
///
/// # Arguments
///
/// * `expr` - Inspected [`Expr`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_expr_qualified_drefs(
    expr: &Expr,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    match expr {
        Expr::Data(dref) => record_dref_qualified(dref, interner, out),
        Expr::Unary { operand, .. } => collect_expr_qualified_drefs(operand, interner, out),
        Expr::Binary { lhs, rhs, .. } => {
            collect_expr_qualified_drefs(lhs, interner, out);
            collect_expr_qualified_drefs(rhs, interner, out);
        }
        Expr::FunctionCall { args, .. } => {
            for arg in args {
                if let SubscriptItem::Expr(e) = arg {
                    collect_expr_qualified_drefs(e, interner, out);
                }
            }
        }
        Expr::Literal { .. } | Expr::InlineInvoke { .. } => {}
    }
}

/// Walks an [`coblang_syntax::ast::AbbrevRhs`] tree to record qualified [`DataRef`] site names.
///
/// # Arguments
///
/// * `rhs` - Inspected [`coblang_syntax::ast::AbbrevRhs`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_abbrev_rhs_qualified_drefs(
    rhs: &coblang_syntax::ast::AbbrevRhs,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    match rhs {
        coblang_syntax::ast::AbbrevRhs::Leaf { object, .. } => {
            collect_expr_qualified_drefs(object, interner, out);
        }
        coblang_syntax::ast::AbbrevRhs::Binary { lhs, rhs, .. } => {
            collect_abbrev_rhs_qualified_drefs(lhs, interner, out);
            collect_abbrev_rhs_qualified_drefs(rhs, interner, out);
        }
    }
}

/// Walks a [`Condition`] to record qualified [`DataRef`] site names.
///
/// # Arguments
///
/// * `cond` - Inspected [`Condition`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_cond_qualified_drefs(
    cond: &Condition,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    match cond {
        Condition::Relation { subject, rhs, .. } => {
            collect_expr_qualified_drefs(subject, interner, out);
            collect_abbrev_rhs_qualified_drefs(rhs, interner, out);
        }
        Condition::ClassCheck { subject, .. } | Condition::SignCheck { subject, .. } => {
            collect_expr_qualified_drefs(subject, interner, out);
        }
        Condition::ConditionRef(dref) | Condition::OmittedCheck { target: dref, .. } => {
            record_dref_qualified(dref, interner, out);
        }
        Condition::Not { inner, .. } => collect_cond_qualified_drefs(inner, interner, out),
        Condition::And { lhs, rhs, .. }
        | Condition::Xor { lhs, rhs, .. }
        | Condition::Or { lhs, rhs, .. } => {
            collect_cond_qualified_drefs(lhs, interner, out);
            collect_cond_qualified_drefs(rhs, interner, out);
        }
        Condition::BooleanConst { .. } => {}
    }
}

/// Walks a [`PerformControl`] header to record qualified [`DataRef`] site names.
///
/// # Arguments
///
/// * `ctrl` - Inspected [`PerformControl`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_perform_ctrl_qualified_drefs(
    ctrl: &PerformControl,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    match ctrl {
        PerformControl::Once => {}
        PerformControl::Times(e) => collect_expr_qualified_drefs(e, interner, out),
        PerformControl::Until { condition, .. } => {
            collect_cond_qualified_drefs(condition, interner, out);
        }
        PerformControl::Varying { clauses, .. } => {
            for cl in clauses {
                record_dref_qualified(&cl.counter, interner, out);
                collect_expr_qualified_drefs(&cl.from, interner, out);
                collect_expr_qualified_drefs(&cl.by, interner, out);
                collect_cond_qualified_drefs(&cl.until, interner, out);
            }
        }
    }
}

/// Walks a [`Stmt`] to record qualified [`DataRef`] site names across expressions and targets.
///
/// # Arguments
///
/// * `stmt` - Inspected [`Stmt`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_stmt_qualified_drefs(
    stmt: &Stmt,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    match stmt {
        Stmt::Move {
            source, targets, ..
        } => {
            collect_expr_qualified_drefs(source, interner, out);
            for t in targets {
                record_dref_qualified(t, interner, out);
            }
        }
        Stmt::Add {
            operands,
            to_giving_mid,
            to_targets,
            giving_targets,
            size_error,
            ..
        } => {
            for op in operands {
                collect_expr_qualified_drefs(op, interner, out);
            }
            if let Some(m) = to_giving_mid {
                collect_expr_qualified_drefs(m, interner, out);
            }
            for rt in to_targets.iter().chain(giving_targets.iter()) {
                record_dref_qualified(&rt.target, interner, out);
            }
            collect_size_error_qualified_drefs(size_error, interner, out);
        }
        Stmt::Subtract {
            subtrahends,
            from_giving_minuend,
            from_targets,
            giving_targets,
            size_error,
            ..
        } => {
            for op in subtrahends {
                collect_expr_qualified_drefs(op, interner, out);
            }
            if let Some(m) = from_giving_minuend {
                collect_expr_qualified_drefs(m, interner, out);
            }
            for rt in from_targets.iter().chain(giving_targets.iter()) {
                record_dref_qualified(&rt.target, interner, out);
            }
            collect_size_error_qualified_drefs(size_error, interner, out);
        }
        Stmt::Multiply {
            lhs,
            rhs,
            by_targets,
            giving_targets,
            size_error,
            ..
        } => {
            collect_expr_qualified_drefs(lhs, interner, out);
            if let Some(r) = rhs {
                collect_expr_qualified_drefs(r, interner, out);
            }
            for rt in by_targets.iter().chain(giving_targets.iter()) {
                record_dref_qualified(&rt.target, interner, out);
            }
            collect_size_error_qualified_drefs(size_error, interner, out);
        }
        Stmt::Divide {
            lhs,
            rhs,
            into_targets,
            giving_targets,
            remainder,
            size_error,
            ..
        } => {
            collect_expr_qualified_drefs(lhs, interner, out);
            if let Some(r) = rhs {
                collect_expr_qualified_drefs(r, interner, out);
            }
            for rt in into_targets.iter().chain(giving_targets.iter()) {
                record_dref_qualified(&rt.target, interner, out);
            }
            if let Some(rem) = remainder {
                record_dref_qualified(rem, interner, out);
            }
            collect_size_error_qualified_drefs(size_error, interner, out);
        }
        Stmt::Compute {
            targets,
            expr,
            size_error,
            ..
        } => {
            for rt in targets {
                record_dref_qualified(&rt.target, interner, out);
            }
            collect_expr_qualified_drefs(expr, interner, out);
            collect_size_error_qualified_drefs(size_error, interner, out);
        }
        other => collect_non_arith_stmt_qualified_drefs(other, interner, out),
    }
}

/// Walks `ON SIZE ERROR` and `NOT ON SIZE ERROR` handler statements to record qualified [`DataRef`] site names.
///
/// # Arguments
///
/// * `size_error` - AST [`coblang_syntax::ast::SizeErrorHandlers`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_size_error_qualified_drefs(
    size_error: &coblang_syntax::ast::SizeErrorHandlers,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    for s in size_error
        .on_size_error
        .iter()
        .chain(size_error.not_on_size_error.iter())
    {
        collect_stmt_qualified_drefs(s, interner, out);
    }
}

/// Walks non-arithmetic [`Stmt`] variants (`DISPLAY`, `ACCEPT`, `INITIALIZE`, `IF`, `PERFORM`, `EVALUATE`, `CALL`) for qualified [`DataRef`] site names.
///
/// # Arguments
///
/// * `stmt` - Inspected [`Stmt`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
/// * `out` - Output `(file_id, start_offset) -> qualified_name` map.
pub(super) fn collect_non_arith_stmt_qualified_drefs(
    stmt: &Stmt,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<(FileId, u32), String>,
) {
    match stmt {
        Stmt::Display { operands, .. } => {
            for op in operands {
                collect_expr_qualified_drefs(op, interner, out);
            }
        }
        Stmt::Accept { target, .. } => record_dref_qualified(target, interner, out),
        Stmt::Initialize { targets, .. } => {
            for t in targets {
                record_dref_qualified(t, interner, out);
            }
        }
        Stmt::If {
            condition,
            then_body,
            else_body,
            ..
        } => {
            collect_cond_qualified_drefs(condition, interner, out);
            for s in then_body.iter().chain(else_body.iter()) {
                collect_stmt_qualified_drefs(s, interner, out);
            }
        }
        Stmt::PerformInline { control, body, .. } => {
            collect_perform_ctrl_qualified_drefs(control, interner, out);
            for s in body {
                collect_stmt_qualified_drefs(s, interner, out);
            }
        }
        Stmt::PerformOutofLine { control, .. } => {
            collect_perform_ctrl_qualified_drefs(control, interner, out);
        }
        Stmt::Evaluate {
            branches,
            when_other,
            ..
        } => {
            for br in branches {
                for s in &br.body {
                    collect_stmt_qualified_drefs(s, interner, out);
                }
            }
            for s in when_other {
                collect_stmt_qualified_drefs(s, interner, out);
            }
        }
        Stmt::Call { handlers, .. } => {
            for s in handlers.on_event.iter().chain(handlers.not_on_event.iter()) {
                collect_stmt_qualified_drefs(s, interner, out);
            }
        }
        _ => {}
    }
}

/// Collects monitored read and write [`HirPlace`] accesses on a single top-level [`HirStmt`].
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Output `(HirPlace, name, section)` vector for `AllReferences` reads.
/// * `writes` - Output `(HirPlace, name, section)` vector for `WriteOnly` / `AllReferences` writes.
pub(super) fn collect_stmt_data_hooks(
    stmt: &HirStmt,
    plan: &UnitDebugInstrumentationPlan,
    reads: &mut Vec<(HirPlace, String, HirDeclRef)>,
    writes: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    if plan.data_hooks.is_empty() {
        return;
    }
    match stmt {
        HirStmt::Move { src, dst, .. } => {
            collect_expr_reads(src, plan, reads);
            check_place_hook(dst, PlaceAccessKind::WriteAccess, plan, reads, writes);
        }
        HirStmt::AssignArith { expr, targets, .. } => {
            collect_expr_reads(expr, plan, reads);
            for (dst, _) in targets {
                check_place_hook(dst, PlaceAccessKind::WriteAccess, plan, reads, writes);
            }
        }
        HirStmt::DivideRemainder(spec) => {
            collect_expr_reads(&spec.dividend, plan, reads);
            collect_expr_reads(&spec.divisor, plan, reads);
            check_place_hook(
                &spec.quotient.0,
                PlaceAccessKind::WriteAccess,
                plan,
                reads,
                writes,
            );
            check_place_hook(
                &spec.remainder,
                PlaceAccessKind::WriteAccess,
                plan,
                reads,
                writes,
            );
        }
        HirStmt::Display { operands, .. } | HirStmt::DisplayGuarded { operands, .. } => {
            for op in operands {
                collect_expr_reads(op, plan, reads);
            }
        }
        HirStmt::Accept(spec) => {
            if let coblang_hir::HirAcceptTarget::Place(pl) = &spec.target {
                check_place_hook(pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
            }
        }
        HirStmt::If { cond, .. } => {
            collect_cond_reads(cond, plan, reads);
        }
        HirStmt::Jump {
            depending_on: Some(dep_expr),
            ..
        } => {
            collect_expr_reads(dep_expr, plan, reads);
        }
        HirStmt::Initialize { targets, .. } => {
            for dst in targets {
                check_place_hook(dst, PlaceAccessKind::WriteAccess, plan, reads, writes);
            }
        }
        HirStmt::Inspect(spec) => match &spec.action {
            coblang_hir::HirInspectAction::TallyAndReplace {
                counters, replaces, ..
            } => {
                check_place_hook(
                    &spec.target,
                    if replaces.is_empty() {
                        PlaceAccessKind::ReadAccess
                    } else {
                        PlaceAccessKind::WriteAccess
                    },
                    plan,
                    reads,
                    writes,
                );
                for c in counters {
                    check_place_hook(c, PlaceAccessKind::WriteAccess, plan, reads, writes);
                }
            }
            coblang_hir::HirInspectAction::Converting(_) => {
                check_place_hook(
                    &spec.target,
                    PlaceAccessKind::WriteAccess,
                    plan,
                    reads,
                    writes,
                );
            }
        },
        other => collect_compound_stmt_data_hooks(other, plan, reads, writes),
    }
}
