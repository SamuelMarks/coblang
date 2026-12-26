//! Cohesive `debug_and_trace` submodule for `m13_exceptions`.

use super::arith_and_bounds_ec::{
    dec_const_sym, expr_has_pow_or_div, hoist_places_in_expr, next_scratch_dec, stmt_primary_span,
};
use super::profiling::{extract_call_prof_name, instrument_prof_stmt_block, is_user_entry_stmt};
use super::{ArithEcDialectMode, ArithEcScratchPool, ProfBlockCtx, UnitDebugInstrumentationPlan};
use coblang_common::{ProcedureId, ProgramUnitId, SourceSpan, SymbolId};
use coblang_hir::{
    HirBinOp, HirConstValue, HirDebugContents, HirDebugTraceStmt, HirDeclRef, HirExpr,
    HirParagraph, HirPlace, HirRelOp, HirRounding, HirStmt,
};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_syntax::ast::{ProcedureDivision, Sentence, Stmt};
use std::collections::BTreeMap;

/// Hoists `Pow`/`Div` inside `cond` for `IF` and `PERFORM UNTIL` statements.
///
/// # Arguments
///
/// * `cond` - Mutable [`coblang_hir::HirCondition`].
/// * `span` - Fallback statement span.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `pre` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn hoist_cond_pow_div(
    cond: &mut coblang_hir::HirCondition,
    span: SourceSpan,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    pre: &mut Vec<HirStmt>,
) {
    match cond {
        coblang_hir::HirCondition::Compare { lhs, rhs, .. } => {
            hoist_places_in_expr(lhs, span, proc_lbl, pool, next_slot, pre);
            hoist_places_in_expr(rhs, span, proc_lbl, pool, next_slot, pre);
            if pool.dialect_mode != ArithEcDialectMode::GnuOsVs {
                hoist_subexpr_pow_div(lhs, proc_lbl, pool, next_slot, false, pre);
                hoist_subexpr_pow_div(rhs, proc_lbl, pool, next_slot, false, pre);
            }
        }
        coblang_hir::HirCondition::Not(inner) => {
            hoist_cond_pow_div(inner, span, proc_lbl, pool, next_slot, pre);
        }
        coblang_hir::HirCondition::And(a, b)
        | coblang_hir::HirCondition::Xor(a, b)
        | coblang_hir::HirCondition::Or(a, b) => {
            hoist_cond_pow_div(a, span, proc_lbl, pool, next_slot, pre);
            hoist_cond_pow_div(b, span, proc_lbl, pool, next_slot, pre);
        }
        _ => {}
    }
}

/// Hoists `Pow`/`Div` inside `pl.subscripts` (with `1` fallback on non-fatal `EC-SIZE-*`) and `pl.refmod`.
///
/// # Arguments
///
/// * `pl` - Mutable [`HirPlace`] whose subscripts/refmod are inspected.
/// * `span` - Fallback statement span.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `pre` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn hoist_place_subs_and_refmod(
    pl: &mut HirPlace,
    span: SourceSpan,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    pre: &mut Vec<HirStmt>,
) {
    let mut flag_pl = pool.flag_slot.clone();
    flag_pl.span = span;
    for (sub_e, _) in &mut pl.subscripts {
        if expr_has_pow_or_div(sub_e) {
            pre.push(HirStmt::Move {
                src: HirExpr::Const {
                    value: HirConstValue::Bytes(vec![b'0']),
                    span,
                },
                dst: flag_pl.clone(),
                span,
            });
            hoist_places_in_expr(sub_e, span, proc_lbl, pool, next_slot, pre);
            hoist_subexpr_pow_div_with_span(
                sub_e,
                Some(span),
                proc_lbl,
                pool,
                next_slot,
                true,
                pre,
            );
            let t_sub = next_scratch_dec(pool, next_slot, span);
            pre.push(HirStmt::AssignArith {
                targets: vec![(t_sub.clone(), HirRounding::Truncate)],
                expr: sub_e.clone(),
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span,
            });
            pre.push(HirStmt::If {
                cond: coblang_hir::HirCondition::Compare {
                    op: HirRelOp::Eq,
                    lhs: HirExpr::Place(flag_pl.clone()),
                    rhs: HirExpr::Const {
                        value: HirConstValue::Bytes(vec![b'1']),
                        span,
                    },
                },
                then_body: vec![HirStmt::Move {
                    src: dec_const_sym(pool.sym_one, span),
                    dst: t_sub.clone(),
                    span,
                }],
                else_body: Vec::new(),
                span,
            });
            *sub_e = HirExpr::Place(t_sub);
        }
    }
    if let Some(rm) = &mut pl.refmod {
        if expr_has_pow_or_div(&rm.offset) {
            hoist_places_in_expr(&mut rm.offset, span, proc_lbl, pool, next_slot, pre);
            hoist_subexpr_pow_div_with_span(
                &mut rm.offset,
                Some(span),
                proc_lbl,
                pool,
                next_slot,
                false,
                pre,
            );
        }
        if let Some(len_e) = &mut rm.length
            && expr_has_pow_or_div(len_e)
        {
            hoist_places_in_expr(len_e, span, proc_lbl, pool, next_slot, pre);
            hoist_subexpr_pow_div_with_span(
                len_e,
                Some(span),
                proc_lbl,
                pool,
                next_slot,
                false,
                pre,
            );
        }
    }
}

