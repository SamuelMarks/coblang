//! Milestone M13 `>>TURN` directives, `RAISE`/`RESUME`, `DECLARATIVES` (`USE AFTER EXCEPTION`
//! & cross-declarative control-flow validation), and NIST CCVS-85 `DB` Debug Module (`USE FOR DEBUGGING`
//! + `DEBUG-ITEM`) semantic analyzer and HIR instrumenter for `coblang-sema`.

/// Submodule `arith_and_bounds_ec` of `m13_exceptions`.
mod arith_and_bounds_ec;
/// Submodule `debug_and_trace` of `m13_exceptions`.
mod debug_and_trace;
/// Submodule `declaratives` of `m13_exceptions`.
mod declaratives;
/// Submodule `profiling` of `m13_exceptions`.
mod profiling;
/// Submodule `profiling_ext` of `m13_exceptions`.
mod profiling_ext;
/// Submodule `raise_resume` of `m13_exceptions`.
mod raise_resume;
/// Submodule `turn_directives` of `m13_exceptions`.
mod turn_directives;

use crate::lower_hir::UnitLowerCtx;
use coblang_common::{
    DataItemId, Dialect, FileConnectorId, FileId, ProcedureId, ProgramUnitId, Result, SourceSpan,
    SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};
use coblang_hir::{
    HirConstValue, HirDataItem, HirDebugCompileMode, HirDebugContents, HirDebugTraceStmt,
    HirDeclRef, HirEcDeclarativeRule, HirExpr, HirFigurative, HirM13UnitSpec, HirParagraph,
    HirPlace, HirRaiseStmt, HirRaiseTarget, HirResumeStmt, HirResumeTarget, HirRounding,
    HirSetTurnStmt, HirStmt, HirStorageSection, HirTurnMode, HirTurnTarget, HirType,
};
use coblang_pp::{TurnCheckingState, TurnDirectiveRecord};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_syntax::ast::{
    Condition, DataRefModifier, DebuggingMode, Expr, ProcedureDivision, QualifiedName, Stmt,
};
use std::collections::{BTreeMap, BTreeSet};

use self::arith_and_bounds_ec::{
    allocate_arith_ec_scratch_pool, apply_arith_ec_hoisting, stmt_primary_span,
};
use self::debug_and_trace::{apply_prof_instrumentation, make_rt_hook_stmt};
use self::declaratives::{
    apply_flow_check_instrumentation, bump_cobol2023_dbg_odo_block, emit_raise_exception_object,
    format_debug_line_tag, instrument_stmt_block, last_leaf_stmt_span, lookup_proc_debug_hook,
    resolve_exception_object_reg_place,
};
use self::profiling::{
    apply_iso2023_io_status_sync, apply_trace_instrumentation, is_user_entry_stmt,
    resolve_unit_trace_modes, unit_has_set_trace_cont, unit_may_trace_procs,
};
use self::profiling_ext::apply_dump_and_memcheck_instrumentation;
use self::raise_resume::{collect_proc_div_qualified_drefs, stmt_observes_last_exception};
use self::turn_directives::{
    classify_non_ec_turn_token, collect_unit_declaratives, configure_cobol2023_debug_item_odo,
    init_unit_debug_plan, initial_unit_ec_size_codes, widen_debug_item_contents,
};

/// Dialect arithmetic mode governing `EC-SIZE-*` expression hoisting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithEcDialectMode {
    /// Standard `GnuCOBOL` decimal intermediate precision.
    GnuStandard,
    /// IBM OS/VS (`-farithmetic-osvs`) `dmax`-truncated intermediate precision.
    GnuOsVs,
    /// `ISO/IEC 1989:2023` fixed-point `EC-SIZE-TRUNCATION` recording.
    Cobol2023,
}

/// Scratch `WorkingStorage` places used when hoisting `**` and `/` out of subscripts, refmods, and conditions.
#[derive(Debug, Clone)]
pub struct ArithEcScratchPool {
    /// Pre-allocated signed fixed-point scratch places (`PIC S9(18)V9(9) COMP-3`).
    pub dec_slots: Vec<HirPlace>,
    /// 1-byte `'0'`/`'1'` flag place recording whether a subscript arithmetic op raised `EC-SIZE-*`.
    pub flag_slot: HirPlace,
    /// Interned `"0"` literal symbol.
    pub sym_zero: SymbolId,
    /// Interned `"1"` literal symbol.
    pub sym_one: SymbolId,
    /// Interned `"COMPUTE"` verb symbol.
    pub sym_compute: SymbolId,
    /// Interned unit location fallback symbol.
    pub loc_sym: SymbolId,
    /// Active dialect arithmetic policy for expression hoisting and fixed-point truncation.
    pub dialect_mode: ArithEcDialectMode,
    /// Interned positive powers of 10 (`10^0 ..= 10^18`) for `Cobol2023` truncation bounds.
    pub pow10_syms: Vec<SymbolId>,
    /// Interned negative powers of 10 (`-10^0 ..= -10^18`) for `Cobol2023` truncation bounds.
    pub neg_pow10_syms: Vec<SymbolId>,
}

