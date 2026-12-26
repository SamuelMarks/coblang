//! Cohesive `arith_and_bounds_ec` submodule for `m13_exceptions`.

use super::debug_and_trace::{hoist_cond_pow_div, hoist_place_subs_and_refmod};
use super::profiling::{
    emit_iso2023_truncation_assign, expr_uses_float_place, target_fixed_int_digits,
};
use super::raise_resume::collect_stmt_data_hooks;
use super::{
    ArithEcDialectMode, ArithEcScratchPool, Iso2023TruncAssignReq, MonitoredRefKind,
    PlaceAccessKind, UnitDebugInstrumentationPlan,
};
use crate::lower_hir::UnitLowerCtx;
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, LevelNumber, Result,
    ScaleFactor, SourceSpan, SymbolId,
};
use coblang_hir::{
    Comp6Mode, ExceptionCheckMask, HirBinOp, HirConstValue, HirDataItem, HirDecimalSign,
    HirDeclRef, HirExpr, HirParagraph, HirPlace, HirRaiseStmt, HirRelOp, HirResumeStmt,
    HirRounding, HirSetTurnStmt, HirStmt, HirStorageSection, HirType, JustifiedSpec, Signedness,
};

/// Collects monitored read/write [`HirPlace`] hooks on string, sort-transfer, `CALL`, pointer, and heap [`HirStmt`] variants.
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Output `(HirPlace, name, section)` vector for `AllReferences` reads.
/// * `writes` - Output `(HirPlace, name, section)` vector for `WriteOnly` / `AllReferences` writes.
pub(super) fn collect_compound_stmt_data_hooks(
    stmt: &HirStmt,
    plan: &UnitDebugInstrumentationPlan,
    reads: &mut Vec<(HirPlace, String, HirDeclRef)>,
    writes: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    match stmt {
        HirStmt::StringVerb(spec) => {
            for (src, _) in &spec.pieces {
                collect_expr_reads(src, plan, reads);
            }
            check_place_hook(
                &spec.into,
                PlaceAccessKind::WriteAccess,
                plan,
                reads,
                writes,
            );
            if let Some(ptr_pl) = &spec.pointer {
                check_place_hook(ptr_pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
            }
        }
        HirStmt::Unstring(spec) => {
            collect_unstring_data_hooks(spec, plan, reads, writes);
        }
        HirStmt::ReleaseRecord(spec) => {
            for mv in &spec.pre_from_moves {
                collect_stmt_data_hooks(mv, plan, reads, writes);
            }
            check_place_hook(
                &spec.record_place,
                PlaceAccessKind::WriteAccess,
                plan,
                reads,
                writes,
            );
        }
        HirStmt::ReturnRecord(spec) => {
            for mv in &spec.into_moves {
                collect_stmt_data_hooks(mv, plan, reads, writes);
            }
        }
        HirStmt::Call(spec) => {
            collect_expr_reads(&spec.callee, plan, reads);
            for arg in &spec.args {
                match arg {
                    coblang_hir::HirCallArg::ByReference(pl) => {
                        check_place_hook(pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
                    }
                    coblang_hir::HirCallArg::ByContent(e) | coblang_hir::HirCallArg::ByValue(e) => {
                        collect_expr_reads(e, plan, reads);
                    }
                    coblang_hir::HirCallArg::Omitted => {}
                }
            }
            if let coblang_hir::HirCallReturning::Place(ret_pl) = &spec.returning {
                check_place_hook(ret_pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
            }
        }
        other => collect_pointer_and_heap_data_hooks(other, plan, reads, writes),
    }
}

/// Collects monitored read/write [`HirPlace`] hooks on `SetPointer`, `Allocate`, and `Free` [`HirStmt`] variants.
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Output `(HirPlace, name, section)` vector for `AllReferences` reads.
/// * `writes` - Output `(HirPlace, name, section)` vector for `WriteOnly` / `AllReferences` writes.
pub(super) fn collect_pointer_and_heap_data_hooks(
    stmt: &HirStmt,
    plan: &UnitDebugInstrumentationPlan,
    reads: &mut Vec<(HirPlace, String, HirDeclRef)>,
    writes: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    match stmt {
        HirStmt::SetPointer(spec) => {
            match &spec.value {
                coblang_hir::HirPointerValue::AddressOf(pl)
                | coblang_hir::HirPointerValue::PointerPlace(pl) => {
                    check_place_hook(pl, PlaceAccessKind::ReadAccess, plan, reads, writes);
                }
                coblang_hir::HirPointerValue::Entry(e)
                | coblang_hir::HirPointerValue::StepBytes { amount: e, .. } => {
                    collect_expr_reads(e, plan, reads);
                }
                coblang_hir::HirPointerValue::Null
                | coblang_hir::HirPointerValue::FileFhFcd(_)
                | coblang_hir::HirPointerValue::FileFhKeydef(_) => {}
            }
            for tgt in &spec.targets {
                match tgt {
                    coblang_hir::HirPointerTarget::PointerPlace(pl) => {
                        check_place_hook(pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
                    }
                    coblang_hir::HirPointerTarget::BaseAddressOf(id) => {
                        check_based_id_write_hook(*id, spec.span, plan, writes);
                    }
                }
            }
        }
        HirStmt::Allocate(spec) => {
            match &spec.size {
                coblang_hir::HirAllocateSize::CharCount(e) => collect_expr_reads(e, plan, reads),
                coblang_hir::HirAllocateSize::BasedItem(id) => {
                    check_based_id_write_hook(*id, spec.span, plan, writes);
                }
            }
            if let Some(ret_pl) = &spec.returning {
                check_place_hook(ret_pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
            }
        }
        HirStmt::Free { targets, span } => {
            for tgt in targets {
                match tgt {
                    coblang_hir::HirFreeTarget::BasedItem(id)
                    | coblang_hir::HirFreeTarget::DynamicTable(id) => {
                        check_based_id_write_hook(*id, *span, plan, writes);
                    }
                    coblang_hir::HirFreeTarget::PointerPlace(pl) => {
                        check_place_hook(pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Collects monitored source, target, delimiter, count, pointer, and tally [`HirPlace`] hooks on an `UNSTRING` statement.
///
/// # Arguments
///
/// * `spec` - Lowered [`coblang_hir::HirUnstringSpec`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Output `(HirPlace, name, section)` vector for `AllReferences` reads.
/// * `writes` - Output `(HirPlace, name, section)` vector for `WriteOnly` / `AllReferences` writes.
pub(super) fn collect_unstring_data_hooks(
    spec: &coblang_hir::HirUnstringSpec,
    plan: &UnitDebugInstrumentationPlan,
    reads: &mut Vec<(HirPlace, String, HirDeclRef)>,
    writes: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    check_place_hook(
        &spec.source,
        PlaceAccessKind::ReadAccess,
        plan,
        reads,
        writes,
    );
    for dst in &spec.targets {
        check_place_hook(&dst.into, PlaceAccessKind::WriteAccess, plan, reads, writes);
        if let Some(dl) = &dst.delimiter_in {
            check_place_hook(dl, PlaceAccessKind::WriteAccess, plan, reads, writes);
        }
        if let Some(cnt) = &dst.count_in {
            check_place_hook(cnt, PlaceAccessKind::WriteAccess, plan, reads, writes);
        }
    }
    if let Some(ptr_pl) = &spec.pointer {
        check_place_hook(ptr_pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
    }
    if let Some(tl_pl) = &spec.tallying {
        check_place_hook(tl_pl, PlaceAccessKind::WriteAccess, plan, reads, writes);
    }
}

/// Appends a write hook for a `01`/`77` `BASED`/`LINKAGE` `DataItemId` modified via `ALLOCATE`, `FREE`, or `SET ADDRESS OF`.
///
/// # Arguments
///
/// * `id` - Modified [`DataItemId`].
/// * `span` - Enclosing statement [`SourceSpan`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `writes` - Write hook sink.
pub(super) fn check_based_id_write_hook(
    id: DataItemId,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    writes: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    if let Some(((nm, _, sec), ty)) = plan.data_hooks.get(&id).zip(plan.data_item_tys.get(&id)) {
        writes.push((
            HirPlace {
                item: id,
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: ty.clone(),
                check_mask: ExceptionCheckMask::NONE,
                span,
            },
            nm.clone(),
            *sec,
        ));
    }
}

/// Checks if `pl` matches a monitored `DataItemId` in `plan.data_hooks`.
///
/// # Arguments
///
/// * `pl` - Accessed [`HirPlace`].
/// * `access` - `ReadAccess` vs `WriteAccess`.
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Read hook sink.
/// * `writes` - Write hook sink.
pub(super) fn check_place_hook(
    pl: &HirPlace,
    access: PlaceAccessKind,
    plan: &UnitDebugInstrumentationPlan,
    reads: &mut Vec<(HirPlace, String, HirDeclRef)>,
    writes: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    for (sub_e, _) in &pl.subscripts {
        collect_expr_reads(sub_e, plan, reads);
    }
    if let Some((nm, kind, sec)) = plan.data_hooks.get(&pl.item) {
        if access == PlaceAccessKind::WriteAccess {
            writes.push((pl.clone(), nm.clone(), *sec));
        } else if *kind == MonitoredRefKind::AllReferences {
            reads.push((pl.clone(), nm.clone(), *sec));
        }
    }
}

/// Scans an expression for `AllReferences` read hooks.
///
/// # Arguments
///
/// * `expr` - Inspected [`HirExpr`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Read hook sink.
pub(super) fn collect_expr_reads(
    expr: &HirExpr,
    plan: &UnitDebugInstrumentationPlan,
    reads: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    let mut dummy_writes = Vec::new();
    match expr {
        HirExpr::Place(pl) => {
            check_place_hook(
                pl,
                PlaceAccessKind::ReadAccess,
                plan,
                reads,
                &mut dummy_writes,
            );
        }
        HirExpr::Neg(inner) => collect_expr_reads(inner, plan, reads),
        HirExpr::Binary { lhs, rhs, .. } => {
            collect_expr_reads(lhs, plan, reads);
            collect_expr_reads(rhs, plan, reads);
        }
        HirExpr::M12Call(call) => {
            for a in &call.args {
                if let coblang_hir::HirM12Arg::Expr(e) = a {
                    collect_expr_reads(e, plan, reads);
                } else if let coblang_hir::HirM12Arg::RawStoragePlace(pl) = a {
                    check_place_hook(
                        pl,
                        PlaceAccessKind::ReadAccess,
                        plan,
                        reads,
                        &mut dummy_writes,
                    );
                }
            }
        }
        _ => {}
    }
}

/// Scans a condition for `AllReferences` read hooks.
///
/// # Arguments
///
/// * `cond` - Inspected [`coblang_hir::HirCondition`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Read hook sink.
pub(super) fn collect_cond_reads(
    cond: &coblang_hir::HirCondition,
    plan: &UnitDebugInstrumentationPlan,
    reads: &mut Vec<(HirPlace, String, HirDeclRef)>,
) {
    match cond {
        coblang_hir::HirCondition::Compare { lhs, rhs, .. } => {
            collect_expr_reads(lhs, plan, reads);
            collect_expr_reads(rhs, plan, reads);
        }
        coblang_hir::HirCondition::Not(inner) => collect_cond_reads(inner, plan, reads),
        coblang_hir::HirCondition::And(a, b)
        | coblang_hir::HirCondition::Xor(a, b)
        | coblang_hir::HirCondition::Or(a, b) => {
            collect_cond_reads(a, plan, reads);
            collect_cond_reads(b, plan, reads);
        }
        _ => {}
    }
}

/// Extracts the primary [`SourceSpan`] of a [`HirStmt`] for `DEBUG-LINE` attribution.
///
/// # Arguments
///
/// * `stmt` - Target [`HirStmt`].
#[must_use]
pub(super) fn stmt_primary_span(stmt: &HirStmt) -> SourceSpan {
    match stmt {
        HirStmt::Move { span, .. }
        | HirStmt::Initialize { span, .. }
        | HirStmt::AssignArith { span, .. }
        | HirStmt::Display { span, .. }
        | HirStmt::DisplayGuarded { span, .. }
        | HirStmt::DisplayEnv { span, .. }
        | HirStmt::If { span, .. }
        | HirStmt::Sentence { span, .. }
        | HirStmt::PerformRange { span, .. }
        | HirStmt::Loop { span, .. }
        | HirStmt::Jump { span, .. }
        | HirStmt::Alter { span, .. }
        | HirStmt::FlowExit { span, .. }
        | HirStmt::SetSwitch { span, .. }
        | HirStmt::Cancel { span, .. }
        | HirStmt::Return { span, .. }
        | HirStmt::Free { span, .. }
        | HirStmt::SetTurn(HirSetTurnStmt { span, .. })
        | HirStmt::SetLastExceptionOff { span }
        | HirStmt::Raise(HirRaiseStmt { span, .. })
        | HirStmt::Resume(HirResumeStmt { span, .. })
        | HirStmt::CheckException(coblang_hir::HirCheckExceptionStmt { span, .. })
        | HirStmt::HighLevelOp { span, .. } => *span,
        HirStmt::DivideRemainder(s) => s.span,
        HirStmt::SortTable(s) => s.span,
        HirStmt::Comm(s) => s.span(),
        HirStmt::Call(s) => s.span,
        HirStmt::Accept(s) => s.span,
        HirStmt::StringVerb(s) => s.span,
        HirStmt::Unstring(s) => s.span,
        HirStmt::Inspect(s) => s.span,
        HirStmt::SetPointer(s) => s.span,
        HirStmt::Allocate(s) => s.span,
        HirStmt::FileOpen(s) => s.span,
        HirStmt::FileClose(s) => s.span,
        HirStmt::FileRead(s) => s.span,
        HirStmt::FileWrite(s) => s.span,
        HirStmt::FileRewrite(s) => s.span,
        HirStmt::FileDelete(s) => s.span,
        HirStmt::FileDeletePhysical(s) => s.span,
        HirStmt::FileStart(s) => s.span,
        HirStmt::FileUnlock(s) => s.span,
        HirStmt::SortFile(s) => s.span,
        HirStmt::MergeFile(s) => s.span,
        HirStmt::ReleaseRecord(s) => s.span,
        HirStmt::ReturnRecord(s) => s.span,
        HirStmt::DebugTrace(s) => s.span,
        HirStmt::M18(s) => s.span(),
        HirStmt::M19(s) => s.span(),
        HirStmt::M20(s) => s.span(),
        HirStmt::AltEntry(s) => s.span,
    }
}

/// Appends a synthetic `77` `WorkingStorage` scratch [`HirDataItem`] and returns its [`HirPlace`].
///
/// # Arguments
///
/// * `items` - Unit `HirDataItem` arena.
/// * `scope` - Owning [`coblang_common::ScopeId`].
/// * `ty` - Scratch [`HirType`].
/// * `byte_size` - Byte width of `ty`.
/// * `span` - Synthetic [`SourceSpan`].
pub(super) fn push_scratch_item_place(
    items: &mut Vec<HirDataItem>,
    scope: coblang_common::ScopeId,
    ty: HirType,
    byte_size: u32,
    span: SourceSpan,
) -> HirPlace {
    let item_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
    items.push(HirDataItem {
        id: item_id,
        scope,
        name: None,
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: ty.clone(),
        byte_offset: ByteOffset::ZERO,
        total_byte_size: byte_size,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span,
    });
    HirPlace {
        item: item_id,
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::NONE,
        span,
    }
}

/// Allocates reusable `WorkingStorage` scratch items for `**`/`/` `EC-SIZE-*` hoisting on `Gnu`/`Cobol2023` units.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `observes_ec` - Whether the unit has `EC-*` declaratives, `>>TURN`/`-fec=`, `RAISE`, or `EXCEPTION-*` intrinsics.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
pub(super) fn allocate_arith_ec_scratch_pool(
    ctx: &mut UnitLowerCtx<'_>,
    observes_ec: bool,
) -> Result<Option<ArithEcScratchPool>> {
    if !matches!(
        ctx.dialect.base_dialect,
        Dialect::Gnu | Dialect::Default | Dialect::Cobol2023
    ) {
        return Ok(None);
    }
    if ctx.dialect.base_dialect == Dialect::Cobol2023 && !observes_ec {
        return Ok(None);
    }
    let dialect_mode = if ctx.dialect.base_dialect == Dialect::Cobol2023 {
        ArithEcDialectMode::Cobol2023
    } else if crate::lower_hir::is_arithmetic_osvs(ctx.dialect) {
        ArithEcDialectMode::GnuOsVs
    } else {
        ArithEcDialectMode::GnuStandard
    };
    let digits = coblang_common::DigitCount::try_new(38).unwrap_or(coblang_common::DigitCount::ONE);
    let scale = ScaleFactor::try_new(9).unwrap_or(ScaleFactor::ZERO);
    let dec_ty = HirType::PackedDecimal {
        digits,
        scale,
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };
    let synth_span = SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    let mut dec_slots = Vec::with_capacity(8);
    for _ in 0..8 {
        dec_slots.push(push_scratch_item_place(
            &mut ctx.layout.items,
            ctx.scope,
            dec_ty.clone(),
            20,
            synth_span,
        ));
    }
    let flag_ty = HirType::Alphanumeric {
        byte_len: 1,
        justified: JustifiedSpec::Left,
    };
    let flag_slot =
        push_scratch_item_place(&mut ctx.layout.items, ctx.scope, flag_ty, 1, synth_span);
    let sym_zero = ctx.builtins_get("0");
    let sym_one = ctx.builtins_get("1");
    let sym_compute = ctx.builtins_get("COMPUTE");
    let loc_sym = ctx.unit_name;
    let mut pow10_syms = Vec::new();
    let mut neg_pow10_syms = Vec::new();
    if dialect_mode == ArithEcDialectMode::Cobol2023 {
        pow10_syms.reserve(19);
        neg_pow10_syms.reserve(19);
        let mut cur = 1_u128;
        for _ in 0..=18 {
            let pos_s = cur.to_string();
            let neg_s = format!("-{pos_s}");
            pow10_syms.push(ctx.interner.intern(&pos_s)?);
            neg_pow10_syms.push(ctx.interner.intern(&neg_s)?);
            cur *= 10;
        }
    }
    Ok(Some(ArithEcScratchPool {
        dec_slots,
        flag_slot,
        sym_zero,
        sym_one,
        sym_compute,
        loc_sym,
        dialect_mode,
        pow10_syms,
        neg_pow10_syms,
    }))
}

/// Applies `EC-SIZE-EXPONENTIATION` and `EC-SIZE-ZERO-DIVIDE` hoisting across `entry_stmts` and `procedures`.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable pre-paragraph statement vector.
/// * `procedures` - Mutable unit procedure slice.
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
pub(super) fn apply_arith_ec_hoisting(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    pool: &ArithEcScratchPool,
    plan: &UnitDebugInstrumentationPlan,
) {
    *entry_stmts = hoist_arith_ec_block(std::mem::take(entry_stmts), "", pool);
    let mut cur_sec: Option<String> = None;
    for para in procedures.iter_mut().take(normal_proc_cnt as usize) {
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
            hoist_arith_ec_block(std::mem::take(&mut para.statements), &proc_lbl, pool);
    }
}

/// Returns `true` if `expr` or any nested subscript/refmod contains `HirBinOp::Pow` or `HirBinOp::Div`.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
#[must_use]
pub(super) fn expr_has_pow_or_div(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Binary {
            op: HirBinOp::Pow | HirBinOp::Div,
            ..
        } => true,
        HirExpr::Binary { lhs, rhs, .. } => expr_has_pow_or_div(lhs) || expr_has_pow_or_div(rhs),
        HirExpr::Neg(operand) => expr_has_pow_or_div(operand),
        HirExpr::Place(pl) => place_has_pow_or_div(pl),
        _ => false,
    }
}

/// Returns `true` if any subscript or refmod expression in `pl` contains `Pow` or `Div`.
///
/// # Arguments
///
/// * `pl` - Candidate [`HirPlace`].
#[must_use]
pub(super) fn place_has_pow_or_div(pl: &HirPlace) -> bool {
    pl.subscripts.iter().any(|(e, _)| expr_has_pow_or_div(e))
        || pl.refmod.as_ref().is_some_and(|rm| {
            expr_has_pow_or_div(&rm.offset)
                || rm.length.as_ref().is_some_and(|l| expr_has_pow_or_div(l))
        })
}

/// Returns `true` if `cond` contains `Pow` or `Div`.
///
/// # Arguments
///
/// * `cond` - Candidate [`coblang_hir::HirCondition`].
#[must_use]
pub(super) fn cond_has_pow_or_div(cond: &coblang_hir::HirCondition) -> bool {
    match cond {
        coblang_hir::HirCondition::Compare { lhs, rhs, .. } => {
            expr_has_pow_or_div(lhs) || expr_has_pow_or_div(rhs)
        }
        coblang_hir::HirCondition::Not(inner) => cond_has_pow_or_div(inner),
        coblang_hir::HirCondition::And(a, b)
        | coblang_hir::HirCondition::Xor(a, b)
        | coblang_hir::HirCondition::Or(a, b) => cond_has_pow_or_div(a) || cond_has_pow_or_div(b),
        _ => false,
    }
}

/// Rewrites `stmts` to hoist `Pow`/`Div` from subscripts, refmods, and conditions and normalize `0 ** neg`.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
pub(super) fn hoist_arith_ec_block(
    stmts: Vec<HirStmt>,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: hoist_arith_ec_block(body, proc_lbl, pool),
                    span,
                });
            }
            HirStmt::If {
                mut cond,
                then_body,
                else_body,
                span,
            } => {
                if cond_has_pow_or_div(&cond) {
                    let mut next_slot = 0_usize;
                    hoist_cond_pow_div(&mut cond, span, proc_lbl, pool, &mut next_slot, &mut out);
                }
                out.push(HirStmt::If {
                    cond,
                    then_body: hoist_arith_ec_block(then_body, proc_lbl, pool),
                    else_body: hoist_arith_ec_block(else_body, proc_lbl, pool),
                    span,
                });
            }
            HirStmt::Loop {
                kind,
                test_before,
                mut until,
                mut body,
                cycle_step,
                span,
            } => {
                body = hoist_arith_ec_block(body, proc_lbl, pool);
                let cycle_step = hoist_arith_ec_block(cycle_step, proc_lbl, pool);
                if cond_has_pow_or_div(&until) {
                    let mut pre = Vec::new();
                    let mut next_slot = 0_usize;
                    hoist_cond_pow_div(&mut until, span, proc_lbl, pool, &mut next_slot, &mut pre);
                    if test_before == coblang_hir::HirLoopTest::Before {
                        out.extend(pre.iter().cloned());
                    }
                    body.extend(pre);
                }
                out.push(HirStmt::Loop {
                    kind,
                    test_before,
                    until,
                    body,
                    cycle_step,
                    span,
                });
            }
            other => hoist_assign_or_display_arith_ec(other, proc_lbl, pool, &mut out),
        }
    }
    out
}

/// Hoists `Pow`/`Div` subscripts and refmods on `Move`, `AssignArith`, `Display`, `DisplayGuarded`, or forwards plain statements unchanged.
///
/// # Arguments
///
/// * `stmt` - Non-branch [`HirStmt`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn hoist_assign_or_display_arith_ec(
    stmt: HirStmt,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    out: &mut Vec<HirStmt>,
) {
    match stmt {
        HirStmt::Move {
            mut src,
            mut dst,
            span,
        } => {
            let mut next_slot = 0_usize;
            if expr_has_pow_or_div(&src) {
                hoist_places_in_expr(&mut src, span, proc_lbl, pool, &mut next_slot, out);
            }
            if place_has_pow_or_div(&dst) {
                hoist_place_subs_and_refmod(&mut dst, span, proc_lbl, pool, &mut next_slot, out);
            }
            out.push(HirStmt::Move { src, dst, span });
        }
        HirStmt::AssignArith {
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            span,
        } => {
            hoist_assign_arith_stmt(
                targets,
                expr,
                (on_size_error, not_on_size_error),
                span,
                proc_lbl,
                pool,
                out,
            );
        }
        HirStmt::Display {
            mut operands,
            device,
            advancing,
            span,
        } => {
            hoist_expr_slice_places(&mut operands, span, proc_lbl, pool, out);
            out.push(HirStmt::Display {
                operands,
                device,
                advancing,
                span,
            });
        }
        HirStmt::DisplayGuarded {
            mut operands,
            device,
            advancing,
            on_exception,
            not_on_exception,
            span,
        } => {
            hoist_expr_slice_places(&mut operands, span, proc_lbl, pool, out);
            out.push(HirStmt::DisplayGuarded {
                operands,
                device,
                advancing,
                on_exception: hoist_arith_ec_block(on_exception, proc_lbl, pool),
                not_on_exception: hoist_arith_ec_block(not_on_exception, proc_lbl, pool),
                span,
            });
        }
        other => out.push(other),
    }
}

/// Hoists `Pow`/`Div` subscripts and refmods inside each [`HirExpr`] of `operands`.
///
/// # Arguments
///
/// * `operands` - Mutable [`HirExpr`] slice.
/// * `span` - Enclosing statement [`SourceSpan`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `out` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn hoist_expr_slice_places(
    operands: &mut [HirExpr],
    span: SourceSpan,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    out: &mut Vec<HirStmt>,
) {
    let mut next_slot = 0_usize;
    for op in operands {
        if expr_has_pow_or_div(op) {
            hoist_places_in_expr(op, span, proc_lbl, pool, &mut next_slot, out);
        }
    }
}

/// Hoists `Pow`/`Div` places, normalizes `0 ** neg`, and emits ISO 2023 `EC-SIZE-TRUNCATION` checks for an `AssignArith` statement.
///
/// # Arguments
///
/// * `targets` - Target `(HirPlace, HirRounding)` pairs.
/// * `expr` - Arithmetic [`HirExpr`].
/// * `handlers` - `(on_size_error, not_on_size_error)` statement blocks.
/// * `span` - Statement [`SourceSpan`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `out` - Output [`HirStmt`] accumulator.
pub(super) fn hoist_assign_arith_stmt(
    mut targets: Vec<(HirPlace, HirRounding)>,
    mut expr: HirExpr,
    handlers: (Vec<HirStmt>, Vec<HirStmt>),
    span: SourceSpan,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    out: &mut Vec<HirStmt>,
) {
    let (on_size_error, not_on_size_error) = handlers;
    let mut next_slot = 0_usize;
    if expr_has_pow_or_div(&expr) {
        hoist_places_in_expr(&mut expr, span, proc_lbl, pool, &mut next_slot, out);
        normalize_direct_pow_zero_neg(&mut expr, span, pool, &mut next_slot, out);
    }
    for (tgt, _) in &mut targets {
        if place_has_pow_or_div(tgt) {
            hoist_place_subs_and_refmod(tgt, span, proc_lbl, pool, &mut next_slot, out);
        }
    }
    if (pool.dialect_mode == ArithEcDialectMode::Cobol2023)
        & on_size_error.is_empty()
        & not_on_size_error.is_empty()
        & !expr_uses_float_place(&expr)
        && let Some(min_k) = targets
            .iter()
            .filter_map(|(t, _)| target_fixed_int_digits(&t.effective_ty))
            .min()
    {
        let pos_sym = pool.pow10_syms.get(min_k).copied().unwrap_or(pool.sym_one);
        let neg_sym = pool
            .neg_pow10_syms
            .get(min_k)
            .copied()
            .unwrap_or(pool.sym_one);
        let t_wide = next_scratch_dec(pool, &mut next_slot, span);
        emit_iso2023_truncation_assign(
            Iso2023TruncAssignReq {
                targets,
                t_wide,
                expr,
                pos_sym,
                neg_sym,
            },
            proc_lbl,
            pool,
            span,
            out,
        );
        return;
    }
    out.push(HirStmt::AssignArith {
        targets,
        expr,
        on_size_error: hoist_arith_ec_block(on_size_error, proc_lbl, pool),
        not_on_size_error: hoist_arith_ec_block(not_on_size_error, proc_lbl, pool),
        span,
    });
}

/// Allocates the next scratch decimal [`HirPlace`] from `pool` (clamped to the last slot on deep nesting).
///
/// # Arguments
///
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable per-statement slot cursor.
/// * `span` - Source span stamped onto the returned [`HirPlace`].
#[must_use]
pub(super) fn next_scratch_dec(
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    span: SourceSpan,
) -> HirPlace {
    let max_idx = pool.dec_slots.len().saturating_sub(1);
    let idx = (*next_slot).min(max_idx);
    *next_slot = next_slot.saturating_add(1);
    let mut pl = pool.dec_slots.get(idx).unwrap_or(&pool.flag_slot).clone();
    pl.span = span;
    pl
}

/// Builds a decimal literal [`HirExpr::Const`] for `sym` (`0` or `1`).
///
/// # Arguments
///
/// * `sym` - Interned decimal literal text.
/// * `span` - Source span.
#[must_use]
pub(super) const fn dec_const_sym(sym: SymbolId, span: SourceSpan) -> HirExpr {
    HirExpr::Const {
        value: HirConstValue::Decimal {
            text: sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span,
    }
}

/// Rewrites direct `Pow(lhs, rhs)` inside `AssignArith.expr` so `0 ** neg` becomes `0 ** 0` (`EC-SIZE-EXPONENTIATION`).
///
/// # Arguments
///
/// * `expr` - Mutable [`HirExpr`] subtree.
/// * `span` - Enclosing statement span.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `pre` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn normalize_direct_pow_zero_neg(
    expr: &mut HirExpr,
    span: SourceSpan,
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    pre: &mut Vec<HirStmt>,
) {
    match expr {
        HirExpr::Binary {
            op: HirBinOp::Pow,
            lhs,
            rhs,
            span: pspan,
        } => {
            normalize_direct_pow_zero_neg(lhs, span, pool, next_slot, pre);
            normalize_direct_pow_zero_neg(rhs, span, pool, next_slot, pre);
            let t_base = next_scratch_dec(pool, next_slot, span);
            let t_exp = next_scratch_dec(pool, next_slot, span);
            let zero_e = dec_const_sym(pool.sym_zero, span);
            pre.push(HirStmt::AssignArith {
                targets: vec![(t_base.clone(), HirRounding::Truncate)],
                expr: (**lhs).clone(),
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span,
            });
            pre.push(HirStmt::AssignArith {
                targets: vec![(t_exp.clone(), HirRounding::Truncate)],
                expr: (**rhs).clone(),
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span,
            });
            pre.push(HirStmt::If {
                cond: coblang_hir::HirCondition::And(
                    Box::new(coblang_hir::HirCondition::Compare {
                        op: HirRelOp::Eq,
                        lhs: HirExpr::Place(t_base.clone()),
                        rhs: zero_e.clone(),
                    }),
                    Box::new(coblang_hir::HirCondition::Compare {
                        op: HirRelOp::Lt,
                        lhs: HirExpr::Place(t_exp.clone()),
                        rhs: zero_e.clone(),
                    }),
                ),
                then_body: vec![HirStmt::Move {
                    src: zero_e,
                    dst: t_exp.clone(),
                    span,
                }],
                else_body: Vec::new(),
                span,
            });
            **lhs = HirExpr::Place(t_base);
            **rhs = HirExpr::Place(t_exp);
            _ = pspan;
        }
        HirExpr::Binary { lhs, rhs, .. } => {
            normalize_direct_pow_zero_neg(lhs, span, pool, next_slot, pre);
            normalize_direct_pow_zero_neg(rhs, span, pool, next_slot, pre);
        }
        HirExpr::Neg(operand) => {
            normalize_direct_pow_zero_neg(operand, span, pool, next_slot, pre);
        }
        _ => {}
    }
}

/// Hoists `Pow`/`Div` inside `HirPlace` subscripts and refmod expressions referenced inside `expr`.
///
/// # Arguments
///
/// * `expr` - Mutable [`HirExpr`] subtree.
/// * `span` - Enclosing statement span.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `next_slot` - Mutable scratch slot cursor.
/// * `pre` - Output hoisted [`HirStmt`] accumulator.
pub(super) fn hoist_places_in_expr(
    expr: &mut HirExpr,
    span: SourceSpan,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    next_slot: &mut usize,
    pre: &mut Vec<HirStmt>,
) {
    match expr {
        HirExpr::Place(pl) => {
            if place_has_pow_or_div(pl) {
                hoist_place_subs_and_refmod(pl, span, proc_lbl, pool, next_slot, pre);
            }
        }
        HirExpr::Binary { lhs, rhs, .. } => {
            hoist_places_in_expr(lhs, span, proc_lbl, pool, next_slot, pre);
            hoist_places_in_expr(rhs, span, proc_lbl, pool, next_slot, pre);
        }
        HirExpr::Neg(operand) => {
            hoist_places_in_expr(operand, span, proc_lbl, pool, next_slot, pre);
        }
        _ => {}
    }
}