/// Evaluates `Pow` and `Div` subtrees of `expr` into scratch decimal places, firing `NOTE_EC` + `CheckException` on size error.
///
/// # Arguments
///
/// * `expr` - Mutable [`HirExpr`] subtree.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `set_sub_flag` - `true` when hoisting inside a table subscript (`1` fallback on non-fatal `EC-SIZE-*`).
/// * `pre` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn hoist_subexpr_pow_div(
    expr: &mut HirExpr,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    set_sub_flag: bool,
    pre: &mut Vec<HirStmt>,
) {
    hoist_subexpr_pow_div_with_span(expr, None, proc_lbl, pool, next_slot, set_sub_flag, pre);
}

/// Evaluates `Pow` and `Div` subtrees with an optional statement-level `override_span` for diagnostics.
///
/// # Arguments
///
/// * `expr` - Mutable [`HirExpr`] subtree.
/// * `override_span` - Optional statement start [`SourceSpan`] overriding inner operator spans.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `set_sub_flag` - `true` when hoisting inside a table subscript.
/// * `pre` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn hoist_subexpr_pow_div_with_span(
    expr: &mut HirExpr,
    override_span: Option<SourceSpan>,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    set_sub_flag: bool,
    pre: &mut Vec<HirStmt>,
) {
    match expr {
        HirExpr::Binary {
            op: op @ (HirBinOp::Pow | HirBinOp::Div),
            lhs,
            rhs,
            span: expr_span,
        } => {
            let span = override_span.unwrap_or(*expr_span);
            let op_val = *op;
            hoist_subexpr_pow_div_with_span(
                lhs,
                override_span,
                proc_lbl,
                pool,
                next_slot,
                set_sub_flag,
                pre,
            );
            hoist_subexpr_pow_div_with_span(
                rhs,
                override_span,
                proc_lbl,
                pool,
                next_slot,
                set_sub_flag,
                pre,
            );
            let t_res = emit_hoisted_pow_or_div_op(
                (op_val, span),
                (lhs, rhs),
                (proc_lbl, set_sub_flag),
                pool,
                next_slot,
                pre,
            );
            *expr = HirExpr::Place(t_res);
        }
        HirExpr::Binary { lhs, rhs, .. } => {
            hoist_subexpr_pow_div_with_span(
                lhs,
                override_span,
                proc_lbl,
                pool,
                next_slot,
                set_sub_flag,
                pre,
            );
            hoist_subexpr_pow_div_with_span(
                rhs,
                override_span,
                proc_lbl,
                pool,
                next_slot,
                set_sub_flag,
                pre,
            );
        }
        HirExpr::Neg(operand) => {
            hoist_subexpr_pow_div_with_span(
                operand,
                override_span,
                proc_lbl,
                pool,
                next_slot,
                set_sub_flag,
                pre,
            );
        }
        _ => {}
    }
}