/// Contiguous `DataItemId` remapping and ODO descriptor for standalone `Cobol2023` `DEBUG-ITEM` units (`75` -> `76` on `MOVE`).
#[derive(Debug, Clone)]
pub struct Cobol2023DbgOdoSpec {
    /// Contiguous synthesized `01 DEBUG-ITEM` [`DataItemId`].
    pub new_root_id: DataItemId,
    /// Contiguous synthesized `02 DEBUG-CONTENTS` [`DataItemId`].
    pub new_contents_id: DataItemId,
    /// Old-to-new [`DataItemId`] map for `01 DEBUG-ITEM` and all its `02` children.
    pub id_remap: BTreeMap<DataItemId, DataItemId>,
    /// Synthesized `77` ODO length [`DataItemId`] (`75` initial, `76` after `MOVE`).
    pub odo_id: DataItemId,
    /// Interned `"76"` decimal literal symbol.
    pub sym_76: SymbolId,
}

/// Pre-resolved `-fdump` variable registration hook for a single unit data item or `OCCURS` element.
#[derive(Debug, Clone)]
pub struct DumpVarHookSpec {
    /// Section ABI code (`0` = `FILE`, `1` = `WORKING-STORAGE`, `2` = `LOCAL-STORAGE`, `3` = `LINKAGE`).
    pub section_code: i64,
    /// Packed `(level, DumpValueSpec)` descriptor word (`s2`).
    pub level_flags: i64,
    /// Packed `(extra_byte_offset << 32) | slot_id` word (`s3`).
    pub slot_and_offset: i64,
    /// Whether this binding resolves through a pointer-backed (`BasedStorage` or `Linkage`) root.
    pub is_dynamic_base: bool,
    /// Encoded `"{fd_name}\t{item_name}\t{subs_csv}"` (or `"\x01FD_STATUS\t{fd_name}"`).
    pub display_name: String,
    /// Null-tolerant [`HirPlace`] used to read live storage address and length.
    pub place: HirPlace,
}

/// Pre-resolved `-fmemory-check` 8-byte guard canary hook allocated after a Working-Storage root.
#[derive(Debug, Clone)]
pub struct MemGuardHookSpec {
    /// Preceding Working-Storage root item name.
    pub after_item_name: String,
    /// Synthesized 8-byte canary [`HirPlace`].
    pub canary_place: HirPlace,
}

/// Bitmask of orthogonal compiler instrumentation switches enabled on a [`UnitDebugInstrumentationPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnitDebugFeatureFlags(u16);

/// Per-unit resolved `USE FOR DEBUGGING` rules used to instrument `HirProgram` statements & procedures.
#[derive(Debug, Clone)]
pub struct UnitDebugInstrumentationPlan {
    /// Whether `SOURCE-COMPUTER ... WITH DEBUGGING MODE` is active on this unit.
    pub debugging_mode: HirDebugCompileMode,
    /// `01 DEBUG-ITEM` root `DataItemId` in this unit's `data_items`.
    pub debug_item: Option<DataItemId>,
    /// Optional `USE FOR DEBUGGING ON ALL PROCEDURES` declarative target.
    pub all_procedures: Option<HirDeclRef>,
    /// Specific `USE FOR DEBUGGING ON proc-name` map (`ProcedureId -> (proc_name_str, HirDeclRef)`).
    pub proc_hooks: BTreeMap<ProcedureId, (String, HirDeclRef)>,
    /// Procedure display names indexed by `ProcedureId` (for `ALL PROCEDURES` and `ALTER`).
    pub proc_names: BTreeMap<ProcedureId, String>,
    /// Original-case procedure names indexed by `ProcedureId` (for `-fprof` and `-ftrace`).
    pub proc_orig_names: BTreeMap<ProcedureId, String>,
    /// Original-case alternate `ENTRY` literal names indexed by [`SymbolId`].
    pub alt_entry_names: BTreeMap<SymbolId, String>,
    /// Original-case `PROGRAM-ID` / `FUNCTION-ID` name.
    pub unit_orig_name: String,
    /// Unit declaration [`SourceSpan`] (`PROGRAM-ID` header span).
    pub unit_decl_span: SourceSpan,
    /// Monitored `DataItemId -> (display_name, all_references, HirDeclRef)` map.
    pub data_hooks: BTreeMap<DataItemId, (String, MonitoredRefKind, HirDeclRef)>,
    /// Monitored `DataItemId -> HirType` map used to construct `BASED`/`LINKAGE` debug places.
    pub data_item_tys: BTreeMap<DataItemId, HirType>,
    /// Monitored `FileConnectorId -> HirDeclRef` map (`USE FOR DEBUGGING ON file-name`).
    pub file_hooks: Vec<(FileConnectorId, HirDeclRef)>,
    /// Detailed file debug hook metadata (`FileConnectorId -> (file_name, first_record_place, HirDeclRef)`).
    pub file_hook_info: BTreeMap<FileConnectorId, (String, Option<HirPlace>, HirDeclRef)>,
    /// `ProcedureId`s belonging to `USE FOR DEBUGGING` declarative sections (excluded from target & body instrumentation).
    pub debug_decl_pids: BTreeSet<u32>,
    /// Site-qualified `DEBUG-NAME` overrides keyed by `(file_id, start_offset)` for qualified `DataRef`s.
    pub site_qual_names: BTreeMap<(FileId, u32), String>,
    /// Optional contiguous ODO remapping spec for `Cobol2023` standalone `DEBUG-ITEM` (`75` -> `76` on `MOVE`).
    pub cobol2023_dbg_odo: Option<Cobol2023DbgOdoSpec>,
    /// Optional scratch pool for hoisting `EC-SIZE-EXPONENTIATION` and `EC-SIZE-ZERO-DIVIDE`.
    pub arith_ec_pool: Option<ArithEcScratchPool>,
    /// Bitmask of active runtime debug, trace, dump, profiling, and flow-check instrumentation switches.
    pub feature_flags: UnitDebugFeatureFlags,
    /// Ordered `-fdump` variable descriptors registered on module entry.
    pub dump_vars: Vec<DumpVarHookSpec>,
    /// `FileConnectorId -> original_fd_name` map used to emit `\x01FD_OPEN` / `\x01FD_CLOSE` hooks under `-fdump`.
    pub dump_file_names: BTreeMap<FileConnectorId, String>,
    /// Ordered `-fmemory-check` canary slots initialized on module entry and checked on statements.
    pub mem_guards: Vec<MemGuardHookSpec>,
    /// `Cobol2023` `FILE STATUS` connectors (`FileConnectorId -> (file_name, status_place)`) synchronized into `LAST EXCEPTION`.
    pub iso2023_io_status_hooks: BTreeMap<FileConnectorId, (String, HirPlace)>,
    /// Optional span of the last `DECLARATIVES` section header (used to anchor `Entry:` at `END DECLARATIVES`).
    pub decl_anchor_span: Option<SourceSpan>,
}

