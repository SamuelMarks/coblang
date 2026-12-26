//! Cohesive `declaratives` submodule for `m13_exceptions`.

use super::arith_and_bounds_ec::stmt_primary_span;
use super::raise_resume::{
    collect_cond_perform_hooks, collect_stmt_data_hooks, instrument_file_or_plain_debug_stmt,
    make_place_debug_trace,
};
use super::{
    Cobol2023DbgOdoSpec, Cobol2023OdoTailArgs, UnitDebugFeatureFlags, UnitDebugInstrumentationPlan,
};
use crate::lower_hir::UnitLowerCtx;
use crate::symbols::ResolvedSymbol;
use coblang_common::{
    ByteOffset, DataItemId, LevelNumber, ProcedureId, ProgramUnitId, ScaleFactor, SourceSpan,
};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    BinaryEndianness, DataCategory, DynamicOdoPresence, ExceptionCheckMask, HirConstValue,
    HirDataItem, HirDebugContents, HirDebugTraceStmt, HirDecimalSign, HirDeclRef, HirExpr,
    HirFigurative, HirOccursDim, HirParagraph, HirPlace, HirRounding, HirStmt, HirStorageSection,
    HirType, JustifiedSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::Expr;
use std::collections::BTreeSet;

/// Appends the `OCCURS 1 TO 76 DEPENDING ON` byte element and `77` ODO counter for `Cobol2023` `DEBUG-ITEM`.
///
/// # Arguments
///
/// * `items` - Unit `HirDataItem` arena.
/// * `args` - [`Cobol2023OdoTailArgs`] layout metadata.
pub(super) fn push_cobol2023_debug_odo_tail(
    items: &mut Vec<HirDataItem>,
    args: Cobol2023OdoTailArgs,
) {
    let odo_ty = HirType::BinaryInt {
        digits: coblang_common::DigitCount::try_new(4).unwrap_or(coblang_common::DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Unsigned,
        byte_width: 4,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    items.push(HirDataItem {
        id: args.elem_id,
        scope: args.scope,
        name: None,
        level: LevelNumber::parse(3).unwrap_or(LevelNumber::Independent77),
        parent: Some(args.new_contents_id),
        children: Vec::new(),
        section: args.root_sec,
        ty: HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        },
        byte_offset: ByteOffset::new(56),
        total_byte_size: 76,
        dimensions: vec![HirOccursDim {
            min: 1,
            max: 76,
            element_byte_stride: 1,
            depending_on: Some(args.odo_id),
            keys: Vec::new(),
            indexed_by: Vec::new(),
        }],
        redefines: None,
        strong_typedef: None,
        initial_value: Some(HirConstValue::Figurative(HirFigurative::Space)),
        span: args.root_span,
    });
    items.push(HirDataItem {
        id: args.odo_id,
        scope: args.scope,
        name: None,
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: odo_ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 4,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: Some(HirConstValue::Decimal {
            text: args.sym_75,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        }),
        span: args.root_span,
    });
}

/// Evaluates `obj_expr`, verifies `DataCategory::ObjectReference`, and stores it into `EXCEPTION-OBJECT`.
///
/// # Arguments
///
/// * `obj_expr` - Raised exception object AST [`Expr`].
/// * `span` - Enclosing `RAISE` statement span.
/// * `out` - Output [`HirStmt`] vector.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn emit_raise_exception_object(
    obj_expr: &Expr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (obj_hir, obj_cat) = crate::lower_hir::lower_expr_with_cat(obj_expr, ctx);
    if obj_cat != DataCategory::ObjectReference {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(obj_expr.span()),
            String::from("RAISE operand must be an EC-* exception name or OBJECT REFERENCE"),
        ));
    }
    if let Some(exc_pl) = resolve_exception_object_reg_place(span, ctx) {
        out.push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
            Box::new((exc_pl, obj_hir, span)),
        ))));
    }
}

/// Resolves the built-in `EXCEPTION-OBJECT` special register [`HirPlace`] in `ctx`.
///
/// # Arguments
///
/// * `span` - Statement span.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn resolve_exception_object_reg_place(
    span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> Option<HirPlace> {
    let reg_sym = ctx.builtins_get("EXCEPTION-OBJECT");
    let ResolvedSymbol::DataItem(id) = ctx.symtab.resolve_symbol_silent(ctx.scope, reg_sym, &[])?
    else {
        return None;
    };
    ctx.layout
        .items
        .get(id.as_u32() as usize)
        .map(|it| HirPlace {
            item: it.id,
            static_offset: it.byte_offset,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: it.ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span,
        })
}

