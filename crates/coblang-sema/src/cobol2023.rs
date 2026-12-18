//! Semantic validation and HIR lowering for ISO-2023 features.

use std::collections::BTreeSet;

use coblang_common::{ByteOffset, LevelNumber, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirAsyncBinding, HirAsyncCallStmt, HirAsyncPerformStmt,
    HirAsyncWaitStmt, HirConnectorKind, HirConstValue, HirExpr, HirM20Stmt, HirMcsConvAction,
    HirMcsReceiveStmt, HirMcsSendStmt, HirMcsWaitMode, HirParagraph, HirPlace, HirStmt,
    HirStorageSection, HirTxEnrollScopeStmt,
};
use coblang_syntax::ast::{
    AsyncCallStmtAst, AsyncPerformStmtAst, AsyncPerformTargetAst, AsyncTargetAst, AsyncWaitStmtAst,
    Cobol2023StmtAst, DataRef, EnvironmentDivision, McsConvActionAst, McsReceiveStmtAst,
    McsSendStmtAst, McsWaitModeAst, PerformControl,
};

use crate::lower_hir::{
    UnitLowerCtx, lower_expr_with_cat, lower_perform_out_of_line, lower_stmt_slice, resolve_place,
};
use crate::symbols::ResolvedSymbol;

/// Dispatches semantic validation and HIR lowering for a [`Cobol2023StmtAst`] node.
///
/// # Arguments
///
/// * `stmt` - Parsed ISO/IEC 1989:2023 AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active unit lowering context.
pub(crate) fn lower_cobol2023_stmt(
    stmt: &Cobol2023StmtAst,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Cobol2023StmtAst::AsyncCall(spec) => lower_async_call_stmt(spec, out, ctx),
        Cobol2023StmtAst::AsyncPerform(spec) => lower_async_perform_stmt(spec, out, ctx),
        Cobol2023StmtAst::AsyncWait(spec) => lower_async_wait_stmt(spec, out, ctx),
        Cobol2023StmtAst::McsSend(spec) => lower_mcs_send_stmt(spec, out, ctx),
        Cobol2023StmtAst::McsReceive(spec) => lower_mcs_receive_stmt(spec, out, ctx),
    }
}

/// Resolves and validates an `ASYNC-HANDLE` [`DataRef`] target, emitting `E0008TypeMismatch` when not `USAGE ASYNC-HANDLE`.
///
/// # Arguments
///
/// * `dref` - Referenced handle variable.
/// * `ctx` - Active unit lowering context.
fn resolve_async_handle_place(dref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> Option<HirPlace> {
    let pl = resolve_place(dref, ctx)?;
    if !ctx.layout.async_handle_items.contains(&pl.item) {
        let lbl = ctx
            .interner
            .resolve_original(dref.name.base)
            .unwrap_or("handle");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!("'{lbl}' must be declared with `USAGE ASYNC-HANDLE`"),
        ));
        return None;
    }
    Some(pl)
}

/// Lowers an [`AsyncTargetAst`] into [`HirAsyncBinding`].
///
/// # Arguments
///
/// * `target` - Parsed `ASYNC [IN handle | DETACH]` target.
/// * `ctx` - Active unit lowering context.
fn lower_async_binding(target: &AsyncTargetAst, ctx: &mut UnitLowerCtx<'_>) -> HirAsyncBinding {
    match target {
        AsyncTargetAst::Detached => HirAsyncBinding::Detached,
        AsyncTargetAst::Handle(dref) => resolve_async_handle_place(dref, ctx)
            .map_or(HirAsyncBinding::Detached, HirAsyncBinding::Handle),
    }
}

/// Validates and lowers `CALL ... ASYNC` into [`HirM20Stmt::AsyncCall`].
///
/// # Arguments
///
/// * `spec` - Parsed [`AsyncCallStmtAst`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active unit lowering context.
fn lower_async_call_stmt(
    spec: &AsyncCallStmtAst,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let binding = lower_async_binding(&spec.target, ctx);
    let mut call_box = crate::m11_pointers::build_m11_call_spec(
        (&spec.callee, &spec.args, &spec.returning),
        &spec.handlers,
        spec.span,
        ctx,
    );
    snapshot_async_call_value_args(&mut call_box, spec.span, out, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::AsyncCall(Box::new(
        HirAsyncCallStmt {
            call: call_box,
            binding,
            span: spec.span,
        },
    )))));
}

