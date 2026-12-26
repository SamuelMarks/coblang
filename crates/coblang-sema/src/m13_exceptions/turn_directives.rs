//! Cohesive `turn_directives` submodule for `m13_exceptions`.

use super::debug_and_trace::collect_proc_div_alt_entry_names;
use super::declaratives::push_cobol2023_debug_odo_tail;
use super::profiling::{collect_iso2023_io_status_hooks, resolve_unit_trace_modes};
use super::profiling_ext::{
    allocate_unit_init_call_guard, allocate_unit_mem_guards, collect_unit_dump_vars,
};
use super::{
    Cobol2023DbgOdoSpec, Cobol2023OdoTailArgs, DebugTargetAcc, MonitoredRefKind,
    UnitDebugFeatureFlags, UnitDebugInstrumentationPlan,
};
use crate::lower_hir::UnitLowerCtx;
use crate::symbols::ResolvedSymbol;
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, LevelNumber, ProcedureId,
    ProgramUnitId, SourceSpan, SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};
use coblang_hir::{
    DynamicOdoPresence, ExceptionCheckMask, HirDataItem, HirDebugCompileMode, HirDeclRef,
    HirEcDeclarativeRule, HirGlobalFlag, HirPlace, HirStorageSection, HirType, JustifiedSpec,
};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_syntax::ast::{
    DataRef, DebugUseTarget, DeclarativeSection, GlobalVisibility, ProcedureDivision, UseClause,
};
use std::collections::{BTreeMap, BTreeSet};

impl UnitDebugFeatureFlags {
    /// Empty instrumentation flag mask.
    pub const NONE: Self = Self(0);
    /// `GnuCOBOL` `COB_SET_DEBUG` runtime environment gating applies to `USE FOR DEBUGGING`.
    pub const GNU_COB_SET_DEBUG_GATE: Self = Self(1 << 0);
    /// `-fsection-exit-check` runtime enforcement is active.
    pub const SECTION_EXIT_CHECK: Self = Self(1 << 1);
    /// `-fimplicit-goback-check` runtime enforcement is active.
    pub const IMPLICIT_GOBACK_CHECK: Self = Self(1 << 2);
    /// `-fprof` execution profiling is active.
    pub const PROF_ENABLED: Self = Self(1 << 3);
    /// `-ftrace` or `-ftraceall` procedure tracing is active.
    pub const TRACE_PROCS: Self = Self(1 << 4);
    /// `-ftraceall` statement tracing is active.
    pub const TRACE_STMTS: Self = Self(1 << 5);
    /// `COB_STACKTRACE` call-frame tracking is active (`-fstack-check` / `-fdump`).
    pub const STACKTRACE_ENABLED: Self = Self(1 << 6);
    /// `-fdump` runtime variable dumping is active.
    pub const DUMP_ENABLED: Self = Self(1 << 7);

    /// Conditionally sets `flag` when `enabled` is `true`.
    ///
    /// # Arguments
    ///
    /// * `flag` - Single-bit [`UnitDebugFeatureFlags`] constant.
    /// * `enabled` - Whether `flag` should be enabled.
    #[must_use]
    pub const fn with_flag_if(self, flag: Self, enabled: bool) -> Self {
        if enabled { Self(self.0 | flag.0) } else { self }
    }