/// Scope of data-item monitoring in `USE FOR DEBUGGING ON [ALL REFERENCES OF] identifier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonitoredRefKind {
    /// `USE FOR DEBUGGING ON identifier` (write/modification hooks).
    WriteOnly,
    /// `USE FOR DEBUGGING ON ALL REFERENCES OF identifier` (read + write hooks).
    AllReferences,
}

/// Validates unit-scoped `>>TURN` directives (`syn_misc/0074_turn_directive`) and returns ordered
/// `(byte_offset, HirSetTurnStmt)` records lying inside `unit_span`.
///
/// # Arguments
///
/// * `turn_records` - Compilation-group [`TurnDirectiveRecord`] list from `coblang-pp`.
/// * `unit_span` - Enclosing unit [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn collect_unit_turn_directives(
    turn_records: &[TurnDirectiveRecord],
    unit_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(u32, HirSetTurnStmt)> {
    let unit_start = unit_span.start.as_u32();
    let unit_end = unit_start.saturating_add(unit_span.len.as_u32());
    let mut out = Vec::new();

    let init_codes = initial_unit_ec_size_codes(ctx.dialect);
    if !init_codes.is_empty() {
        out.push((
            unit_start,
            HirSetTurnStmt {
                target: HirTurnTarget::Codes(init_codes),
                mode: HirTurnMode::On,
                span: unit_span,
            },
        ));
    }

    for rec in turn_records {
        let off = rec.span.start.as_u32();
        if rec.span.file_id != unit_span.file_id || off > unit_end {
            continue;
        }
        let is_inherited_prefix = off < unit_start;
        let mode = match rec.state {
            TurnCheckingState::Disabled => HirTurnMode::Off,
            TurnCheckingState::Enabled => HirTurnMode::On,
            TurnCheckingState::EnabledWithLocation => HirTurnMode::OnWithLocation,
        };
        if rec.exception_names.is_empty() {
            continue;
        }

        let mut saw_all = false;
        let mut allows_file_names = false;
        let mut codes = Vec::new();
        let mut file_names = Vec::new();

        for raw_name in &rec.exception_names {
            let up = raw_name.trim().to_ascii_uppercase();
            if up == "EC-ALL" {
                saw_all = true;
                allows_file_names = false;
                continue;
            }
            if let Ok(ec) = ExceptionCode::from_cobol_name(&up) {
                allows_file_names = up == "EC-I-O" || up.starts_with("EC-I-O-");
                codes.push(ec.to_abi_id());
                continue;
            }
            if is_inherited_prefix {
                continue;
            }
            classify_non_ec_turn_token(
                raw_name,
                &up,
                allows_file_names,
                rec.span,
                &mut file_names,
                ctx,
            );
        }

        let target = if saw_all {
            HirTurnTarget::All
        } else if !codes.is_empty() && !file_names.is_empty() {
            HirTurnTarget::FileScoped { codes, file_names }
        } else if !codes.is_empty() {
            HirTurnTarget::Codes(codes)
        } else {
            continue;
        };

        out.push((
            off.max(unit_start),
            HirSetTurnStmt {
                target,
                mode,
                span: rec.span,
            },
        ));
    }

    out
}