/// Snapshots mutable `BY CONTENT` and `BY VALUE` place arguments into dedicated Working-Storage scratch items
/// synchronously before `CALL ... ASYNC` spawns the worker task.
///
/// # Arguments
///
/// * `call` - Mutable [`coblang_hir::HirCallSpec`].
/// * `span` - Call-site span.
/// * `out` - Output [`HirStmt`] accumulator receiving synchronous snapshot `MOVE`s.
/// * `ctx` - Active unit lowering context.
fn snapshot_async_call_value_args(
    call: &mut coblang_hir::HirCallSpec,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for arg in &mut call.args {
        let (coblang_hir::HirCallArg::ByContent(expr) | coblang_hir::HirCallArg::ByValue(expr)) =
            arg
        else {
            continue;
        };
        let HirExpr::Place(src_pl) = expr else {
            continue;
        };
        let item_id =
            coblang_common::DataItemId::new(u32::try_from(ctx.layout.items.len()).unwrap_or(0));
        let ty = src_pl.effective_ty.clone();
        let bsz = ty.static_byte_size().max(1);
        ctx.layout.items.push(coblang_hir::HirDataItem {
            id: item_id,
            scope: ctx.scope,
            name: None,
            level: LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: HirStorageSection::WorkingStorage,
            ty: ty.clone(),
            byte_offset: ByteOffset::ZERO,
            total_byte_size: bsz,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span,
        });
        let scratch_pl = HirPlace {
            item: item_id,
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: ty,
            check_mask: ExceptionCheckMask::NONE,
            span,
        };
        out.push(HirStmt::Move {
            src: HirExpr::Place(src_pl.clone()),
            dst: scratch_pl.clone(),
            span,
        });
        *expr = HirExpr::Place(scratch_pl);
    }
}

/// Validates and lowers `PERFORM ... ASYNC` into [`HirM20Stmt::AsyncPerform`].
///
/// # Arguments
///
/// * `spec` - Parsed [`AsyncPerformStmtAst`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active unit lowering context.
fn lower_async_perform_stmt(
    spec: &AsyncPerformStmtAst,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let binding = lower_async_binding(&spec.target, ctx);
    let body = match &spec.body {
        AsyncPerformTargetAst::Inline { body } => lower_ast_block(body, ctx),
        AsyncPerformTargetAst::OutOfLine { start, thru } => {
            let mut range_stmts = Vec::new();
            lower_perform_out_of_line(
                start,
                thru.as_ref(),
                &PerformControl::Once,
                spec.span,
                &mut range_stmts,
                ctx,
            );
            range_stmts
        }
    };
    out.push(HirStmt::M20(Box::new(HirM20Stmt::AsyncPerform(Box::new(
        HirAsyncPerformStmt {
            body,
            binding,
            span: spec.span,
        },
    )))));
}

/// Validates and lowers `WAIT FOR handle-1 ...` into [`HirM20Stmt::AsyncWait`].
///
/// # Arguments
///
/// * `spec` - Parsed [`AsyncWaitStmtAst`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active unit lowering context.
fn lower_async_wait_stmt(
    spec: &AsyncWaitStmtAst,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if spec.handles.is_empty() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(spec.span),
            String::from("`WAIT FOR` requires at least one `ASYNC-HANDLE` operand"),
        ));
    }
    let mut handles = Vec::with_capacity(spec.handles.len());
    for h_ref in &spec.handles {
        if let Some(pl) = resolve_async_handle_place(h_ref, ctx) {
            handles.push(pl);
        }
    }
    let count_into = spec.count_into.as_ref().and_then(|dref| {
        let pl = resolve_place(dref, ctx)?;
        if pl.effective_ty.category() != DataCategory::Numeric {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("`WAIT ... COUNT IN` target must be numeric"),
            ));
        }
        Some(pl)
    });
    let completed_into = spec
        .completed_into
        .as_ref()
        .and_then(|dref| resolve_place(dref, ctx));
    let on_exception = lower_ast_block(&spec.handlers.on_event, ctx);
    let not_on_exception = lower_ast_block(&spec.handlers.not_on_event, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::AsyncWait(Box::new(
        HirAsyncWaitStmt {
            handles,
            count_into,
            completed_into,
            on_exception,
            not_on_exception,
            span: spec.span,
        },
    )))));
}

/// Lowers an AST statement slice into a newly allocated `Vec<HirStmt>`.
///
/// # Arguments
///
/// * `stmts` - AST statement slice.
/// * `ctx` - Active unit lowering context.
fn lower_ast_block(
    stmts: &[coblang_syntax::ast::Stmt],
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    lower_stmt_slice(stmts, &mut out, ctx);
    out
}

/// Maps [`McsConvActionAst`] to [`HirMcsConvAction`].
///
/// # Arguments
///
/// * `act` - AST conversation action.
const fn map_mcs_conv_action(act: McsConvActionAst) -> HirMcsConvAction {
    match act {
        McsConvActionAst::None => HirMcsConvAction::None,
        McsConvActionAst::Keeping => HirMcsConvAction::Keeping,
        McsConvActionAst::Ending => HirMcsConvAction::Ending,
    }
}