    /// Returns `true` when all bits in `flag` are set in `self`.
    ///
    /// # Arguments
    ///
    /// * `flag` - Flag bitmask to test.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

impl UnitDebugInstrumentationPlan {
    /// Returns `true` when `flag` is enabled in [`Self::feature_flags`].
    ///
    /// # Arguments
    ///
    /// * `flag` - Single-bit [`UnitDebugFeatureFlags`] constant.
    #[must_use]
    pub const fn has_flag(&self, flag: UnitDebugFeatureFlags) -> bool {
        self.feature_flags.contains(flag)
    }
}

impl Default for UnitDebugInstrumentationPlan {
    /// Creates an empty [`UnitDebugInstrumentationPlan`] with `HirDebugCompileMode::Disabled`.
    fn default() -> Self {
        Self {
            debugging_mode: HirDebugCompileMode::Disabled,
            debug_item: None,
            all_procedures: None,
            proc_hooks: BTreeMap::new(),
            proc_names: BTreeMap::new(),
            proc_orig_names: BTreeMap::new(),
            alt_entry_names: BTreeMap::new(),
            unit_orig_name: String::new(),
            unit_decl_span: SourceSpan::new(
                FileId::new(0),
                ByteOffset::ZERO,
                ByteLength::ZERO,
                ExpansionId::ROOT,
            ),
            data_hooks: BTreeMap::new(),
            data_item_tys: BTreeMap::new(),
            file_hooks: Vec::new(),
            file_hook_info: BTreeMap::new(),
            debug_decl_pids: BTreeSet::new(),
            site_qual_names: BTreeMap::new(),
            cobol2023_dbg_odo: None,
            arith_ec_pool: None,
            feature_flags: UnitDebugFeatureFlags::NONE,
            dump_vars: Vec::new(),
            dump_file_names: BTreeMap::new(),
            mem_guards: Vec::new(),
            iso2023_io_status_hooks: BTreeMap::new(),
            decl_anchor_span: None,
        }
    }
}

/// Computes initial `EC-SIZE-*` ABI exception codes enabled at unit entry by `-debug` or `-fec=size*`.
///
/// # Arguments
///
/// * `dialect` - Active [`coblang_diag::DialectConfig`].
#[must_use]
pub(super) fn initial_unit_ec_size_codes(dialect: &coblang_diag::DialectConfig) -> Vec<u16> {
    let gnu_debug = matches!(dialect.base_dialect, Dialect::Gnu | Dialect::Default)
        && (
            dialect.bounds_checks.subscript,
            dialect.bounds_checks.odo,
            dialect.bounds_checks.refmod,
        ) == (
            coblang_diag::BoundCheckToggle::EnabledFatal,
            coblang_diag::BoundCheckToggle::EnabledFatal,
            coblang_diag::BoundCheckToggle::EnabledFatal,
        );
    let mut init_codes = Vec::new();
    for (rule_key, ec, default_on) in [
        (
            coblang_diag::FeatureRuleKey::EcSizeOverflow,
            ExceptionCode::EcSizeOverflow,
            gnu_debug,
        ),
        (
            coblang_diag::FeatureRuleKey::EcSizeTruncation,
            ExceptionCode::EcSizeTruncation,
            gnu_debug,
        ),
        (
            coblang_diag::FeatureRuleKey::EcSizeZeroDivide,
            ExceptionCode::EcSizeZeroDivide,
            gnu_debug,
        ),
        (
            coblang_diag::FeatureRuleKey::EcSizeExponentiation,
            ExceptionCode::EcSizeExponentiation,
            gnu_debug,
        ),
    ] {
        let enabled = match dialect.feature_rules.get(&rule_key) {
            Some(coblang_diag::FeatureDisposition::Ok) => true,
            Some(coblang_diag::FeatureDisposition::Ignore) => false,
            _ => default_on,
        };
        if enabled {
            init_codes.push(ec.to_abi_id());
        }
    }
    init_codes
}

/// Validates a non-standard token inside a `>>TURN` directive (either a file-scope name after
/// `EC-I-O*` or an unrecognized exception identifier).
///
/// # Arguments
///
/// * `raw_name` - Original token spelling for diagnostics.
/// * `up` - Uppercased trimmed token name.
/// * `allows_file_names` - Whether a preceding `EC-I-O*` category permits trailing file names.
/// * `span` - Directive [`SourceSpan`].
/// * `file_names` - Accumulator of resolved file names for `HirTurnTarget::FileScoped`.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn classify_non_ec_turn_token(
    raw_name: &str,
    up: &str,
    allows_file_names: bool,
    span: SourceSpan,
    file_names: &mut Vec<String>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if allows_file_names {
        let file_exists = ctx.interner.intern(up).ok().and_then(|fsym| {
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, fsym, &[])
                .filter(|r| matches!(r, ResolvedSymbol::File(_)))
        });
        if file_exists.is_some() {
            let owned = String::from(up);
            if !file_names.contains(&owned) {
                file_names.push(owned);
            }
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("file '{raw_name}' does not exist"),
            ));
        }
    } else if !matches!(
        up,
        "REF-MOD-ZERO-LENGTH"
            | "SSRANGE-ZERO-LENGTH"
            | "SSRANGE-GROUP-BOUNDS"
            | "ODOSLIDE"
            | "COB-TRACE"
            | "TRACE"
            | "NOTRACE"
    ) {
        if up.starts_with("EC-") {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::DialectExtension,
                Some(span),
                format!("unrecognized exception condition '{raw_name}' ignored"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("invalid exception-name: {raw_name}"),
            ));
        }
    }
}