/// Accumulator tracking duplicate debug targets and maximum `DEBUG-CONTENTS` byte width across `DECLARATIVES`.
#[derive(Default)]
struct DebugTargetAcc {
    /// Tracks duplicate `ALL PROCEDURES`.
    seen_all_procs: bool,
    /// Tracks duplicate resolved procedure targets.
    seen_debug_procs: BTreeSet<ProcedureId>,
    /// Ordered deferred `(pid, name_sym, span, target)` tuples for post-declarative conflict checking.
    deferred_proc_targets: Vec<(ProcedureId, SymbolId, SourceSpan, HirDeclRef)>,
    /// Tracks duplicate monitored data items.
    seen_debug_items: BTreeSet<DataItemId>,
    /// Tracks duplicate monitored file connectors.
    seen_debug_files: BTreeSet<FileConnectorId>,
    /// Maximum byte width across monitored data items and file records.
    max_debug_content_bytes: u32,
}

/// Builds Milestone M13 `EC-*` exception declarative rules and NIST `DB` debug instrumentation plan for a unit.
///
/// # Arguments
///
/// * `unit_id` - Owning [`ProgramUnitId`].
/// * `debug_mode` - AST `SOURCE-COMPUTER ... WITH DEBUGGING MODE` setting.
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `normal_proc_cnt` - Starting `ProcedureId` index of declarative sections.
/// * `inherited_ec_decls` - Parent unit's `EC-*` declaratives (filtered to `GLOBAL`).
/// * `ctx` - Active [`UnitLowerCtx`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] when symbol interning or scratch pool allocation fails.
pub(crate) fn build_m13_unit_rules(
    unit_id: ProgramUnitId,
    debug_mode: DebuggingMode,
    proc_div: &ProcedureDivision,
    normal_proc_cnt: u32,
    inherited_ec_decls: &[HirEcDeclarativeRule],
    ctx: &mut UnitLowerCtx<'_>,
) -> Result<(HirM13UnitSpec, UnitDebugInstrumentationPlan)> {
    let debugging_mode = match debug_mode {
        DebuggingMode::Disabled => HirDebugCompileMode::Disabled,
        DebuggingMode::Enabled => HirDebugCompileMode::WithDebuggingMode,
    };
    let dbg_sym = ctx.interner.lookup("DEBUG-ITEM").unwrap_or(ctx.unit_name);
    let mut debug_item = ctx
        .layout
        .items
        .iter()
        .find(|it| (it.scope, it.name) == (ctx.scope, Some(dbg_sym)))
        .map(|it| it.id);

    let mut plan = init_unit_debug_plan(debugging_mode, debug_item, proc_div, normal_proc_cnt, ctx);
    let (ec_declaratives, max_debug_content_bytes) = collect_unit_declaratives(
        unit_id,
        proc_div,
        normal_proc_cnt,
        inherited_ec_decls,
        &mut plan,
        ctx,
    );

    let observes_ec = !ec_declaratives.is_empty()
        || !ctx.unit_turns.is_empty()
        || proc_div_observes_last_exception(proc_div, ctx.interner);
    plan.arith_ec_pool = allocate_arith_ec_scratch_pool(ctx, observes_ec)?;

    if !plan.data_hooks.is_empty() {
        collect_proc_div_qualified_drefs(proc_div, ctx.interner, &mut plan.site_qual_names);
    }

    if let Some(root_id) = debug_item {
        let has_debug_decl = !plan.debug_decl_pids.is_empty();
        match (ctx.dialect.base_dialect, has_debug_decl) {
            (Dialect::Gnu | Dialect::Default, true) => {
                widen_debug_item_contents(
                    root_id,
                    max_debug_content_bytes.max(30),
                    &mut ctx.layout.items,
                );
            }
            (Dialect::Cobol2023, false) => {
                let sym_75 = ctx.interner.intern("75")?;
                let sym_76 = ctx.interner.intern("76")?;
                let odo_spec = configure_cobol2023_debug_item_odo(
                    root_id,
                    ctx.scope,
                    sym_75,
                    sym_76,
                    &mut ctx.layout.items,
                );
                debug_item = Some(odo_spec.new_root_id);
                plan.debug_item = Some(odo_spec.new_root_id);
                plan.cobol2023_dbg_odo = Some(odo_spec);
            }
            _ if max_debug_content_bytes > 76 => {
                widen_debug_item_contents(root_id, max_debug_content_bytes, &mut ctx.layout.items);
            }
            _ => {}
        }
    }

    let spec = HirM13UnitSpec {
        unit_id,
        debugging_mode,
        debug_item,
        ec_declaratives,
        file_debug_hooks: plan.file_hooks.clone(),
    };

    Ok((spec, plan))
}

/// Parameters for `push_cobol2023_debug_odo_tail`.
#[derive(Clone, Copy)]
struct Cobol2023OdoTailArgs {
    /// Owning program scope.
    scope: coblang_common::ScopeId,
    /// Storage section of `01 DEBUG-ITEM`.
    root_sec: HirStorageSection,
    /// Declaration span of `01 DEBUG-ITEM`.
    root_span: SourceSpan,
    /// Remapped `DEBUG-CONTENTS` item identifier.
    new_contents_id: DataItemId,
    /// Synthesized 1-byte `OCCURS DEPENDING ON` child element identifier.
    elem_id: DataItemId,
    /// Synthesized `77` ODO counter item identifier.
    odo_id: DataItemId,
    /// Interned `"75"` initial ODO length symbol.
    sym_75: SymbolId,
}