/// Lowers [`McsWaitModeAst`] into [`HirMcsWaitMode`].
///
/// # Arguments
///
/// * `wm` - AST wait mode.
/// * `ctx` - Active unit lowering context.
fn lower_mcs_wait_mode(wm: &McsWaitModeAst, ctx: &mut UnitLowerCtx<'_>) -> HirMcsWaitMode {
    match wm {
        McsWaitModeAst::NoWait => HirMcsWaitMode::NoWait,
        McsWaitModeAst::WaitDefault => HirMcsWaitMode::WaitDefault,
        McsWaitModeAst::WaitSeconds(expr) => {
            HirMcsWaitMode::WaitSeconds(lower_expr_with_cat(expr, ctx).0)
        }
    }
}

/// Validates and lowers ISO/IEC 1989:2023 MCS `SEND` into [`HirM20Stmt::McsSend`].
///
/// # Arguments
///
/// * `spec` - Parsed [`McsSendStmtAst`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active unit lowering context.
fn lower_mcs_send_stmt(spec: &McsSendStmtAst, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    if spec.destination.is_none() && spec.conversation.is_none() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(spec.span),
            String::from("MCS `SEND` requires `TO destination` or `CONVERSATION handle`"),
        ));
    }
    let destination = spec
        .destination
        .as_ref()
        .map(|e| lower_expr_with_cat(e, ctx).0);
    let source = if let Some(e) = spec.source.as_ref() {
        lower_expr_with_cat(e, ctx).0
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(spec.span),
            String::from("MCS `SEND` requires `FROM payload`"),
        ));
        HirExpr::Const {
            value: HirConstValue::Bytes(Vec::new()),
            span: spec.span,
        }
    };
    let conversation = spec
        .conversation
        .as_ref()
        .and_then(|dref| resolve_place(dref, ctx));
    let wait_mode = lower_mcs_wait_mode(&spec.wait_mode, ctx);
    let on_exception = lower_ast_block(&spec.handlers.on_event, ctx);
    let not_on_exception = lower_ast_block(&spec.handlers.not_on_event, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::McsSend(Box::new(
        HirMcsSendStmt {
            destination,
            source,
            conversation,
            conv_action: map_mcs_conv_action(spec.conv_action),
            wait_mode,
            on_exception,
            not_on_exception,
            span: spec.span,
        },
    )))));
}

/// Validates and lowers ISO/IEC 1989:2023 MCS `RECEIVE` into [`HirM20Stmt::McsReceive`].
///
/// # Arguments
///
/// * `spec` - Parsed [`McsReceiveStmtAst`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active unit lowering context.
fn lower_mcs_receive_stmt(
    spec: &McsReceiveStmtAst,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if spec.source.is_none() && spec.conversation.is_none() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(spec.span),
            String::from("MCS `RECEIVE` requires `FROM source` or `CONVERSATION handle`"),
        ));
    }
    let source = spec.source.as_ref().map(|e| lower_expr_with_cat(e, ctx).0);
    let Some(dst_ref) = spec.destination.as_ref() else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(spec.span),
            String::from("MCS `RECEIVE` requires `INTO destination`"),
        ));
        return;
    };
    let Some(destination) = resolve_place(dst_ref, ctx) else {
        return;
    };
    let conversation = spec
        .conversation
        .as_ref()
        .and_then(|dref| resolve_place(dref, ctx));
    let wait_mode = lower_mcs_wait_mode(&spec.wait_mode, ctx);
    let on_exception = lower_ast_block(&spec.handlers.on_event, ctx);
    let not_on_exception = lower_ast_block(&spec.handlers.not_on_event, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::McsReceive(Box::new(
        HirMcsReceiveStmt {
            source,
            destination,
            conversation,
            conv_action: map_mcs_conv_action(spec.conv_action),
            wait_mode,
            on_exception,
            not_on_exception,
            span: spec.span,
        },
    )))));
}