/// Computes `(feature_flags, dump_on, mem_chk_on)` for a unit's debug, trace, dump, and stack-check settings.
///
/// # Arguments
///
/// * `unit_decl_span` - Unit `PROCEDURE DIVISION` header [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn compute_unit_debug_feature_flags(
    unit_decl_span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> (UnitDebugFeatureFlags, bool, bool) {
    let (trace_p, trace_s) = resolve_unit_trace_modes(ctx, Some(unit_decl_span));
    let dump_on = ctx.dialect.dump_divisions_mask.is_enabled();
    let mem_chk_on = ctx.dialect.memory_check_policy != coblang_diag::MemoryCheckPolicy::Disabled;
    let stack_on = dump_on
        | mem_chk_on
        | (ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::StackCheck)
            == Some(&coblang_diag::FeatureDisposition::Ok));
    let flags = UnitDebugFeatureFlags::NONE
        .with_flag_if(
            UnitDebugFeatureFlags::GNU_COB_SET_DEBUG_GATE,
            matches!(ctx.dialect.base_dialect, Dialect::Gnu | Dialect::Default),
        )
        .with_flag_if(
            UnitDebugFeatureFlags::SECTION_EXIT_CHECK,
            ctx.dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::SectionExitCheck)
                == Some(&coblang_diag::FeatureDisposition::Ok),
        )
        .with_flag_if(
            UnitDebugFeatureFlags::IMPLICIT_GOBACK_CHECK,
            ctx.dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::ImplicitGobackCheck)
                == Some(&coblang_diag::FeatureDisposition::Ok),
        )
        .with_flag_if(
            UnitDebugFeatureFlags::PROF_ENABLED,
            ctx.dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::Prof)
                == Some(&coblang_diag::FeatureDisposition::Ok),
        )
        .with_flag_if(UnitDebugFeatureFlags::TRACE_PROCS, trace_p)
        .with_flag_if(UnitDebugFeatureFlags::TRACE_STMTS, trace_s)
        .with_flag_if(UnitDebugFeatureFlags::STACKTRACE_ENABLED, stack_on)
        .with_flag_if(UnitDebugFeatureFlags::DUMP_ENABLED, dump_on);
    (flags, dump_on, mem_chk_on)
}

/// Initializes a unit's [`UnitDebugInstrumentationPlan`] with feature flags, dump/memory guards, and procedure name maps.
///
/// # Arguments
///
/// * `debugging_mode` - Compiled [`HirDebugCompileMode`].
/// * `debug_item` - Optional `01 DEBUG-ITEM` [`DataItemId`].
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `normal_proc_cnt` - Starting `ProcedureId` index of declarative sections.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn init_unit_debug_plan(
    debugging_mode: HirDebugCompileMode,
    debug_item: Option<DataItemId>,
    proc_div: &ProcedureDivision,
    normal_proc_cnt: u32,
    ctx: &mut UnitLowerCtx<'_>,
) -> UnitDebugInstrumentationPlan {
    let unit_decl_span = proc_div.span.unwrap_or(SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    ));
    let (feature_flags, dump_on, mem_chk_on) =
        compute_unit_debug_feature_flags(unit_decl_span, ctx);
    let mut plan = UnitDebugInstrumentationPlan {
        debugging_mode,
        debug_item,
        unit_orig_name: ctx.unit_orig_name.clone(),
        unit_decl_span,
        feature_flags,
        decl_anchor_span: proc_div.declaratives.last().map(|d| d.span),
        ..UnitDebugInstrumentationPlan::default()
    };
    if dump_on {
        collect_unit_dump_vars(ctx, &mut plan.dump_vars, &mut plan.dump_file_names);
    }
    if mem_chk_on {
        allocate_unit_mem_guards(ctx, unit_decl_span, &mut plan.mem_guards);
    } else if ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::StackCheck)
        == Some(&coblang_diag::FeatureDisposition::Ok)
    {
        allocate_unit_init_call_guard(ctx, proc_div, unit_decl_span, &mut plan.mem_guards);
    }

    for p in ctx
        .symtab
        .scope(ctx.scope)
        .map_or(&[][..], |sc| sc.procedures.as_slice())
    {
        let pname = ctx
            .interner
            .resolve_canonical(p.name)
            .unwrap_or("")
            .to_owned();
        let porig = ctx
            .interner
            .resolve_original(p.name)
            .unwrap_or(&pname)
            .to_owned();
        plan.proc_names.insert(p.id, pname);
        plan.proc_orig_names.insert(p.id, porig);
    }
    collect_proc_div_alt_entry_names(proc_div, ctx.interner, &mut plan.alt_entry_names);
    collect_iso2023_io_status_hooks(ctx, &mut plan.iso2023_io_status_hooks);

    let mut pre_pid = normal_proc_cnt;
    for decl in &proc_div.declaratives {
        let para_cnt = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
        if matches!(decl.use_clause, UseClause::ForDebugging { .. }) {
            for p_off in 0..=para_cnt {
                let _ignored = plan.debug_decl_pids.insert(pre_pid.saturating_add(p_off));
            }
        }
        pre_pid = pre_pid.saturating_add(1).saturating_add(para_cnt);
    }
    plan
}