/// Emits scratch evaluation and `ON SIZE ERROR` `CheckException` statements for one hoisted `Pow` or `Div` node, returning the result [`HirPlace`].
///
/// # Arguments
///
/// * `op_span` - `(HirBinOp, SourceSpan)` pair (`Pow` or `Div`).
/// * `operands` - `(&HirExpr, &HirExpr)` hoisted left and right subexpressions.
/// * `site` - `(proc_lbl, set_sub_flag)` enclosing procedure label and subscript-flag toggle.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `pre` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn emit_hoisted_pow_or_div_op(
    op_span: (HirBinOp, SourceSpan),
    operands: (&HirExpr, &HirExpr),
    site: (&str, bool),
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    pre: &mut Vec<HirStmt>,
) -> HirPlace {
    let (op_val, span) = op_span;
    let (lhs, rhs) = operands;
    let (proc_lbl, set_sub_flag) = site;
    let t_a = next_scratch_dec(pool, next_slot, span);
    let t_b = next_scratch_dec(pool, next_slot, span);
    let t_res = next_scratch_dec(pool, next_slot, span);
    let zero_e = dec_const_sym(pool.sym_zero, span);
    pre.push(HirStmt::AssignArith {
        targets: vec![(t_a.clone(), HirRounding::Truncate)],
        expr: lhs.clone(),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    });
    pre.push(HirStmt::AssignArith {
        targets: vec![(t_b.clone(), HirRounding::Truncate)],
        expr: rhs.clone(),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    });

    let dummy_decl = HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    };
    let mut flag_pl = pool.flag_slot.clone();
    flag_pl.span = span;
    let mut ose = Vec::new();
    if set_sub_flag {
        ose.push(HirStmt::Move {
            src: HirExpr::Const {
                value: HirConstValue::Bytes(vec![b'1']),
                span,
            },
            dst: flag_pl,
            span,
        });
    }
    if op_val == HirBinOp::Pow {
        build_hoisted_pow_ose(
            (&t_a, &t_b, &t_res),
            span,
            proc_lbl,
            pool,
            next_slot,
            pre,
            &mut ose,
        );
    } else {
        ose.push(HirStmt::Move {
            src: zero_e,
            dst: t_res.clone(),
            span,
        });
        let ec_id = ExceptionCode::EcSizeZeroDivide.to_abi_id();
        ose.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: dummy_decl,
            line_text: format!("__M13_RT__:NOTE_EC:{ec_id}:COMPUTE"),
            name_text: String::from(proc_lbl),
            subscripts: Vec::new(),
            contents: HirDebugContents::Spaces,
            span,
        })));
    }
    ose.push(HirStmt::CheckException(
        coblang_hir::HirCheckExceptionStmt {
            location_sym: pool.loc_sym,
            statement_sym: pool.sym_compute,
            span,
        },
    ));
    pre.push(HirStmt::AssignArith {
        targets: vec![(t_res.clone(), HirRounding::Truncate)],
        expr: HirExpr::Binary {
            op: op_val,
            lhs: Box::new(HirExpr::Place(t_a)),
            rhs: Box::new(HirExpr::Place(t_b)),
            span,
        },
        on_size_error: ose,
        not_on_size_error: Vec::new(),
        span,
    });
    t_res
}

