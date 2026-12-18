//! Semantic validation and HIR lowering for the Communications Module.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::SourceSpan;
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    HirCommCd, HirCommDirection, HirCommEndpointMode, HirCommInitialMode, HirCommReceiveUnit,
    HirCommSendIndicator, HirCommStmt, HirCommToggleAction, HirPlace, HirStmt,
};
use coblang_syntax::ast::{
    CommAdvancingTargetAst, CommDirectionAst, CommEndpointMode, CommReceiveUnit,
    CommSendIndicatorAst, CommStmtAst, CommToggleAction, DataRef,
};

use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat, lower_stmt_slice, resolve_place};

/// Converts an AST [`CommDirectionAst`] into `(HirCommDirection, HirCommInitialMode, dest_occurs)`.
///
/// # Arguments
///
/// * `dir` - Parsed `CD` direction and multiplicity metadata.
#[must_use]
pub const fn map_comm_cd_direction(
    dir: CommDirectionAst,
) -> (HirCommDirection, HirCommInitialMode, u32) {
    match dir {
        CommDirectionAst::Input { initial } => (
            HirCommDirection::Input,
            if initial.is_initial() {
                HirCommInitialMode::Initial
            } else {
                HirCommInitialMode::Standard
            },
            1,
        ),
        CommDirectionAst::Output { dest_occurs } => (
            HirCommDirection::Output,
            HirCommInitialMode::Standard,
            if dest_occurs == 0 { 1 } else { dest_occurs },
        ),
        CommDirectionAst::Io { initial } => (
            HirCommDirection::Io,
            if initial.is_initial() {
                HirCommInitialMode::Initial
            } else {
                HirCommInitialMode::Standard
            },
            1,
        ),
    }
}

/// Lowers a Procedure Division [`CommStmtAst`] into [`HirStmt::Comm`].
///
/// # Arguments
///
/// * `stmt` - Parsed Communications Module statement AST.
/// * `out` - Output HIR statement vector.
/// * `ctx` - Active unit lowering context.
pub(crate) fn lower_comm_stmt(
    stmt: &CommStmtAst,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        CommStmtAst::EnableDisable {
            action,
            mode,
            cd_ref,
            key,
            span,
        } => {
            let Some((cd, cd_place)) = resolve_cd_descriptor(cd_ref, *span, ctx) else {
                return;
            };
            let key_hir = key.as_ref().map(|e| lower_expr_with_cat(e, ctx).0);
            out.push(HirStmt::Comm(Box::new(HirCommStmt::EnableDisable {
                action: match action {
                    CommToggleAction::Enable => HirCommToggleAction::Enable,
                    CommToggleAction::Disable => HirCommToggleAction::Disable,
                },
                mode: match mode {
                    CommEndpointMode::InputQueue => HirCommEndpointMode::InputQueue,
                    CommEndpointMode::InputTerminal => HirCommEndpointMode::InputTerminal,
                    CommEndpointMode::IoTerminal => HirCommEndpointMode::IoTerminal,
                    CommEndpointMode::OutputDestination => HirCommEndpointMode::OutputDestination,
                },
                cd,
                cd_place,
                key: key_hir,
                span: *span,
            })));
        }
        CommStmtAst::Send {
            cd_ref,
            from,
            indicator,
            advancing,
            span,
            ..
        } => lower_comm_send_stmt(
            cd_ref,
            from.as_ref(),
            indicator.as_ref(),
            advancing.as_deref(),
            *span,
            out,
            ctx,
        ),
        CommStmtAst::Receive {
            cd_ref,
            unit,
            into,
            no_data,
            with_data,
            span,
        } => lower_comm_receive_stmt(cd_ref, *unit, into, (no_data, with_data), *span, out, ctx),
        CommStmtAst::Purge { cd_ref, span } => {
            if let Some((cd, cd_place)) = resolve_cd_descriptor(cd_ref, *span, ctx) {
                out.push(HirStmt::Comm(Box::new(HirCommStmt::Purge {
                    cd,
                    cd_place,
                    span: *span,
                })));
            }
        }
        CommStmtAst::AcceptCount { cd_ref, span } => {
            if let Some((cd, cd_place)) = resolve_cd_descriptor(cd_ref, *span, ctx) {
                out.push(HirStmt::Comm(Box::new(HirCommStmt::AcceptCount {
                    cd,
                    cd_place,
                    span: *span,
                })));
            }
        }
    }
}