/// Injects `__M13_RT__:SEC_EXIT:<sec_end_pid>` runtime guards for `-fsection-exit-check` and `-fimplicit-goback-check`.
///
/// # Arguments
///
/// * `entry_stmts` - Top-level entry statement block.
/// * `procedures` - Lowered [`HirParagraph`] slice.
/// * `normal_proc_cnt` - Count of non-declarative procedures.
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
pub(super) fn apply_flow_check_instrumentation(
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
    if plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::SECTION_EXIT_CHECK)
    {
        let mut active_sec: Option<(String, u32)> = None;
        for para in procedures.iter_mut().take(normal_proc_cnt as usize) {
            if para.kind == coblang_hir::HirProcKind::SectionHeader {
                let sname = plan.proc_names.get(&para.id).cloned().unwrap_or_default();
                active_sec = Some((sname, para.section_end.as_u32()));
            }
            if let Some((ref sname, sec_end_u32)) = active_sec {
                para.statements = inject_section_exit_guard_block(
                    std::mem::take(&mut para.statements),
                    sname,
                    sec_end_u32,
                    dummy_decl,
                );
            }
        }
    }

    if plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::IMPLICIT_GOBACK_CHECK)
    {
        if normal_proc_cnt == 0 {
            if let Some(last_sp) = entry_stmts.last().map(last_leaf_stmt_span) {
                entry_stmts.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                    section: dummy_decl,
                    line_text: String::from("__M13_RT__:IMP_GOBACK"),
                    name_text: String::from("PROCEDURE DIVISION"),
                    subscripts: Vec::new(),
                    contents: HirDebugContents::Spaces,
                    span: last_sp,
                })));
            }
        } else {
            let last_idx = (normal_proc_cnt - 1) as usize;
            let _ignored = procedures.get_mut(last_idx).map(|last_para| {
                let last_sp = last_para
                    .statements
                    .last()
                    .map_or(last_para.span, last_leaf_stmt_span);
                last_para
                    .statements
                    .push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                        section: dummy_decl,
                        line_text: format!("__M13_RT__:SEC_EXIT:{last_idx}"),
                        name_text: String::from("PROCEDURE DIVISION"),
                        subscripts: Vec::new(),
                        contents: HirDebugContents::Spaces,
                        span: last_sp,
                    })));
            });
        }
    }
}

/// Prepends `__M13_RT__:SEC_EXIT:<sec_end_u32>` before any `HirFlowExitKind::Section` inside `stmts`.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `sec_name` - Enclosing section name.
/// * `sec_end_u32` - Inclusive end `ProcedureId` of the enclosing section.
/// * `dummy_decl` - Placeholder [`HirDeclRef`].
pub(super) fn inject_section_exit_guard_block(
    stmts: Vec<HirStmt>,
    sec_name: &str,
    sec_end_u32: u32,
    dummy_decl: HirDeclRef,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: inject_section_exit_guard_block(body, sec_name, sec_end_u32, dummy_decl),
                    span,
                });
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                out.push(HirStmt::If {
                    cond,
                    then_body: inject_section_exit_guard_block(
                        then_body,
                        sec_name,
                        sec_end_u32,
                        dummy_decl,
                    ),
                    else_body: inject_section_exit_guard_block(
                        else_body,
                        sec_name,
                        sec_end_u32,
                        dummy_decl,
                    ),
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
                    body: inject_section_exit_guard_block(body, sec_name, sec_end_u32, dummy_decl),
                    cycle_step: inject_section_exit_guard_block(
                        cycle_step,
                        sec_name,
                        sec_end_u32,
                        dummy_decl,
                    ),
                    span,
                });
            }
            HirStmt::FlowExit {
                kind: coblang_hir::HirFlowExitKind::ExitSection,
                span,
            } => {
                out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                    section: dummy_decl,
                    line_text: format!("__M13_RT__:SEC_EXIT:{sec_end_u32}"),
                    name_text: String::from(sec_name),
                    subscripts: Vec::new(),
                    contents: HirDebugContents::Spaces,
                    span,
                })));
                out.push(HirStmt::FlowExit {
                    kind: coblang_hir::HirFlowExitKind::ExitSection,
                    span,
                });
            }
            other => out.push(other),
        }
    }
    out
}