/// Appends `0 ** neg` clamping to `pre` and `0 ** 0` / `EC-SIZE-EXPONENTIATION` fallback statements to `ose`.
///
/// # Arguments
///
/// * `places` - `(&t_a, &t_b, &t_res)` scratch base, exponent, and result places.
/// * `span` - Operator [`SourceSpan`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `pre` - Output hoisted pre-statement [`HirStmt`] accumulator.
/// * `ose` - Output `ON SIZE ERROR` [`HirStmt`] accumulator.
pub(super) fn build_hoisted_pow_ose(
    places: (&HirPlace, &HirPlace, &HirPlace),
    span: SourceSpan,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    pre: &mut Vec<HirStmt>,
    ose: &mut Vec<HirStmt>,
) {
    let (t_a, t_b, t_res) = places;
    let zero_e = dec_const_sym(pool.sym_zero, span);
    let one_e = dec_const_sym(pool.sym_one, span);
    let dummy_decl = HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    };
    let t_orig_b = next_scratch_dec(pool, next_slot, span);
    pre.push(HirStmt::Move {
        src: HirExpr::Place(t_b.clone()),
        dst: t_orig_b.clone(),
        span,
    });
    pre.push(HirStmt::If {
        cond: coblang_hir::HirCondition::And(
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: HirExpr::Place(t_a.clone()),
                rhs: zero_e.clone(),
            }),
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Lt,
                lhs: HirExpr::Place(t_b.clone()),
                rhs: zero_e.clone(),
            }),
        ),
        then_body: vec![HirStmt::Move {
            src: zero_e.clone(),
            dst: t_b.clone(),
            span,
        }],
        else_body: Vec::new(),
        span,
    });
    ose.push(HirStmt::If {
        cond: coblang_hir::HirCondition::And(
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: HirExpr::Place(t_a.clone()),
                rhs: zero_e.clone(),
            }),
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Eq,
                lhs: HirExpr::Place(t_orig_b),
                rhs: zero_e.clone(),
            }),
        ),
        then_body: vec![HirStmt::Move {
            src: one_e,
            dst: t_res.clone(),
            span,
        }],
        else_body: vec![HirStmt::Move {
            src: zero_e,
            dst: t_res.clone(),
            span,
        }],
        span,
    });
    let ec_id = ExceptionCode::EcSizeExponentiation.to_abi_id();
    ose.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: dummy_decl,
        line_text: format!("__M13_RT__:NOTE_EC:{ec_id}:COMPUTE"),
        name_text: String::from(proc_lbl),
        subscripts: Vec::new(),
        contents: HirDebugContents::Spaces,
        span,
    })));
}

/// Collects original-case literal names for all `Stmt::Entry` nodes inside `proc_div`.
///
/// # Arguments
///
/// * `proc_div` - Parsed AST [`ProcedureDivision`].
/// * `interner` - Active [`coblang_diag::SymbolInterner`].
/// * `out` - Destination `SymbolId -> original_name` map.
pub(super) fn collect_proc_div_alt_entry_names(
    proc_div: &ProcedureDivision,
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<SymbolId, String>,
) {
    let walk_sents = |sents: &[Sentence], map: &mut BTreeMap<SymbolId, String>| {
        for s in sents {
            collect_stmt_alt_entry_names(&s.statements, interner, map);
        }
    };
    walk_sents(&proc_div.initial_sentences, out);
    for para in &proc_div.paragraphs {
        walk_sents(&para.sentences, out);
    }
    for sec in &proc_div.sections {
        walk_sents(&sec.initial_sentences, out);
        for para in &sec.paragraphs {
            walk_sents(&para.sentences, out);
        }
    }
}

/// Recursively collects `Stmt::Entry` literal names inside `stmts`.
///
/// # Arguments
///
/// * `stmts` - AST statement slice.
/// * `interner` - Active [`coblang_diag::SymbolInterner`].
/// * `out` - Destination `SymbolId -> original_name` map.
pub(super) fn collect_stmt_alt_entry_names(
    stmts: &[Stmt],
    interner: &coblang_diag::SymbolInterner,
    out: &mut BTreeMap<SymbolId, String>,
) {
    for st in stmts {
        match st {
            Stmt::Entry { entry_name, .. } => {
                let orig = interner.resolve_original(*entry_name).unwrap_or("");
                out.insert(*entry_name, orig.to_owned());
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_stmt_alt_entry_names(then_body, interner, out);
                collect_stmt_alt_entry_names(else_body, interner, out);
            }
            Stmt::Evaluate {
                branches,
                when_other,
                ..
            } => {
                for br in branches {
                    collect_stmt_alt_entry_names(&br.body, interner, out);
                }
                collect_stmt_alt_entry_names(when_other, interner, out);
            }
            Stmt::PerformInline { body, .. } => {
                collect_stmt_alt_entry_names(body, interner, out);
            }
            _ => {}
        }
    }
}