/// Lowers `CommStmtAst::Send` into `HirCommStmt::Send`.
///
/// # Arguments
///
/// * `cd_ref` - Referenced `OUTPUT` or `I-O` `CD`.
/// * `from` - Optional `FROM` payload expression.
/// * `indicator` - `WITH` delimiter specification.
/// * `advancing` - Optional `BEFORE/AFTER ADVANCING` clause.
/// * `span` - Statement source span.
/// * `out` - Output HIR statement vector.
/// * `ctx` - Active unit lowering context.
fn lower_comm_send_stmt(
    cd_ref: &DataRef,
    from: Option<&coblang_syntax::ast::Expr>,
    indicator: &CommSendIndicatorAst,
    advancing: Option<&coblang_syntax::ast::CommAdvancingAst>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some((cd, cd_place)) = resolve_cd_descriptor(cd_ref, span, ctx) else {
        return;
    };
    let from_hir = from.map(|e| lower_expr_with_cat(e, ctx).0);
    let ind_hir = match indicator {
        CommSendIndicatorAst::None => HirCommSendIndicator::None,
        CommSendIndicatorAst::Esi => HirCommSendIndicator::Esi,
        CommSendIndicatorAst::Emi => HirCommSendIndicator::Emi,
        CommSendIndicatorAst::Egi => HirCommSendIndicator::Egi,
        CommSendIndicatorAst::Dynamic(e) => {
            HirCommSendIndicator::Dynamic(lower_expr_with_cat(e, ctx).0)
        }
    };
    let adv_hir = advancing.and_then(|adv| match &adv.target {
        CommAdvancingTargetAst::Page => None,
        CommAdvancingTargetAst::Lines(e) => Some(lower_expr_with_cat(e, ctx).0),
    });
    out.push(HirStmt::Comm(Box::new(HirCommStmt::Send {
        cd,
        cd_place,
        from: from_hir,
        indicator: ind_hir,
        advancing_lines: adv_hir,
        span,
    })));
}

/// Lowers `CommStmtAst::Receive` into `HirCommStmt::Receive`.
///
/// # Arguments
///
/// * `cd_ref` - Referenced `INPUT` or `I-O` `CD`.
/// * `unit` - `MESSAGE` vs `SEGMENT` granularity.
/// * `into` - Target receiving area `DataRef`.
/// * `branches` - `(no_data, with_data)` statement slices.
/// * `span` - Statement source span.
/// * `out` - Output HIR statement vector.
/// * `ctx` - Active unit lowering context.
fn lower_comm_receive_stmt(
    cd_ref: &DataRef,
    unit: CommReceiveUnit,
    into: &DataRef,
    branches: (&[coblang_syntax::ast::Stmt], &[coblang_syntax::ast::Stmt]),
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some((cd, cd_place)) = resolve_cd_descriptor(cd_ref, span, ctx) else {
        return;
    };
    let Some(into_place) = resolve_place(into, ctx) else {
        return;
    };
    let mut no_data_hir = Vec::new();
    lower_stmt_slice(branches.0, &mut no_data_hir, ctx);
    let mut with_data_hir = Vec::new();
    lower_stmt_slice(branches.1, &mut with_data_hir, ctx);
    out.push(HirStmt::Comm(Box::new(HirCommStmt::Receive {
        cd,
        cd_place,
        unit: match unit {
            CommReceiveUnit::Message => HirCommReceiveUnit::Message,
            CommReceiveUnit::Segment => HirCommReceiveUnit::Segment,
        },
        into: into_place,
        no_data: no_data_hir,
        with_data: with_data_hir,
        span,
    })));
}

/// Resolves `cd_ref` to its declared [`HirCommCd`] and storage [`HirPlace`], diagnosing non-`CD` symbols.
///
/// # Arguments
///
/// * `cd_ref` - Candidate `CD` reference.
/// * `span` - Statement span for error diagnostics.
/// * `ctx` - Active unit lowering context.
fn resolve_cd_descriptor(
    cd_ref: &DataRef,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirCommCd, HirPlace)> {
    let place = resolve_place(cd_ref, ctx)?;
    if let Some(cd) = ctx
        .layout
        .comm_cds
        .iter()
        .copied()
        .find(|c| c.cd_item == place.item)
    {
        Some((cd, place))
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            String::from("referenced item is not a COMMUNICATION SECTION CD"),
        ));
        None
    }
}