/// Formats `HirDebugTraceStmt::line_text` with optional `GnuCOBOL` `"G:"` `COB_SET_DEBUG` prefix.
///
/// # Arguments
///
/// * `raw_line` - Optional explicit line override (`"0"` for blank `START PROGRAM`, `""` for span line).
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
#[must_use]
pub(super) fn format_debug_line_tag(raw_line: &str, plan: &UnitDebugInstrumentationPlan) -> String {
    if plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::GNU_COB_SET_DEBUG_GATE)
    {
        format!("G:{raw_line}")
    } else {
        String::from(raw_line)
    }
}

/// Extracts the deepest leaf statement span inside a `Sentence` wrapper for `FALL THROUGH` attribution.
///
/// # Arguments
///
/// * `stmt` - Candidate [`HirStmt`].
#[must_use]
pub(super) fn last_leaf_stmt_span(stmt: &HirStmt) -> SourceSpan {
    if let HirStmt::Sentence { body, span } = stmt {
        body.last().map_or(*span, last_leaf_stmt_span)
    } else {
        stmt_primary_span(stmt)
    }
}

/// Remaps a single [`HirPlace`] from the pre-layout `DEBUG-ITEM` chain to `spec`'s contiguous ODO items.
///
/// # Arguments
///
/// * `pl` - Mutable [`HirPlace`] to inspect and remap.
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
pub(super) fn remap_cobol2023_dbg_place(pl: &mut HirPlace, spec: &Cobol2023DbgOdoSpec) {
    for (sub_e, _) in &mut pl.subscripts {
        remap_cobol2023_dbg_expr(sub_e, spec);
    }
    if let Some(rm) = &mut pl.refmod {
        remap_cobol2023_dbg_expr(&mut rm.offset, spec);
        if let Some(le) = &mut rm.length {
            remap_cobol2023_dbg_expr(le, spec);
        }
    }
    if let Some(&new_id) = spec.id_remap.get(&pl.item) {
        pl.item = new_id;
        if pl.refmod.is_none() {
            if new_id == spec.new_root_id {
                pl.effective_ty = HirType::Group {
                    static_byte_len: 132,
                    odo_presence: DynamicOdoPresence::HasDynamicOdo,
                };
            } else if new_id == spec.new_contents_id {
                pl.effective_ty = HirType::Group {
                    static_byte_len: 76,
                    odo_presence: DynamicOdoPresence::HasDynamicOdo,
                };
            }
        }
    }
}

/// Recursively remaps `DEBUG-ITEM` [`HirPlace`]s inside `expr`.
///
/// # Arguments
///
/// * `expr` - Mutable [`HirExpr`].
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
pub(super) fn remap_cobol2023_dbg_expr(expr: &mut HirExpr, spec: &Cobol2023DbgOdoSpec) {
    match expr {
        HirExpr::Place(pl) | HirExpr::AddressOf(pl) | HirExpr::LengthOf(pl) => {
            remap_cobol2023_dbg_place(pl, spec);
        }
        HirExpr::Binary { lhs, rhs, .. } => {
            remap_cobol2023_dbg_expr(lhs, spec);
            remap_cobol2023_dbg_expr(rhs, spec);
        }
        HirExpr::Neg(inner) => remap_cobol2023_dbg_expr(inner, spec),
        HirExpr::M12Call(call) => {
            for arg in &mut call.args {
                if let coblang_hir::HirM12Arg::Expr(e) = arg {
                    remap_cobol2023_dbg_expr(e, spec);
                } else if let coblang_hir::HirM12Arg::TableSlice(ts) = arg {
                    remap_cobol2023_dbg_place(&mut ts.base_place, spec);
                }
            }
        }
        _ => {}
    }
}