/// Returns `true` if `p_name` is a compiler-synthesized `__COBLANG_ALT_ENTRY_*` paragraph.
///
/// # Arguments
///
/// * `p_name` - Procedure identifier string.
#[must_use]
pub(super) fn is_synth_alt_entry_para(p_name: &str) -> bool {
    p_name.starts_with("__COBLANG_ALT_ENTRY_") && !p_name.starts_with("__COBLANG_ALT_ENTRY_GOTO_")
}

/// Returns `true` if `p_name` is a compiler-synthesized `ENTRY` or `ENTRY FOR GO TO` paragraph.
///
/// # Arguments
///
/// * `p_name` - Procedure identifier string.
#[must_use]
pub(super) fn is_any_synth_entry_para(p_name: &str) -> bool {
    p_name.starts_with("__COBLANG_ALT_ENTRY_")
}

/// Builds a `__M13_RT__:PROF:*` or `__M13_RT__:TRACE:*` [`HirStmt::DebugTrace`] node.
///
/// # Arguments
///
/// * `cmd` - Multiplexed `__M13_RT__:` command suffix.
/// * `payload` - Tab-separated metadata payload.
/// * `span` - Statement [`SourceSpan`].
#[must_use]
pub(super) fn make_rt_hook_stmt(mut cmd: String, payload: String, span: SourceSpan) -> HirStmt {
    cmd.insert_str(0, "__M13_RT__:");
    HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: HirDeclRef {
            owner_unit: ProgramUnitId::new(0),
            proc_start: ProcedureId::new(0),
            proc_end: ProcedureId::new(0),
        },
        line_text: cmd,
        name_text: payload,
        subscripts: Vec::new(),
        contents: HirDebugContents::Spaces,
        span,
    }))
}

/// Instruments `entry_stmts` and `procedures` with `-fprof` `MODULE`, `SECTION`, `PARAGRAPH`, `ENTRY`, and `CALL` hooks.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable pre-paragraph statement vector.
/// * `procedures` - Mutable unit procedure slice.
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn apply_prof_instrumentation(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    plan: &UnitDebugInstrumentationPlan,
) {
    let mod_name = &plan.unit_orig_name;
    let synth_sec = format!("ENTRY OF PROG {mod_name}");
    let synth_par = format!("ENTRY OF SECTION {synth_sec}");
    let norm_len = (normal_proc_cnt as usize).min(procedures.len());
    let first_proc_is_sec = procedures
        .first()
        .is_some_and(|p| p.kind == coblang_hir::HirProcKind::SectionHeader);
    let first_proc_is_alt = norm_len > 0
        && procedures.first().is_some_and(|p| {
            plan.proc_orig_names
                .get(&p.id)
                .is_some_and(|n| is_synth_alt_entry_para(n))
        });
    let has_user_entry = entry_stmts.iter().any(is_user_entry_stmt);
    let need_synth_sec = has_user_entry || norm_len == 0 || !first_proc_is_sec;
    let need_synth_par = has_user_entry || norm_len == 0 || first_proc_is_alt;
    let first_body_span = entry_stmts
        .iter()
        .find(|s| is_user_entry_stmt(s))
        .map(stmt_primary_span)
        .or_else(|| procedures.first().map(|p| p.span))
        .unwrap_or(plan.unit_decl_span);

    let reg_stmts = build_static_prof_registrations(
        entry_stmts,
        procedures,
        norm_len,
        (&synth_sec, &synth_par),
        (need_synth_sec, need_synth_par, first_body_span),
        plan,
    );

    let orig_entry = std::mem::take(entry_stmts);
    let mut new_entry = reg_stmts.clone();
    new_entry.push(make_rt_hook_stmt(
        String::from("PROF:ENTER:0"),
        String::from("\t\t"),
        plan.unit_decl_span,
    ));
    if need_synth_sec {
        new_entry.push(make_rt_hook_stmt(
            String::from("PROF:ENTER:2"),
            format!("{synth_sec}\t\t"),
            first_body_span,
        ));
    }
    if need_synth_par {
        new_entry.push(make_rt_hook_stmt(
            String::from("PROF:ENTER:3"),
            format!("{synth_sec}\t{synth_par}\t"),
            first_body_span,
        ));
        let bctx = ProfBlockCtx {
            sec_name: &synth_sec,
            par_name: &synth_par,
            par_span: first_body_span,
            reg_stmts: &reg_stmts,
            unit_decl_span: plan.unit_decl_span,
            plan,
        };
        new_entry.extend(instrument_prof_stmt_block(orig_entry, &bctx));
        push_prof_para_epilogue(
            &mut new_entry,
            first_proc_is_alt,
            &synth_sec,
            &synth_par,
            first_body_span,
        );
    }
    *entry_stmts = new_entry;

    instrument_prof_procedures(
        procedures,
        norm_len,
        (synth_sec, synth_par, first_body_span),
        &reg_stmts,
        plan,
    );
}