/// Prepends [`HirM20Stmt::TxEnrollScope`] to `entry_stmts` when `env_div` declares `I-O-CONTROL. APPLY COMMIT`.
///
/// # Arguments
///
/// * `env_div` - Unit [`EnvironmentDivision`].
/// * `entry_stmts` - Mutable unit entry statement vector.
/// * `ctx` - Active unit lowering context.
pub(crate) fn prepend_optional_apply_commit_scope(
    env_div: &EnvironmentDivision,
    entry_stmts: &mut Vec<HirStmt>,
    ctx: &UnitLowerCtx<'_>,
) {
    let targets = &env_div.input_output.io_control.apply_commit_targets;
    if targets.is_empty() {
        return;
    }
    let span = targets.first().map_or(
        SourceSpan::new(
            coblang_common::FileId::new(0),
            ByteOffset::ZERO,
            coblang_common::ByteLength::ZERO,
            coblang_common::ExpansionId::ROOT,
        ),
        |p| p.1,
    );
    let mut seen = BTreeSet::new();
    let mut file_entries = Vec::new();
    let mut ws_items = Vec::new();
    for &(sym, _) in targets {
        if !seen.insert(sym) {
            continue;
        }
        let Some(resolved) = ctx.symtab.resolve_symbol_silent(ctx.scope, sym, &[]) else {
            continue;
        };
        match resolved {
            ResolvedSymbol::File(fid) => {
                for fc in ctx.files.iter().skip(fid.as_u32() as usize).take(1) {
                    if fc.kind != HirConnectorKind::Sd {
                        let fname = ctx
                            .interner
                            .resolve_original(fc.name)
                            .unwrap_or("")
                            .to_ascii_uppercase();
                        let status_pl = fc
                            .status_item
                            .and_then(|sid| {
                                ctx.layout
                                    .items
                                    .get(sid.as_u32() as usize)
                                    .map(|sit| (sid, sit))
                            })
                            .map(|(sid, sit)| HirPlace {
                                item: sid,
                                static_offset: sit.byte_offset,
                                subscripts: Vec::new(),
                                refmod: None,
                                effective_ty: sit.ty.clone(),
                                check_mask: ExceptionCheckMask::NONE,
                                span,
                            });
                        file_entries.push((fname, status_pl));
                    }
                }
            }
            ResolvedSymbol::DataItem(did) => {
                for item in ctx.layout.items.iter().skip(did.as_u32() as usize).take(1) {
                    if item.section == HirStorageSection::WorkingStorage
                        && item.redefines.is_none()
                        && (item.level == LevelNumber::Hierarchy(1)
                            || item.level == LevelNumber::Independent77)
                    {
                        ws_items.push(HirPlace {
                            item: did,
                            static_offset: item.byte_offset,
                            subscripts: Vec::new(),
                            refmod: None,
                            effective_ty: item.ty.clone(),
                            check_mask: ExceptionCheckMask::NONE,
                            span: item.span,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    entry_stmts.insert(
        0,
        HirStmt::M20(Box::new(HirM20Stmt::TxEnrollScope(Box::new(
            HirTxEnrollScopeStmt {
                file_entries,
                ws_items,
                span,
            },
        )))),
    );
}

/// Expands out-of-line `HirStmt::PerformRange` placeholders inside [`HirM20Stmt::AsyncPerform`] bodies
/// using the unit's lowered `procedures` slice so each async task body is self-contained.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable unit entry statements.
/// * `procedures` - Mutable lowered unit paragraphs.
pub(crate) fn expand_unit_async_performs(
    entry_stmts: &mut [HirStmt],
    procedures: &mut [HirParagraph],
) {
    let snapshot: Vec<Vec<HirStmt>> = procedures.iter().map(|p| p.statements.clone()).collect();
    expand_async_in_block(entry_stmts, &snapshot);
    for para in procedures {
        expand_async_in_block(&mut para.statements, &snapshot);
    }
}

/// Recursively expands out-of-line `AsyncPerform` bodies inside `stmts`.
///
/// # Arguments
///
/// * `stmts` - Mutable statement slice.
/// * `para_bodies` - Snapshot of lowered paragraph statement vectors indexed by `ProcedureId`.
fn expand_async_in_block(stmts: &mut [HirStmt], para_bodies: &[Vec<HirStmt>]) {
    for stmt in stmts {
        match stmt {
            HirStmt::Sentence { body, .. } => expand_async_in_block(body, para_bodies),
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                expand_async_in_block(then_body, para_bodies);
                expand_async_in_block(else_body, para_bodies);
            }
            HirStmt::Loop {
                body, cycle_step, ..
            } => {
                expand_async_in_block(body, para_bodies);
                expand_async_in_block(cycle_step, para_bodies);
            }
            HirStmt::M20(m) => {
                if let HirM20Stmt::AsyncPerform(ap) = m.as_mut()
                    && let [
                        HirStmt::PerformRange {
                            start_proc,
                            end_proc,
                            ..
                        },
                    ] = ap.body.as_slice()
                {
                    let s_idx = start_proc.as_u32() as usize;
                    let e_idx = end_proc.as_u32() as usize;
                    let mut inlined = Vec::new();
                    for body in para_bodies.iter().take(e_idx.saturating_add(1)).skip(s_idx) {
                        inlined.extend(body.iter().cloned());
                    }
                    ap.body = inlined;
                }
            }
            _ => {}
        }
    }
}