/// Lowers `Stmt::Raise` (`RAISE [EXCEPTION ec-name | obj]`) into [`HirStmt::Raise`] + [`HirStmt::CheckException`].
///
/// # Arguments
///
/// * `target` - Optional AST [`Expr`] target (`None` = `RAISE` re-raising `LAST EXCEPTION`).
/// * `span` - Statement [`SourceSpan`].
/// * `out` - Output [`HirStmt`] vector.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn lower_raise_stmt(
    target: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let hir_target = match target {
        None => HirRaiseTarget::LastException,
        Some(Expr::Data(dref))
            if (dref.modifier == DataRefModifier::Plain)
                & dref.name.qualifiers.is_empty()
                & dref.subscripts.is_empty()
                & dref.refmod.is_none() =>
        {
            let canon = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
            if let Ok(ec) = ExceptionCode::from_cobol_name(canon) {
                HirRaiseTarget::EcCode(ec.to_abi_id())
            } else if canon.starts_with("EC-") {
                let orig = ctx
                    .interner
                    .resolve_original(dref.name.base)
                    .unwrap_or(canon);
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(dref.span),
                    format!("unknown exception condition '{orig}' in RAISE"),
                ));
                HirRaiseTarget::EcCode(ExceptionCode::EcUser.to_abi_id())
            } else {
                let obj_expr = Expr::Data(dref.clone());
                emit_raise_exception_object(&obj_expr, span, out, ctx);
                HirRaiseTarget::EcCode(ExceptionCode::EcOoException.to_abi_id())
            }
        }
        Some(other_expr) => {
            emit_raise_exception_object(other_expr, span, out, ctx);
            HirRaiseTarget::EcCode(ExceptionCode::EcOoException.to_abi_id())
        }
    };
    if matches!(hir_target, HirRaiseTarget::EcCode(c) if c != ExceptionCode::EcOoException.to_abi_id())
        && let Some(exc_pl) = resolve_exception_object_reg_place(span, ctx)
    {
        let null_expr = HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null),
            span,
        };
        out.push(HirStmt::M20(Box::new(coblang_hir::HirM20Stmt::OoSetRef(
            Box::new((exc_pl, null_expr, span)),
        ))));
    }

    let location_sym = ctx.current_location_prefix_sym();
    let statement_sym = ctx.builtins_get("RAISE");
    out.push(HirStmt::Raise(HirRaiseStmt {
        target: hir_target,
        location_sym,
        statement_sym,
        span,
    }));
    out.push(HirStmt::CheckException(
        coblang_hir::HirCheckExceptionStmt {
            location_sym,
            statement_sym,
            span,
        },
    ));
}

/// Declarative context of a `RESUME` statement.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclarativeRegion {
    /// Outside `DECLARATIVES`.
    NormalBody,
    /// Inside `DECLARATIVES`.
    InDeclaratives,
}

/// Lowers `Stmt::Resume` (`RESUME [AT NEXT STATEMENT | AT proc-name]`) into [`HirStmt::Resume`].
///
/// # Arguments
///
/// * `target` - Optional AST [`QualifiedName`] (`None` = `NEXT STATEMENT`).
/// * `region` - Whether the `RESUME` statement appears inside `DECLARATIVES`.
/// * `normal_proc_cnt` - Boundary between normal procedures (`< normal_proc_cnt`) and declarative procedures.
/// * `span` - Statement [`SourceSpan`].
/// * `out` - Output [`HirStmt`] vector.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn lower_resume_stmt(
    target: Option<&QualifiedName>,
    region: DeclarativeRegion,
    normal_proc_cnt: u32,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if region == DeclarativeRegion::NormalBody {
        if ctx.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Relaxed {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::DialectExtension,
                Some(span),
                String::from("RESUME outside DECLARATIVES"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("RESUME may only be used inside DECLARATIVES"),
            ));
        }
    }
    let hir_target = match target {
        None => HirResumeTarget::NextStatement,
        Some(qname) => {
            let sec_qual = qname.qualifiers.first().copied();
            if let Some(pid) = ctx.symtab.resolve_procedure(
                ctx.scope,
                qname.base,
                sec_qual,
                qname.span,
                ctx.interner,
                ctx.sink,
            ) {
                if pid.as_u32() >= normal_proc_cnt {
                    let orig = ctx.interner.resolve_original(qname.base).unwrap_or("?");
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(qname.span),
                        format!("RESUME target '{orig}' must not be in DECLARATIVES"),
                    ));
                }
                HirResumeTarget::Procedure(pid)
            } else {
                HirResumeTarget::NextStatement
            }
        }
    };
    out.push(HirStmt::Resume(HirResumeStmt {
        target: hir_target,
        span,
    }));
}