/// Builds the ordered static `PROF:REG:*` registration hooks for a unit's entry block and non-declarative procedures.
///
/// # Arguments
///
/// * `entry_stmts` - Pre-paragraph [`HirStmt`] slice.
/// * `procedures` - Unit [`HirParagraph`] slice.
/// * `norm_len` - Number of non-declarative procedures.
/// * `synth_names` - `(synth_sec, synth_par)` synthetic entry section/paragraph names.
/// * `synth_cfg` - `(need_synth_sec, need_synth_par, first_body_span)` synthetic frame requirements.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn build_static_prof_registrations(
    entry_stmts: &[HirStmt],
    procedures: &[HirParagraph],
    norm_len: usize,
    synth_names: (&str, &str),
    synth_cfg: (bool, bool, SourceSpan),
    plan: &UnitDebugInstrumentationPlan,
) -> Vec<HirStmt> {
    let (synth_sec, synth_par) = synth_names;
    let (need_synth_sec, need_synth_par, first_body_span) = synth_cfg;
    let mut reg_stmts = Vec::new();
    reg_stmts.push(make_rt_hook_stmt(
        String::from("PROF:REG:0"),
        String::from("\t\t"),
        plan.unit_decl_span,
    ));
    if need_synth_sec {
        reg_stmts.push(make_rt_hook_stmt(
            String::from("PROF:REG:2"),
            format!("{synth_sec}\t\t"),
            first_body_span,
        ));
    }
    if need_synth_par {
        reg_stmts.push(make_rt_hook_stmt(
            String::from("PROF:REG:3"),
            format!("{synth_sec}\t{synth_par}\t"),
            first_body_span,
        ));
        collect_static_prof_regs_in_stmts(entry_stmts, synth_sec, synth_par, plan, &mut reg_stmts);
    }

    let mut cur_sec = String::from(synth_sec);
    let mut cur_par = String::from(synth_par);
    for (idx, para) in procedures.iter().take(norm_len).enumerate() {
        let p_orig = plan
            .proc_orig_names
            .get(&para.id)
            .cloned()
            .unwrap_or_default();
        let next_is_alt = idx + 1 < norm_len
            && procedures.get(idx + 1).is_some_and(|np| {
                plan.proc_orig_names
                    .get(&np.id)
                    .is_some_and(|n| is_synth_alt_entry_para(n))
            });
        if para.kind == coblang_hir::HirProcKind::SectionHeader {
            cur_sec = p_orig;
            reg_stmts.push(make_rt_hook_stmt(
                String::from("PROF:REG:2"),
                format!("{cur_sec}\t\t"),
                para.span,
            ));
            if !para.statements.is_empty() | next_is_alt {
                cur_par = format!("ENTRY OF SECTION {cur_sec}");
                let s_sp = para.statements.first().map_or(para.span, stmt_primary_span);
                reg_stmts.push(make_rt_hook_stmt(
                    String::from("PROF:REG:3"),
                    format!("{cur_sec}\t{cur_par}\t"),
                    s_sp,
                ));
                collect_static_prof_regs_in_stmts(
                    &para.statements,
                    &cur_sec,
                    &cur_par,
                    plan,
                    &mut reg_stmts,
                );
            }
        } else if is_synth_alt_entry_para(&p_orig) {
            collect_static_prof_regs_in_stmts(
                &para.statements,
                &cur_sec,
                &cur_par,
                plan,
                &mut reg_stmts,
            );
        } else {
            cur_par = p_orig;
            reg_stmts.push(make_rt_hook_stmt(
                String::from("PROF:REG:3"),
                format!("{cur_sec}\t{cur_par}\t"),
                para.span,
            ));
            collect_static_prof_regs_in_stmts(
                &para.statements,
                &cur_sec,
                &cur_par,
                plan,
                &mut reg_stmts,
            );
        }
    }
    reg_stmts
}