/// Resolves all `USE AFTER EXCEPTION` and `USE FOR DEBUGGING` declaratives in `proc_div`, returning `(ec_declaratives, max_debug_content_bytes)`.
///
/// # Arguments
///
/// * `unit_id` - Owning [`ProgramUnitId`].
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `normal_proc_cnt` - Starting `ProcedureId` index of declarative sections.
/// * `inherited_ec_decls` - Parent unit's `EC-*` declaratives (filtered to `GLOBAL`).
/// * `plan` - Mutable [`UnitDebugInstrumentationPlan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn collect_unit_declaratives(
    unit_id: ProgramUnitId,
    proc_div: &ProcedureDivision,
    normal_proc_cnt: u32,
    inherited_ec_decls: &[HirEcDeclarativeRule],
    plan: &mut UnitDebugInstrumentationPlan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirEcDeclarativeRule>, u32) {
    let mut ec_declaratives = Vec::new();
    let mut acc = DebugTargetAcc::default();

    let mut pid = normal_proc_cnt;
    for decl in &proc_div.declaratives {
        let para_cnt = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
        let target = HirDeclRef {
            owner_unit: unit_id,
            proc_start: ProcedureId::new(pid),
            proc_end: ProcedureId::new(pid + para_cnt),
        };
        pid = pid.saturating_add(1).saturating_add(para_cnt);

        match &decl.use_clause {
            UseClause::AfterException { global, targets } => {
                collect_ec_declarative_rule(
                    decl,
                    *global,
                    targets,
                    target,
                    &mut ec_declaratives,
                    ctx,
                );
            }
            UseClause::ForDebugging { targets } => {
                let diag_sp = targets.last().map_or(decl.span, |last| match last {
                    DebugUseTarget::AllProcedures(sp) => *sp,
                    DebugUseTarget::AllReferencesOf(dref) | DebugUseTarget::Target(dref) => {
                        dref.span
                    }
                });
                emit_use_for_debugging_dialect_check(diag_sp, ctx);
                for dbg_target in targets {
                    resolve_single_debug_target(dbg_target, decl.span, target, &mut acc, plan, ctx);
                }
            }
            UseClause::BeforeReporting { .. } => {}
        }
    }
    finalize_debug_proc_targets(
        &acc.deferred_proc_targets,
        acc.seen_all_procs,
        &mut acc.seen_debug_procs,
        plan,
        ctx,
    );

    for inh in inherited_ec_decls {
        if inh.visibility == HirGlobalFlag::Global {
            ec_declaratives.push(inh.clone());
        }
    }
    (ec_declaratives, acc.max_debug_content_bytes)
}

/// Extracts `EC-*` / `EC-ALL` targets from a `USE AFTER EXCEPTION` declarative section.
///
/// # Arguments
///
/// * `decl` - Source [`DeclarativeSection`].
/// * `global` - AST `GLOBAL` visibility.
/// * `targets` - Target symbols.
/// * `target` - Procedure range [`HirDeclRef`].
/// * `out` - Output [`HirEcDeclarativeRule`] vector.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn collect_ec_declarative_rule(
    decl: &DeclarativeSection,
    global: GlobalVisibility,
    targets: &[SymbolId],
    target: HirDeclRef,
    out: &mut Vec<HirEcDeclarativeRule>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut ec_codes = Vec::new();
    let mut oo_exception_classes = Vec::new();
    for &tsym in targets {
        let canon = ctx.interner.resolve_canonical(tsym).unwrap_or("");
        if let Some(cls_canon) = canon.strip_prefix("__OO_EXC_OBJ__:") {
            let orig_full = ctx.interner.resolve_original(tsym).unwrap_or(canon);
            let cls_orig = orig_full
                .strip_prefix("__OO_EXC_OBJ__:")
                .unwrap_or(cls_canon);
            match ctx.oo_repo.by_internal.get(cls_canon) {
                Some(
                    crate::m20_xml_json_oo::OoRepoTarget::Class(ext)
                    | crate::m20_xml_json_oo::OoRepoTarget::Interface(ext),
                ) => {
                    oo_exception_classes.push(ext.to_ascii_uppercase());
                }
                _ => {
                    if let Some(info) = ctx
                        .oo_catalog
                        .classes_by_ext
                        .get(cls_canon)
                        .or_else(|| ctx.oo_catalog.interfaces_by_ext.get(cls_canon))
                    {
                        oo_exception_classes.push(info.external_name.to_ascii_uppercase());
                    } else {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0004UndefinedSymbol,
                            Some(decl.span),
                            format!(
                                "unknown exception object CLASS or INTERFACE '{cls_orig}' in USE AFTER EXCEPTION OBJECT"
                            ),
                        ));
                    }
                }
            }
        } else if canon == "EC-ALL" {
            ec_codes.push(0);
        } else if let Ok(ec) = ExceptionCode::from_cobol_name(canon) {
            ec_codes.push(ec.to_abi_id());
        } else if canon.starts_with("EC-") {
            let orig = ctx.interner.resolve_original(tsym).unwrap_or(canon);
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(decl.span),
                format!("unknown exception condition '{orig}'"),
            ));
        }
    }
    if !ec_codes.is_empty() || !oo_exception_classes.is_empty() {
        let visibility = match global {
            GlobalVisibility::Local => HirGlobalFlag::Local,
            GlobalVisibility::Global => HirGlobalFlag::Global,
        };
        out.push(HirEcDeclarativeRule {
            target,
            visibility,
            ec_codes,
            oo_exception_classes,
        });
    }
}