/// Recursively remaps `DEBUG-ITEM` [`HirPlace`]s inside `cond`.
///
/// # Arguments
///
/// * `cond` - Mutable [`coblang_hir::HirCondition`].
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
pub(super) fn remap_cobol2023_dbg_cond(
    cond: &mut coblang_hir::HirCondition,
    spec: &Cobol2023DbgOdoSpec,
) {
    match cond {
        coblang_hir::HirCondition::Compare { lhs, rhs, .. } => {
            remap_cobol2023_dbg_expr(lhs, spec);
            remap_cobol2023_dbg_expr(rhs, spec);
        }
        coblang_hir::HirCondition::ClassCheck { expr, .. } => {
            remap_cobol2023_dbg_expr(expr, spec);
        }
        coblang_hir::HirCondition::Not(inner) => remap_cobol2023_dbg_cond(inner, spec),
        coblang_hir::HirCondition::And(a, b)
        | coblang_hir::HirCondition::Xor(a, b)
        | coblang_hir::HirCondition::Or(a, b) => {
            remap_cobol2023_dbg_cond(a, spec);
            remap_cobol2023_dbg_cond(b, spec);
        }
        _ => {}
    }
}

/// Remaps standalone `Cobol2023` `DEBUG-ITEM` places and prepends `MOVE 76 TO odo_id` before any
/// `HirStmt::Move` targeting `DEBUG-CONTENTS` or `DEBUG-ITEM`.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
pub(super) fn bump_cobol2023_dbg_odo_block(
    stmts: Vec<HirStmt>,
    spec: &Cobol2023DbgOdoSpec,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: bump_cobol2023_dbg_odo_block(body, spec),
                    span,
                });
            }
            HirStmt::If {
                mut cond,
                then_body,
                else_body,
                span,
            } => {
                remap_cobol2023_dbg_cond(&mut cond, spec);
                out.push(HirStmt::If {
                    cond,
                    then_body: bump_cobol2023_dbg_odo_block(then_body, spec),
                    else_body: bump_cobol2023_dbg_odo_block(else_body, spec),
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
                emit_cobol2023_dbg_loop(
                    (kind, test_before),
                    until,
                    (body, cycle_step),
                    span,
                    spec,
                    &mut out,
                );
            }
            HirStmt::DisplayGuarded {
                mut operands,
                advancing,
                device,
                on_exception,
                not_on_exception,
                span,
            } => {
                remap_cobol2023_dbg_expr_slice(&mut operands, spec);
                out.push(HirStmt::DisplayGuarded {
                    operands,
                    advancing,
                    device,
                    on_exception: bump_cobol2023_dbg_odo_block(on_exception, spec),
                    not_on_exception: bump_cobol2023_dbg_odo_block(not_on_exception, spec),
                    span,
                });
            }
            HirStmt::AssignArith {
                targets,
                expr,
                on_size_error,
                not_on_size_error,
                span,
            } => {
                emit_cobol2023_dbg_assign_arith(
                    targets,
                    expr,
                    (on_size_error, not_on_size_error),
                    span,
                    spec,
                    &mut out,
                );
            }
            other => bump_cobol2023_dbg_leaf_stmt(other, spec, &mut out),
        }
    }
    out
}

/// Remaps leaf [`HirStmt::Display`], [`HirStmt::Initialize`], and [`HirStmt::Move`] statements for `Cobol2023` `DEBUG-ITEM` ODO layout.
///
/// # Arguments
///
/// * `stmt` - Leaf [`HirStmt`].
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn bump_cobol2023_dbg_leaf_stmt(
    stmt: HirStmt,
    spec: &Cobol2023DbgOdoSpec,
    out: &mut Vec<HirStmt>,
) {
    match stmt {
        HirStmt::Display {
            mut operands,
            advancing,
            device,
            span,
        } => {
            remap_cobol2023_dbg_expr_slice(&mut operands, spec);
            out.push(HirStmt::Display {
                operands,
                advancing,
                device,
                span,
            });
        }
        HirStmt::Initialize {
            mut targets,
            filler,
            value_mode,
            mut replacements,
            span,
        } => {
            for tgt in &mut targets {
                remap_cobol2023_dbg_place(tgt, spec);
            }
            for (_, rep_e) in &mut replacements {
                remap_cobol2023_dbg_expr(rep_e, spec);
            }
            out.push(HirStmt::Initialize {
                targets,
                filler,
                value_mode,
                replacements,
                span,
            });
        }
        HirStmt::Move { src, dst, span } => {
            emit_cobol2023_dbg_move_with_odo_bump(src, dst, span, spec, out);
        }
        other => out.push(other),
    }
}

/// Remaps every [`HirExpr`] in `exprs` against `spec`.
///
/// # Arguments
///
/// * `exprs` - Mutable [`HirExpr`] slice.
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
pub(super) fn remap_cobol2023_dbg_expr_slice(exprs: &mut [HirExpr], spec: &Cobol2023DbgOdoSpec) {
    for op in exprs {
        remap_cobol2023_dbg_expr(op, spec);
    }
}