/// Wraps each non-declarative [`HirParagraph`] in `procedures[..norm_len]` with `-fprof` enter/leave hooks.
///
/// # Arguments
///
/// * `procedures` - Mutable unit [`HirParagraph`] slice.
/// * `norm_len` - Number of non-declarative procedures.
/// * `init_walk` - `(walk_sec, walk_par, walk_par_span)` initial section/paragraph names and span.
/// * `reg_stmts` - Static `PROF:REG:*` hooks replayed on `ENTRY` points.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn instrument_prof_procedures(
    procedures: &mut [HirParagraph],
    norm_len: usize,
    init_walk: (String, String, SourceSpan),
    reg_stmts: &[HirStmt],
    plan: &UnitDebugInstrumentationPlan,
) {
    let (mut walk_sec, mut walk_par, mut walk_par_span) = init_walk;
    let next_alt_flags: Vec<bool> = (0..norm_len)
        .map(|idx| {
            idx + 1 < norm_len
                && procedures.get(idx + 1).is_some_and(|np| {
                    plan.proc_orig_names
                        .get(&np.id)
                        .is_some_and(|n| is_synth_alt_entry_para(n))
                })
        })
        .collect();
    for (idx, para) in procedures.iter_mut().take(norm_len).enumerate() {
        let p_orig = plan
            .proc_orig_names
            .get(&para.id)
            .cloned()
            .unwrap_or_default();
        let next_is_alt = next_alt_flags.get(idx).copied().unwrap_or(false);
        let para_span = para.span;
        let orig_body = std::mem::take(&mut para.statements);
        let mut p_body = Vec::new();
        if para.kind == coblang_hir::HirProcKind::SectionHeader {
            walk_sec = p_orig;
            p_body.push(make_rt_hook_stmt(
                String::from("PROF:ENTER:2"),
                format!("{walk_sec}\t\t"),
                para_span,
            ));
            if !orig_body.is_empty() | next_is_alt {
                walk_par = format!("ENTRY OF SECTION {walk_sec}");
                walk_par_span = orig_body.first().map_or(para_span, stmt_primary_span);
                p_body.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:3"),
                    format!("{walk_sec}\t{walk_par}\t"),
                    walk_par_span,
                ));
                let bctx = ProfBlockCtx {
                    sec_name: &walk_sec,
                    par_name: &walk_par,
                    par_span: walk_par_span,
                    reg_stmts,
                    unit_decl_span: plan.unit_decl_span,
                    plan,
                };
                p_body.extend(instrument_prof_stmt_block(orig_body, &bctx));
                push_prof_para_epilogue(
                    &mut p_body,
                    next_is_alt,
                    &walk_sec,
                    &walk_par,
                    walk_par_span,
                );
            }
        } else if is_synth_alt_entry_para(&p_orig) {
            let bctx = ProfBlockCtx {
                sec_name: &walk_sec,
                par_name: &walk_par,
                par_span: walk_par_span,
                reg_stmts,
                unit_decl_span: plan.unit_decl_span,
                plan,
            };
            p_body.extend(instrument_prof_stmt_block(orig_body, &bctx));
            push_prof_para_epilogue(
                &mut p_body,
                next_is_alt,
                &walk_sec,
                &walk_par,
                walk_par_span,
            );
        } else {
            walk_par = p_orig;
            walk_par_span = para_span;
            p_body.push(make_rt_hook_stmt(
                String::from("PROF:ENTER:3"),
                format!("{walk_sec}\t{walk_par}\t"),
                para_span,
            ));
            let bctx = ProfBlockCtx {
                sec_name: &walk_sec,
                par_name: &walk_par,
                par_span: walk_par_span,
                reg_stmts,
                unit_decl_span: plan.unit_decl_span,
                plan,
            };
            p_body.extend(instrument_prof_stmt_block(orig_body, &bctx));
            push_prof_para_epilogue(&mut p_body, next_is_alt, &walk_sec, &walk_par, para_span);
        }
        para.statements = p_body;
    }
}