/// Statement transfer kind referencing a procedure (`PERFORM` vs `GO TO` / `ALTER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcRefTransferKind {
    /// Out-of-line `PERFORM` (permitted to target non-debugging `DECLARATIVES`).
    Perform,
    /// `GO TO` or `ALTER` (forbidden from targeting `DECLARATIVES` from outside).
    GoToOrAlter,
}

/// Validates cross-boundary `PERFORM` / `GO TO` / `ALTER` procedure references against `DECLARATIVES`
/// (`syn_file/0017_declaratives_invalid_procedure_reference_1` and `0018_..._2`).
///
/// # Arguments
///
/// * `region` - Whether the referencing statement is inside `DECLARATIVES`.
/// * `transfer` - Whether the reference is `PERFORM` vs `GO TO`/`ALTER`.
/// * `target_pid` - Referenced [`ProcedureId`].
/// * `target_sym` - Referenced procedure symbol.
/// * `normal_proc_cnt` - Boundary between normal (`< normal_proc_cnt`) and declarative (`>= normal_proc_cnt`) procedures.
/// * `span` - Statement [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn validate_declarative_proc_ref(
    region: DeclarativeRegion,
    transfer: ProcRefTransferKind,
    target_pid: ProcedureId,
    target_sym: SymbolId,
    normal_proc_cnt: u32,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let tid = target_pid.as_u32();
    let orig = ctx
        .interner
        .resolve_original(target_sym)
        .unwrap_or("?")
        .to_owned();
    match (region, transfer) {
        (DeclarativeRegion::NormalBody, ProcRefTransferKind::GoToOrAlter)
            if tid >= normal_proc_cnt =>
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("invalid reference to '{orig}' (in DECLARATIVES)"),
            ));
        }
        (DeclarativeRegion::InDeclaratives, _) if tid < normal_proc_cnt => {
            let strict_iso = matches!(
                ctx.dialect.base_dialect,
                Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
            ) && ctx.dialect.explicit_relax_syntax
                != coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
            let disp = ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::ReferenceOutOfDeclaratives)
                .copied()
                .unwrap_or(if strict_iso {
                    coblang_diag::FeatureDisposition::Error
                } else {
                    coblang_diag::FeatureDisposition::Warning
                });
            let msg = format!("'{orig}' is not in DECLARATIVES");
            match disp {
                coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {
                }
                coblang_diag::FeatureDisposition::Error
                | coblang_diag::FeatureDisposition::Unconformable => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(span),
                        msg,
                    ));
                }
                coblang_diag::FeatureDisposition::Warning
                | coblang_diag::FeatureDisposition::Archaic
                | coblang_diag::FeatureDisposition::Obsolete => {
                    if !ctx
                        .dialect
                        .driver_flags
                        .contains(coblang_diag::DriverDialectFlag::SuppressDialectWarnings)
                    {
                        ctx.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::Others,
                            Some(span),
                            msg,
                        ));
                    }
                }
            }
        }
        _ => {}
    }
}