/// Remaps a [`HirStmt::Loop`] for `Cobol2023` `DEBUG-ITEM` ODO layout and appends it to `out`.
///
/// # Arguments
///
/// * `header` - `(HirLoopKind, HirLoopTest)` loop header pair.
/// * `until` - Loop termination [`coblang_hir::HirCondition`].
/// * `blocks` - `(body, cycle_step)` statement blocks.
/// * `span` - Loop [`SourceSpan`].
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_cobol2023_dbg_loop(
    header: (coblang_hir::HirLoopKind, coblang_hir::HirLoopTest),
    mut until: coblang_hir::HirCondition,
    blocks: (Vec<HirStmt>, Vec<HirStmt>),
    span: SourceSpan,
    spec: &Cobol2023DbgOdoSpec,
    out: &mut Vec<HirStmt>,
) {
    let (kind, test_before) = header;
    let (body, cycle_step) = blocks;
    remap_cobol2023_dbg_cond(&mut until, spec);
    out.push(HirStmt::Loop {
        kind,
        test_before,
        until,
        body: bump_cobol2023_dbg_odo_block(body, spec),
        cycle_step: bump_cobol2023_dbg_odo_block(cycle_step, spec),
        span,
    });
}

/// Remaps a [`HirStmt::AssignArith`] for `Cobol2023` `DEBUG-ITEM` ODO layout and appends it to `out`.
///
/// # Arguments
///
/// * `targets` - Target `(HirPlace, HirRounding)` pairs.
/// * `expr` - Arithmetic [`HirExpr`].
/// * `handlers` - `(on_size_error, not_on_size_error)` statement blocks.
/// * `span` - Statement [`SourceSpan`].
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_cobol2023_dbg_assign_arith(
    mut targets: Vec<(HirPlace, HirRounding)>,
    mut expr: HirExpr,
    handlers: (Vec<HirStmt>, Vec<HirStmt>),
    span: SourceSpan,
    spec: &Cobol2023DbgOdoSpec,
    out: &mut Vec<HirStmt>,
) {
    let (on_size_error, not_on_size_error) = handlers;
    remap_cobol2023_dbg_expr(&mut expr, spec);
    for (tgt, _) in &mut targets {
        remap_cobol2023_dbg_place(tgt, spec);
    }
    out.push(HirStmt::AssignArith {
        targets,
        expr,
        on_size_error: bump_cobol2023_dbg_odo_block(on_size_error, spec),
        not_on_size_error: bump_cobol2023_dbg_odo_block(not_on_size_error, spec),
        span,
    });
}

/// Remaps `src` and `dst` for `Cobol2023` `DEBUG-ITEM` ODO layout and prepends `MOVE 76 TO odo_id` when writing `DEBUG-ITEM` / `DEBUG-CONTENTS`.
///
/// # Arguments
///
/// * `src` - Source [`HirExpr`].
/// * `dst` - Destination [`HirPlace`].
/// * `span` - Statement [`SourceSpan`].
/// * `spec` - Contiguous [`Cobol2023DbgOdoSpec`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_cobol2023_dbg_move_with_odo_bump(
    mut src: HirExpr,
    mut dst: HirPlace,
    span: SourceSpan,
    spec: &Cobol2023DbgOdoSpec,
    out: &mut Vec<HirStmt>,
) {
    remap_cobol2023_dbg_expr(&mut src, spec);
    remap_cobol2023_dbg_place(&mut dst, spec);
    if [spec.new_contents_id, spec.new_root_id].contains(&dst.item) {
        let digits =
            coblang_common::DigitCount::try_new(4).unwrap_or(coblang_common::DigitCount::ONE);
        let odo_ty = HirType::BinaryInt {
            digits,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            byte_width: 4,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        out.push(HirStmt::Move {
            src: HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: spec.sym_76,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span,
            },
            dst: HirPlace {
                item: spec.odo_id,
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: odo_ty,
                check_mask: ExceptionCheckMask::NONE,
                span,
            },
            span,
        });
    }
    out.push(HirStmt::Move { src, dst, span });
}