/// Appends either `PROF:ALT_FT` (when falling through into a synthetic `ENTRY` paragraph) or `PROF:LEAVE:3:0` to `out`.
///
/// # Arguments
///
/// * `out` - Output [`HirStmt`] accumulator.
/// * `next_is_alt` - `true` when the next paragraph is a synthesized `ENTRY` fallthrough target.
/// * `sec_name` - Enclosing section name.
/// * `par_name` - Enclosing paragraph name.
/// * `span` - Paragraph epilogue [`SourceSpan`].
pub(super) fn push_prof_para_epilogue(
    out: &mut Vec<HirStmt>,
    next_is_alt: bool,
    sec_name: &str,
    par_name: &str,
    span: SourceSpan,
) {
    if next_is_alt {
        out.push(make_rt_hook_stmt(
            String::from("PROF:ALT_FT"),
            String::new(),
            span,
        ));
    } else {
        out.push(make_rt_hook_stmt(
            String::from("PROF:LEAVE:3:0"),
            format!("{sec_name}\t{par_name}\t"),
            span,
        ));
    }
}

/// Extracts static `ENTRY` and `CALL` registrations inside `stmts` in source order.
///
/// # Arguments
///
/// * `stmts` - Inspected [`HirStmt`] slice.
/// * `sec_name` - Enclosing section name.
/// * `par_name` - Enclosing paragraph name.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `regs` - Output static registration [`HirStmt`] vector.
pub(super) fn collect_static_prof_regs_in_stmts(
    stmts: &[HirStmt],
    sec_name: &str,
    par_name: &str,
    plan: &UnitDebugInstrumentationPlan,
    regs: &mut Vec<HirStmt>,
) {
    for st in stmts {
        match st {
            HirStmt::Sentence { body, .. } => {
                collect_static_prof_regs_in_stmts(body, sec_name, par_name, plan, regs);
            }
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_static_prof_regs_in_stmts(then_body, sec_name, par_name, plan, regs);
                collect_static_prof_regs_in_stmts(else_body, sec_name, par_name, plan, regs);
            }
            HirStmt::Loop {
                body, cycle_step, ..
            } => {
                collect_static_prof_regs_in_stmts(body, sec_name, par_name, plan, regs);
                collect_static_prof_regs_in_stmts(cycle_step, sec_name, par_name, plan, regs);
            }
            HirStmt::AltEntry(spec) => {
                let ent_str = plan
                    .alt_entry_names
                    .get(&spec.entry_name)
                    .map_or("", String::as_str);
                regs.push(make_rt_hook_stmt(
                    String::from("PROF:REG:1"),
                    format!("{sec_name}\t{par_name}\t{ent_str}"),
                    spec.span,
                ));
            }
            HirStmt::Call(spec) => {
                let callee_name = extract_call_prof_name(&spec.callee);
                regs.push(make_rt_hook_stmt(
                    String::from("PROF:REG:4"),
                    format!("{sec_name}\t{par_name}\t{callee_name}"),
                    spec.span,
                ));
                collect_static_prof_regs_in_stmts(
                    &spec.on_exception,
                    sec_name,
                    par_name,
                    plan,
                    regs,
                );
                collect_static_prof_regs_in_stmts(
                    &spec.not_on_exception,
                    sec_name,
                    par_name,
                    plan,
                    regs,
                );
            }
            _ => {}
        }
    }
}