/// Instruments a unit's `entry_statements` and `procedures` with NIST CCVS-85 `DB` `DebugTrace`
/// statements when `WITH DEBUGGING MODE` and `USE FOR DEBUGGING` hooks are present.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable top-level `PROCEDURE DIVISION` entry statements.
/// * `procedures` - Mutable unit [`HirParagraph`] list.
/// * `normal_proc_cnt` - Exclusive upper bound of non-declarative `ProcedureId`s.
/// * `plan` - Resolved [`UnitDebugInstrumentationPlan`].
pub(crate) fn apply_nist_db_instrumentation(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    plan: &UnitDebugInstrumentationPlan,
) {
    if let Some(ref odo_spec) = plan.cobol2023_dbg_odo {
        *entry_stmts = bump_cobol2023_dbg_odo_block(std::mem::take(entry_stmts), odo_spec);
        for para in procedures.iter_mut() {
            para.statements =
                bump_cobol2023_dbg_odo_block(std::mem::take(&mut para.statements), odo_spec);
        }
    }

    if let Some(ref pool) = plan.arith_ec_pool {
        apply_arith_ec_hoisting(entry_stmts, procedures, normal_proc_cnt, pool, plan);
    }

    if !plan.iso2023_io_status_hooks.is_empty() {
        apply_iso2023_io_status_sync(entry_stmts, procedures, normal_proc_cnt, plan);
    }

    if plan.has_flag(UnitDebugFeatureFlags::SECTION_EXIT_CHECK)
        || plan.has_flag(UnitDebugFeatureFlags::IMPLICIT_GOBACK_CHECK)
    {
        apply_flow_check_instrumentation(entry_stmts, procedures, normal_proc_cnt, plan);
    }

    if plan.has_flag(UnitDebugFeatureFlags::PROF_ENABLED) {
        apply_prof_instrumentation(entry_stmts, procedures, normal_proc_cnt, plan);
    }

    if plan.has_flag(UnitDebugFeatureFlags::TRACE_PROCS) {
        apply_trace_instrumentation(entry_stmts, procedures, normal_proc_cnt, plan, "TRACE:");
    } else if unit_has_set_trace_cont(entry_stmts, procedures, normal_proc_cnt) {
        apply_trace_instrumentation(entry_stmts, procedures, normal_proc_cnt, plan, "TRACE:SET_");
    }

    if plan.has_flag(UnitDebugFeatureFlags::STACKTRACE_ENABLED) {
        apply_dump_and_memcheck_instrumentation(entry_stmts, procedures, normal_proc_cnt, plan);
    }

    if plan.debugging_mode != HirDebugCompileMode::WithDebuggingMode {
        return;
    }
    let has_any_hook = plan.all_procedures.is_some()
        | !plan.proc_hooks.is_empty()
        | !plan.data_hooks.is_empty()
        | !plan.file_hook_info.is_empty();
    if !has_any_hook {
        return;
    }

    let entry_was_empty = !entry_stmts.iter().any(is_user_entry_stmt);
    let mut prev_last_span = entry_stmts
        .iter()
        .rfind(|s| is_user_entry_stmt(s))
        .map(last_leaf_stmt_span);
    *entry_stmts = instrument_stmt_block(std::mem::take(entry_stmts), plan);

    for (idx, para) in procedures.iter_mut().enumerate() {
        let pid_u32 = para.id.as_u32();
        if plan.debug_decl_pids.contains(&pid_u32) {
            continue;
        }
        let this_last_span = para.statements.last().map(last_leaf_stmt_span);
        let mut new_body = Vec::new();
        if pid_u32 >= normal_proc_cnt {
            if let Some((pname, section)) = lookup_proc_debug_hook(para.id, plan)
                && ((para.kind == coblang_hir::HirProcKind::SectionHeader)
                    || plan.proc_hooks.contains_key(&para.id))
            {
                let first_span = para.statements.first().map_or(para.span, stmt_primary_span);
                new_body.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                    section,
                    line_text: format_debug_line_tag("", plan),
                    name_text: pname,
                    subscripts: Vec::new(),
                    contents: HirDebugContents::StaticText(String::from("USE PROCEDURE")),
                    span: first_span,
                })));
            }
        } else if let Some((pname, section)) = lookup_proc_debug_hook(para.id, plan) {
            let is_start = idx == 0 && entry_was_empty;
            let contents = if is_start {
                HirDebugContents::StaticText(String::from("START PROGRAM"))
            } else {
                HirDebugContents::StaticText(String::from("FALL THROUGH"))
            };
            let first_span = para.statements.first().map_or(para.span, stmt_primary_span);
            let trace_span = if is_start {
                first_span
            } else {
                prev_last_span.unwrap_or(first_span)
            };
            new_body.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                section,
                line_text: format_debug_line_tag(if is_start { "0" } else { "" }, plan),
                name_text: pname,
                subscripts: Vec::new(),
                contents,
                span: trace_span,
            })));
        }
        if this_last_span.is_some() {
            prev_last_span = this_last_span;
        }
        let instrumented = instrument_stmt_block(std::mem::take(&mut para.statements), plan);
        new_body.extend(instrumented);
        para.statements = new_body;
    }
}

/// Returns `true` when `proc_div` contains `RAISE`, `SET LAST EXCEPTION TO OFF`, or `FUNCTION EXCEPTION-*`.
///
/// # Arguments
///
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
pub(crate) fn proc_div_observes_last_exception(
    proc_div: &ProcedureDivision,
    interner: &coblang_diag::SymbolInterner,
) -> bool {
    let all_sents = proc_div
        .initial_sentences
        .iter()
        .chain(proc_div.paragraphs.iter().flat_map(|p| &p.sentences))
        .chain(proc_div.sections.iter().flat_map(|s| {
            s.initial_sentences
                .iter()
                .chain(s.paragraphs.iter().flat_map(|p| &p.sentences))
        }))
        .chain(proc_div.declaratives.iter().flat_map(|d| {
            d.initial_sentences
                .iter()
                .chain(d.paragraphs.iter().flat_map(|p| &p.sentences))
        }));
    all_sents
        .flat_map(|sent| &sent.statements)
        .any(|stmt| stmt_observes_last_exception(stmt, interner))
}

/// Mode of [`HirPlace`] access (`ReadAccess` vs `WriteAccess`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaceAccessKind {
    /// Source read access.
    ReadAccess,
    /// Target write/modification access.
    WriteAccess,
}

/// Context passed down into `instrument_prof_stmt_block` while instrumenting a paragraph body.
struct ProfBlockCtx<'a> {
    /// Enclosing section name.
    sec_name: &'a str,
    /// Enclosing paragraph name.
    par_name: &'a str,
    /// Declaration [`SourceSpan`] of `par_name`.
    par_span: SourceSpan,
    /// Static module/section/paragraph/entry/call registration hooks.
    reg_stmts: &'a [HirStmt],
    /// Unit `PROCEDURE DIVISION` header [`SourceSpan`].
    unit_decl_span: SourceSpan,
    /// Unit debug/profiling plan.
    plan: &'a UnitDebugInstrumentationPlan,
}