/// Resolves the `(procedure_name, HirDeclRef)` debug hook for `pid` (`proc_hooks` or `all_procedures`).
///
/// # Arguments
///
/// * `pid` - Target [`ProcedureId`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
#[must_use]
pub(super) fn lookup_proc_debug_hook(
    pid: ProcedureId,
    plan: &UnitDebugInstrumentationPlan,
) -> Option<(String, HirDeclRef)> {
    if let Some((nm, sec)) = plan.proc_hooks.get(&pid) {
        return Some((nm.clone(), *sec));
    }
    let sec = plan.all_procedures?;
    plan.proc_names.get(&pid).map(|nm| (nm.clone(), sec))
}

/// Recursively instruments a statement block with `PERFORM LOOP`, `ALTER`, file, and identifier `DebugTrace` hooks.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] vector.
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
pub(super) fn instrument_stmt_block(
    stmts: Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        if let HirStmt::Sentence { body, span } = stmt {
            out.push(HirStmt::Sentence {
                body: instrument_stmt_block(body, plan),
                span,
            });
            continue;
        }

        let sp = stmt_primary_span(&stmt);
        let mut dedup_writes = emit_stmt_pre_read_hooks(&stmt, sp, plan, &mut out);

        match stmt {
            HirStmt::PerformRange {
                start_proc,
                end_proc,
                span,
            } => {
                if let Some((pname, sec)) = lookup_proc_debug_hook(start_proc, plan) {
                    out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                        section: sec,
                        line_text: format_debug_line_tag("", plan),
                        name_text: pname,
                        subscripts: Vec::new(),
                        contents: HirDebugContents::StaticText(String::from("PERFORM LOOP")),
                        span,
                    })));
                }
                out.push(HirStmt::PerformRange {
                    start_proc,
                    end_proc,
                    span,
                });
            }
            HirStmt::Jump {
                targets,
                depending_on,
                span,
            } => {
                emit_jump_debug_stmt(targets, depending_on, span, plan, &mut out);
            }
            HirStmt::Call(spec) => {
                instrument_call_debug_stmt(spec, sp, &mut dedup_writes, plan, &mut out);
            }
            HirStmt::Alter { pairs, span } => {
                emit_alter_debug_traces(pairs, span, plan, &mut out);
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                out.push(HirStmt::If {
                    cond,
                    then_body: instrument_stmt_block(then_body, plan),
                    else_body: instrument_stmt_block(else_body, plan),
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
                instrument_loop_debug_stmt(
                    (kind, test_before),
                    until,
                    (body, cycle_step),
                    span,
                    plan,
                    &mut out,
                );
            }
            other => {
                instrument_file_or_plain_debug_stmt(other, plan, &mut out);
            }
        }

        for (pl, dname, sec) in dedup_writes {
            out.push(make_place_debug_trace(pl, &dname, sec, sp, plan));
        }
    }
    out
}

/// Prepends a `__SET_GOTO_LINE__` marker when procedure `USE FOR DEBUGGING` hooks exist and emits the [`HirStmt::Jump`].
///
/// # Arguments
///
/// * `targets` - Target [`ProcedureId`] vector.
/// * `depending_on` - Optional `GO TO ... DEPENDING ON` [`HirExpr`].
/// * `span` - Statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_jump_debug_stmt(
    targets: Vec<ProcedureId>,
    depending_on: Option<HirExpr>,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    if let Some(sec) = plan
        .all_procedures
        .or_else(|| plan.proc_hooks.values().next().map(|(_, s)| *s))
    {
        out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: sec,
            line_text: String::new(),
            name_text: String::from("__SET_GOTO_LINE__"),
            subscripts: Vec::new(),
            contents: HirDebugContents::Spaces,
            span,
        })));
    }
    out.push(HirStmt::Jump {
        targets,
        depending_on,
        span,
    });
}

/// Emits deduplicated pre-statement `AllReferences` read hooks for `stmt` and returns deduplicated post-statement write hooks.
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
/// * `sp` - Primary statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator receiving pre-read [`HirStmt::DebugTrace`] hooks.
pub(super) fn emit_stmt_pre_read_hooks(
    stmt: &HirStmt,
    sp: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) -> Vec<(HirPlace, String, HirDeclRef)> {
    let mut pre_reads = Vec::new();
    let mut post_writes = Vec::new();
    collect_stmt_data_hooks(stmt, plan, &mut pre_reads, &mut post_writes);

    let mut seen_stmt_items: BTreeSet<DataItemId> = BTreeSet::new();
    let mut dedup_writes = Vec::with_capacity(post_writes.len());
    for (pl, dname, sec) in post_writes {
        if seen_stmt_items.insert(pl.item) {
            dedup_writes.push((pl, dname, sec));
        }
    }
    for (pl, dname, sec) in pre_reads {
        if seen_stmt_items.insert(pl.item) {
            out.push(make_place_debug_trace(pl, &dname, sec, sp, plan));
        }
    }
    dedup_writes
}