/// Returns the human-readable dialect label used in `USE FOR DEBUGGING` conformance diagnostics.
///
/// # Arguments
///
/// * `dialect` - Active [`coblang_diag::DialectConfig`].
pub(super) const fn debugging_dialect_label(dialect: &coblang_diag::DialectConfig) -> &'static str {
    dialect.base_dialect.display_label()
}

/// Emits dialect obsolescence or strict non-conformance diagnostics for `USE FOR DEBUGGING` (`syn_misc/0094`).
///
/// # Arguments
///
/// * `diag_sp` - Span of the final debugging target (or declarative header when empty).
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn emit_use_for_debugging_dialect_check(
    diag_sp: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let default_disp = match ctx.dialect.base_dialect {
        Dialect::Cobol85 | Dialect::Ibm => coblang_diag::FeatureDisposition::Obsolete,
        Dialect::Acu if ctx.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Strict => {
            coblang_diag::FeatureDisposition::Unconformable
        }
        _ => coblang_diag::FeatureDisposition::Ok,
    };
    let disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::UseForDebugging)
        .copied()
        .unwrap_or(default_disp);
    let label = debugging_dialect_label(ctx.dialect);
    match disp {
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
        coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(diag_sp),
                format!("USE FOR DEBUGGING is obsolete in {label}"),
            ));
        }
        coblang_diag::FeatureDisposition::Archaic => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Archaic,
                Some(diag_sp),
                format!("USE FOR DEBUGGING is archaic in {label}"),
            ));
        }
        coblang_diag::FeatureDisposition::Warning => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::DialectExtension,
                Some(diag_sp),
                String::from("USE FOR DEBUGGING used"),
            ));
        }
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(diag_sp),
                format!("USE FOR DEBUGGING does not conform to {label}"),
            ));
        }
    }
}

/// Validates deferred procedure targets against `ALL PROCEDURES` and duplicate procedure entries (`syn_misc/0092`).
///
/// # Arguments
///
/// * `deferred` - Ordered `(ProcedureId, SymbolId, SourceSpan, HirDeclRef)` procedure targets collected across declaratives.
/// * `seen_all_procs` - Whether any declarative specified `ALL PROCEDURES`.
/// * `seen_procs` - Duplicate procedure target set.
/// * `plan` - Output [`UnitDebugInstrumentationPlan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn finalize_debug_proc_targets(
    deferred: &[(ProcedureId, SymbolId, SourceSpan, HirDeclRef)],
    seen_all_procs: bool,
    seen_procs: &mut BTreeSet<ProcedureId>,
    plan: &mut UnitDebugInstrumentationPlan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for &(proc_id, sym, sp, target) in deferred {
        let orig = ctx.interner.resolve_original(sym).unwrap_or("?");
        if seen_procs.insert(proc_id) {
            if seen_all_procs {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(sp),
                    format!("DEBUGGING target already specified with ALL PROCEDURES: '{orig}'"),
                ));
            } else {
                let pname = ctx.interner.resolve_canonical(sym).unwrap_or("").to_owned();
                let _ignored = plan.proc_hooks.insert(proc_id, (pname, target));
            }
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(sp),
                format!("duplicate DEBUGGING target: '{orig}'"),
            ));
        }
    }
}