/// Extracts the full [`SourceSpan`] of an AST [`Condition`].
///
/// # Arguments
///
/// * `cond` - AST [`Condition`] node.
#[must_use]
pub(crate) const fn condition_span(cond: &Condition) -> SourceSpan {
    match cond {
        Condition::Relation { span, .. }
        | Condition::ClassCheck { span, .. }
        | Condition::SignCheck { span, .. }
        | Condition::OmittedCheck { span, .. }
        | Condition::BooleanConst { span, .. }
        | Condition::Not { span, .. }
        | Condition::And { span, .. }
        | Condition::Xor { span, .. }
        | Condition::Or { span, .. } => *span,
        Condition::ConditionRef(dref) => dref.span,
    }
}

/// Returns `true` when `-ftraceall` statement-level tracing is enabled for the active unit.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
#[must_use]
pub(crate) fn unit_may_trace_stmts(ctx: &UnitLowerCtx<'_>) -> bool {
    resolve_unit_trace_modes(ctx, None).1
}

/// Constructs an explicit `TRACE:EV:3` verb trace [`HirStmt::DebugTrace`] hook.
///
/// # Arguments
///
/// * `verb` - Canonical `GnuCOBOL` `-ftraceall` verb label (e.g. `"PERFORM"`, `"UNTIL"`, `"WHEN"`).
/// * `span` - Source span of the traced verb/clause.
#[must_use]
pub(crate) fn make_trace_stmt_hook(verb: &str, span: SourceSpan) -> HirStmt {
    make_rt_hook_stmt(String::from("TRACE:EV:3"), String::from(verb), span)
}

/// Constructs a compile-time `TRACE:AUTO:{0|1}` marker suppressing or re-enabling automatic
/// verb tracing across compiler-synthesized desugarings (`PERFORM`, `EVALUATE`, `SEARCH`).
///
/// # Arguments
///
/// * `enabled` - `true` to re-enable automatic verb tracing; `false` to suppress it.
/// * `span` - Anchor [`SourceSpan`].
#[must_use]
pub(crate) fn make_trace_auto_guard(enabled: bool, span: SourceSpan) -> HirStmt {
    make_rt_hook_stmt(
        format!("TRACE:AUTO:{}", u8::from(enabled)),
        String::new(),
        span,
    )
}

/// Appends a `TRACE:CONT:{0|1}` or `TRACE:SET_CONT:0` hook for `Stmt::Continue { after_seconds: None, .. }`.
///
/// # Arguments
///
/// * `span` - Span of the `CONTINUE`, `READY TRACE`, or `RESET TRACE` statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn emit_continue_trace_hook_if_needed(
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &UnitLowerCtx<'_>,
) {
    let trace_p = unit_may_trace_procs(ctx);
    let set_notrace = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::SetNotrace)
        == Some(&coblang_diag::FeatureDisposition::Ok);
    if !trace_p && set_notrace {
        return;
    }
    let trace_s = trace_p && unit_may_trace_stmts(ctx);
    let cont_tag = if trace_p {
        format!("TRACE:CONT:{}", u8::from(trace_s))
    } else {
        String::from("TRACE:SET_CONT:0")
    };
    out.push(make_rt_hook_stmt(cont_tag, String::new(), span));
}

/// Lowers `stmts` via [`crate::lower_hir::lower_stmt_slice`] (`Stmt::Continue` trace hooks are
/// emitted uniformly inside `lower_flow_or_display_partition`).
///
/// # Arguments
///
/// * `stmts` - AST statement slice.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn lower_stmt_slice_with_trace_cont(
    stmts: &[Stmt],
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    crate::lower_hir::lower_stmt_slice(stmts, out, ctx);
}

/// Assignment targets, wide scratch place, expression, and `10^k` bounds for `emit_iso2023_truncation_assign`.
struct Iso2023TruncAssignReq {
    /// Original `(HirPlace, HirRounding)` assignment targets.
    targets: Vec<(HirPlace, HirRounding)>,
    /// Wide scratch `PackedDecimal` place.
    t_wide: HirPlace,
    /// Arithmetic source expression.
    expr: HirExpr,
    /// Interned positive `10^k` threshold symbol.
    pos_sym: SymbolId,
    /// Interned negative `-10^k` threshold symbol.
    neg_sym: SymbolId,
}

/// Shared immutable context passed down while recursively expanding Data Division trees for `-fdump`.
struct DumpTreeWalkCtx<'a, 'b> {
    /// Active unit lowering context.
    ctx: &'a UnitLowerCtx<'b>,
    /// `FileConnectorId -> original_fd_name` lookup table.
    fd_names: &'a BTreeMap<FileConnectorId, String>,
}

/// Invariant item metadata threaded across recursive `OCCURS` dimension expansion for `-fdump`.
#[derive(Clone, Copy)]
struct DumpItemAttr<'a> {
    /// Current [`HirDataItem`].
    item: &'a HirDataItem,
    /// Resolved display name (`"FILLER"` when unnamed).
    orig_name: &'a str,
    /// Enclosing `FD` name (or `""`).
    fd_name: &'a str,
    /// Section ABI code (`0..=3`).
    sec_code: i64,
    /// Packed `(level, DumpValueSpec)` bits.
    level_flags: i64,
    /// Whether `item` resides under a pointer-backed root.
    is_dyn: bool,
}