/// Instruments a [`coblang_hir::HirCallSpec`] with `USE FOR DEBUGGING` hooks across its `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
///
/// # Arguments
///
/// * `spec` - Boxed [`coblang_hir::HirCallSpec`].
/// * `sp` - Primary statement [`SourceSpan`].
/// * `dedup_writes` - Mutable post-statement write hooks (consumed into handler prefixes when handlers exist).
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn instrument_call_debug_stmt(
    mut spec: Box<coblang_hir::HirCallSpec>,
    sp: SourceSpan,
    dedup_writes: &mut Vec<(HirPlace, String, HirDeclRef)>,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    spec.on_exception = instrument_stmt_block(spec.on_exception, plan);
    spec.not_on_exception = instrument_stmt_block(spec.not_on_exception, plan);
    if (!spec.on_exception.is_empty() | !spec.not_on_exception.is_empty())
        & !dedup_writes.is_empty()
    {
        let call_traces: Vec<HirStmt> = std::mem::take(dedup_writes)
            .into_iter()
            .map(|(pl, dname, sec)| make_place_debug_trace(pl, &dname, sec, sp, plan))
            .collect();
        let mut new_on = call_traces.clone();
        new_on.extend(spec.on_exception);
        spec.on_exception = new_on;
        let mut new_not = call_traces;
        new_not.extend(spec.not_on_exception);
        spec.not_on_exception = new_not;
    }
    out.push(HirStmt::Call(spec));
}

/// Emits a [`HirStmt::Alter`] followed by any procedure `USE FOR DEBUGGING` traces on altered paragraphs.
///
/// # Arguments
///
/// * `pairs` - `(paragraph_id, new_target_id)` pairs.
/// * `span` - Statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn emit_alter_debug_traces(
    pairs: Vec<(ProcedureId, ProcedureId)>,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    out.push(HirStmt::Alter {
        pairs: pairs.clone(),
        span,
    });
    for (paragraph, new_target) in pairs {
        if let Some((pname, sec)) = lookup_proc_debug_hook(paragraph, plan) {
            let tgt_name = plan
                .proc_names
                .get(&new_target)
                .cloned()
                .unwrap_or_default();
            out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                section: sec,
                line_text: format_debug_line_tag("", plan),
                name_text: pname,
                subscripts: Vec::new(),
                contents: HirDebugContents::StaticText(tgt_name),
                span,
            })));
        }
    }
}

/// Instruments a [`HirStmt::Loop`] (`PERFORM UNTIL`) with `AllReferences` condition hooks and body instrumentation.
///
/// # Arguments
///
/// * `header` - `(HirLoopKind, HirLoopTest)` loop header pair.
/// * `until` - Loop termination [`coblang_hir::HirCondition`].
/// * `blocks` - `(body, cycle_step)` statement blocks.
/// * `span` - Loop [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn instrument_loop_debug_stmt(
    header: (coblang_hir::HirLoopKind, coblang_hir::HirLoopTest),
    until: coblang_hir::HirCondition,
    blocks: (Vec<HirStmt>, Vec<HirStmt>),
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    let (kind, test_before) = header;
    let (body, cycle_step) = blocks;
    let mut cond_hooks = Vec::new();
    let mut seen_cond = BTreeSet::new();
    collect_cond_perform_hooks(&until, plan, &mut seen_cond, &mut cond_hooks);
    if test_before == coblang_hir::HirLoopTest::Before {
        for (pl, dname, sec) in &cond_hooks {
            out.push(make_place_debug_trace(pl.clone(), dname, *sec, span, plan));
        }
    }
    let mut inst_step = instrument_stmt_block(cycle_step, plan);
    for (pl, dname, sec) in &cond_hooks {
        inst_step.push(make_place_debug_trace(pl.clone(), dname, *sec, span, plan));
    }
    out.push(HirStmt::Loop {
        kind,
        test_before,
        until,
        body: instrument_stmt_block(body, plan),
        cycle_step: inst_step,
        span,
    });
}