/// Validates and registers a single [`DebugUseTarget`] inside `USE FOR DEBUGGING ON ...`.
///
/// # Arguments
///
/// * `dbg_target` - Parsed [`DebugUseTarget`].
/// * `decl_span` - Enclosing declarative span.
/// * `target` - Declarative [`HirDeclRef`].
/// * `acc` - Mutable [`DebugTargetAcc`] tracking duplicates and maximum `DEBUG-CONTENTS` width.
/// * `plan` - Output [`UnitDebugInstrumentationPlan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn resolve_single_debug_target(
    dbg_target: &DebugUseTarget,
    decl_span: SourceSpan,
    target: HirDeclRef,
    acc: &mut DebugTargetAcc,
    plan: &mut UnitDebugInstrumentationPlan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match dbg_target {
        DebugUseTarget::AllProcedures(sp) => {
            if acc.seen_all_procs {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(*sp),
                    String::from("duplicate USE DEBUGGING ON ALL PROCEDURES"),
                ));
            }
            acc.seen_all_procs = true;
            plan.all_procedures = Some(target);
        }
        DebugUseTarget::AllReferencesOf(dref) => {
            if !validate_debug_dref_plain(dref, ctx) {
                return;
            }
            if let Some(ResolvedSymbol::DataItem(id)) = ctx.symtab.resolve_symbol(
                ctx.scope,
                dref.name.base,
                &dref.name.qualifiers,
                dref.name.span,
                ctx.interner,
                ctx.sink,
            ) {
                register_debug_data_item(
                    id,
                    dref,
                    MonitoredRefKind::AllReferences,
                    target,
                    acc,
                    plan,
                    ctx,
                );
            }
        }
        DebugUseTarget::Target(dref) => {
            resolve_named_debug_target(dref, decl_span, target, acc, plan, ctx);
        }
    }
}

/// Resolves an unqualified or qualified [`DebugUseTarget::Target`] against procedures, file connectors, and data items.
///
/// # Arguments
///
/// * `dref` - Candidate target [`DataRef`].
/// * `decl_span` - Enclosing declarative span.
/// * `target` - Declarative [`HirDeclRef`].
/// * `acc` - Mutable [`DebugTargetAcc`] tracking duplicates and maximum `DEBUG-CONTENTS` width.
/// * `plan` - Output [`UnitDebugInstrumentationPlan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn resolve_named_debug_target(
    dref: &DataRef,
    decl_span: SourceSpan,
    target: HirDeclRef,
    acc: &mut DebugTargetAcc,
    plan: &mut UnitDebugInstrumentationPlan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if !validate_debug_dref_plain(dref, ctx) {
        return;
    }
    let sec_qual = dref.name.qualifiers.first().copied();
    if dref.name.qualifiers.len() <= 1 {
        let procs = ctx
            .symtab
            .scope(ctx.scope)
            .map_or(&[][..], |sc| sc.procedures.as_slice());
        let proc_matches: Vec<ProcedureId> = procs
            .iter()
            .filter(|p| {
                (p.name == dref.name.base) && sec_qual.is_none_or(|sq| p.section == Some(sq))
            })
            .map(|p| p.id)
            .collect();
        if let &[pid] = proc_matches.as_slice() {
            if plan.debug_decl_pids.contains(&pid.as_u32()) {
                let orig = ctx.interner.resolve_original(dref.name.base).unwrap_or("?");
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dref.span),
                    format!("DEBUGGING target '{orig}' may not be in DECLARATIVES"),
                ));
                return;
            }
            acc.deferred_proc_targets
                .push((pid, dref.name.base, dref.span, target));
            return;
        }
    }

    match ctx.symtab.resolve_symbol(
        ctx.scope,
        dref.name.base,
        &dref.name.qualifiers,
        dref.span.merge(decl_span),
        ctx.interner,
        ctx.sink,
    ) {
        Some(ResolvedSymbol::File(fid)) => {
            if !acc.seen_debug_files.insert(fid) {
                let orig = ctx.interner.resolve_original(dref.name.base).unwrap_or("?");
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(dref.span),
                    format!("duplicate DEBUGGING target: '{orig}'"),
                ));
                return;
            }
            let fname = ctx
                .interner
                .resolve_canonical(dref.name.base)
                .unwrap_or("")
                .to_owned();
            let rec_place = ctx.files.get(fid.as_u32() as usize).and_then(|fc| {
                acc.max_debug_content_bytes = acc.max_debug_content_bytes.max(fc.max_record_bytes);
                let rec_id = *fc.records.first()?;
                ctx.layout
                    .items
                    .get(rec_id.as_u32() as usize)
                    .map(|rec_item| HirPlace {
                        item: rec_id,
                        static_offset: ByteOffset::ZERO,
                        subscripts: Vec::new(),
                        refmod: None,
                        effective_ty: rec_item.ty.clone(),
                        check_mask: ExceptionCheckMask::NONE,
                        span: dref.span,
                    })
            });
            plan.file_hooks.push((fid, target));
            plan.file_hook_info.insert(fid, (fname, rec_place, target));
        }
        Some(ResolvedSymbol::DataItem(id)) => {
            register_debug_data_item(
                id,
                dref,
                MonitoredRefKind::WriteOnly,
                target,
                acc,
                plan,
                ctx,
            );
        }
        _ => {}
    }
}

/// Emits errors if `dref` inside `USE FOR DEBUGGING ON` carries subscripts or reference modification (`syn_misc/0091`).
///
/// # Arguments
///
/// * `dref` - Candidate [`DataRef`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn validate_debug_dref_plain(dref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> bool {
    let ok_refmod = if dref.refmod.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            String::from("DEBUGGING target may not be reference modified"),
        ));
        false
    } else {
        true
    };
    let ok_sub = if dref.subscripts.is_empty() {
        true
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            String::from("DEBUGGING target may not be subscripted"),
        ));
        false
    };
    ok_refmod && ok_sub
}

/// Registers a monitored `DataItemId` (and checks for `DEBUG-ITEM` self-monitoring and duplicates).
///
/// # Arguments
///
/// * `id` - Resolved [`DataItemId`].
/// * `dref` - Source [`DataRef`].
/// * `mode` - `WriteOnly` vs `AllReferences`.
/// * `target` - Declarative [`HirDeclRef`].
/// * `acc` - Mutable [`DebugTargetAcc`] tracking duplicates and maximum `DEBUG-CONTENTS` width.
/// * `plan` - Output [`UnitDebugInstrumentationPlan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn register_debug_data_item(
    id: DataItemId,
    dref: &DataRef,
    mode: MonitoredRefKind,
    target: HirDeclRef,
    acc: &mut DebugTargetAcc,
    plan: &mut UnitDebugInstrumentationPlan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let canon = ctx
        .interner
        .resolve_canonical(dref.name.base)
        .unwrap_or("")
        .to_owned();
    let orig = ctx
        .interner
        .resolve_original(dref.name.base)
        .unwrap_or(&canon)
        .to_owned();
    if matches!(
        canon.as_str(),
        "DEBUG-ITEM"
            | "DEBUG-LINE"
            | "DEBUG-NAME"
            | "DEBUG-SUB-1"
            | "DEBUG-SUB-2"
            | "DEBUG-SUB-3"
            | "DEBUG-CONTENTS"
    ) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!("DEBUGGING target may not be '{orig}'"),
        ));
        return;
    }
    if !acc.seen_debug_items.insert(id) {
        let decl_orig = ctx
            .layout
            .items
            .get(id.as_u32() as usize)
            .and_then(|it| it.name)
            .and_then(|s| ctx.interner.resolve_original(s).ok())
            .unwrap_or(&orig);
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(dref.span),
            format!("duplicate DEBUGGING target: '{decl_orig}'"),
        ));
        return;
    }
    let _ignored = ctx.layout.items.get(id.as_u32() as usize).map(|it| {
        acc.max_debug_content_bytes = acc.max_debug_content_bytes.max(it.ty.static_byte_size());
        plan.data_item_tys.insert(id, it.ty.clone())
    });
    let mut full_name = canon;
    for &q in &dref.name.qualifiers {
        let qc = ctx.interner.resolve_canonical(q).unwrap_or("");
        full_name.push_str(" OF ");
        full_name.push_str(qc);
    }
    plan.data_hooks.insert(id, (full_name, mode, target));
}

/// Widens `02 DEBUG-CONTENTS` and `01 DEBUG-ITEM` when a monitored item exceeds 76 bytes.
///
/// # Arguments
///
/// * `root_id` - `01 DEBUG-ITEM` [`DataItemId`].
/// * `content_len` - New `DEBUG-CONTENTS` byte width (`> 76`).
/// * `items` - Unit `HirDataItem` arena.
pub(super) fn widen_debug_item_contents(
    root_id: DataItemId,
    content_len: u32,
    items: &mut [HirDataItem],
) {
    let last_child = items
        .get(root_id.as_u32() as usize)
        .and_then(|r| r.children.last().copied());
    let _ignored = last_child
        .and_then(|cid| items.get_mut(cid.as_u32() as usize))
        .map(|c_item| {
            c_item.ty = HirType::Alphanumeric {
                byte_len: content_len,
                justified: JustifiedSpec::Left,
            };
            c_item.total_byte_size = content_len;
        });
    let total = 56_u32.saturating_add(content_len);
    let _ignored = items.get_mut(root_id.as_u32() as usize).map(|root| {
        root.ty = HirType::Group {
            static_byte_len: total,
            odo_presence: DynamicOdoPresence::StaticSize,
        };
        root.total_byte_size = total;
    });
}

/// Attaches a hidden `OCCURS 1 TO 76 DEPENDING ON` descriptor to `02 DEBUG-CONTENTS` for standalone
/// `Cobol2023` `DEBUG-ITEM` units (`75` initial spaces expanding to `76` on `MOVE`).
///
/// # Arguments
///
/// * `root_id` - `01 DEBUG-ITEM` [`DataItemId`].
/// * `scope` - Owning [`coblang_common::ScopeId`].
/// * `sym_75` - Interned `"75"` symbol.
/// * `sym_76` - Interned `"76"` symbol.
/// * `items` - Unit `HirDataItem` arena.
pub(super) fn configure_cobol2023_debug_item_odo(
    root_id: DataItemId,
    scope: coblang_common::ScopeId,
    sym_75: SymbolId,
    sym_76: SymbolId,
    items: &mut Vec<HirDataItem>,
) -> Cobol2023DbgOdoSpec {
    let fallback_root = HirDataItem {
        id: root_id,
        scope,
        name: None,
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: HirType::Alphanumeric {
            byte_len: 132,
            justified: JustifiedSpec::Left,
        },
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 132,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        ),
    };
    let old_root = items
        .get(root_id.as_u32() as usize)
        .cloned()
        .unwrap_or(fallback_root);
    let root_sec = old_root.section;
    let old_child_ids = old_root.children.clone();
    let old_children: Vec<HirDataItem> = old_child_ids
        .iter()
        .filter_map(|&cid| items.get(cid.as_u32() as usize).cloned())
        .collect();

    let base_idx = u32::try_from(items.len()).unwrap_or(0);
    let new_root_id = DataItemId::new(base_idx);
    let child_cnt = u32::try_from(old_children.len()).unwrap_or(0);
    let elem_id = DataItemId::new(base_idx.saturating_add(1).saturating_add(child_cnt));
    let odo_id = DataItemId::new(elem_id.as_u32().saturating_add(1));

    let mut id_remap = BTreeMap::new();
    id_remap.insert(root_id, new_root_id);
    let mut new_child_ids = Vec::with_capacity(old_children.len());
    for (idx, old_ch) in old_children.iter().enumerate() {
        let off_u32 = u32::try_from(idx).unwrap_or(0).saturating_add(1);
        let nid = DataItemId::new(base_idx.saturating_add(off_u32));
        id_remap.insert(old_ch.id, nid);
        new_child_ids.push(nid);
    }
    let new_contents_id = new_child_ids.last().copied().unwrap_or(new_root_id);

    let mut new_root = old_root;
    new_root.id = new_root_id;
    new_root.children.clone_from(&new_child_ids);
    new_root.ty = HirType::Group {
        static_byte_len: 132,
        odo_presence: DynamicOdoPresence::HasDynamicOdo,
    };
    let root_span = new_root.span;
    items.push(new_root);

    for (old_ch, &nid) in old_children.into_iter().zip(&new_child_ids) {
        let mut ch = old_ch;
        ch.id = nid;
        ch.parent = Some(new_root_id);
        if nid == new_contents_id {
            ch.ty = HirType::Group {
                static_byte_len: 76,
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
            };
            ch.children = vec![elem_id];
            ch.initial_value = None;
        }
        items.push(ch);
    }

    push_cobol2023_debug_odo_tail(
        items,
        Cobol2023OdoTailArgs {
            scope,
            root_sec,
            root_span,
            new_contents_id,
            elem_id,
            odo_id,
            sym_75,
        },
    );

    let _ignored = items.get_mut(root_id.as_u32() as usize).map(|old_r| {
        old_r.section = HirStorageSection::CompileTimeConstant;
    });
    for old_cid in old_child_ids {
        let _ignored = items.get_mut(old_cid.as_u32() as usize).map(|old_c| {
            old_c.section = HirStorageSection::CompileTimeConstant;
        });
    }

    Cobol2023DbgOdoSpec {
        new_root_id,
        new_contents_id,
        id_remap,
        odo_id,
        sym_76,
    }
}
