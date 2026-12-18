//! Milestone M13 `>>TURN` directives, `RAISE`/`RESUME`, `DECLARATIVES` (`USE AFTER EXCEPTION`
//! & cross-declarative control-flow validation), and NIST CCVS-85 `DB` Debug Module (`USE FOR DEBUGGING`
//! + `DEBUG-ITEM`) semantic analyzer and HIR instrumenter for `coblang-sema`.

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileConnectorId, FileId, LevelNumber,
    ProcedureId, ProgramUnitId, Result, ScaleFactor, SourceSpan, SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};
use coblang_hir::{
    BinaryEndianness, Comp6Mode, DataCategory, DynamicOdoPresence, ExceptionCheckMask, HirBinOp,
    HirConstValue, HirDataItem, HirDebugCompileMode, HirDebugContents, HirDebugTraceStmt,
    HirDecimalSign, HirDeclRef, HirEcDeclarativeRule, HirExpr, HirFigurative, HirGlobalFlag,
    HirM13UnitSpec, HirOccursDim, HirParagraph, HirPlace, HirRaiseStmt, HirRaiseTarget, HirRelOp,
    HirResumeStmt, HirResumeTarget, HirReturnMode, HirRounding, HirSetTurnStmt, HirStmt,
    HirStorageSection, HirTurnMode, HirTurnTarget, HirType, JustifiedSpec, NumericSignSpec,
    Signedness, TruncationPolicy,
};
use coblang_pp::{TurnCheckingState, TurnDirectiveRecord};
use coblang_rt_core::exceptions::{DumpValueSpec, ExceptionCode};
use coblang_syntax::ast::{
    Condition, DataRef, DataRefModifier, DebugUseTarget, DebuggingMode, DeclarativeSection, Expr,
    GlobalVisibility, PerformControl, ProcedureDivision, QualifiedName, Sentence, Stmt,
    SubscriptItem, UseClause,
};

use crate::lower_hir::UnitLowerCtx;
use crate::symbols::ResolvedSymbol;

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

/// Scope of data-item monitoring in `USE FOR DEBUGGING ON [ALL REFERENCES OF] identifier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonitoredRefKind {
    /// `USE FOR DEBUGGING ON identifier` (write/modification hooks).
    WriteOnly,
    /// `USE FOR DEBUGGING ON ALL REFERENCES OF identifier` (read + write hooks).
    AllReferences,
}

/// Computes initial `EC-SIZE-*` ABI exception codes enabled at unit entry by `-debug` or `-fec=size*`.
///
/// # Arguments
///
/// * `dialect` - Active [`coblang_diag::DialectConfig`].
#[must_use]
fn initial_unit_ec_size_codes(dialect: &coblang_diag::DialectConfig) -> Vec<u16> {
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
fn classify_non_ec_turn_token(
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

/// Computes `(feature_flags, dump_on, mem_chk_on)` for a unit's debug, trace, dump, and stack-check settings.
///
/// # Arguments
///
/// * `unit_decl_span` - Unit `PROCEDURE DIVISION` header [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
fn compute_unit_debug_feature_flags(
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
fn init_unit_debug_plan(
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
fn collect_unit_declaratives(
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
fn collect_ec_declarative_rule(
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
const fn debugging_dialect_label(dialect: &coblang_diag::DialectConfig) -> &'static str {
    dialect.base_dialect.display_label()
}

/// Emits dialect obsolescence or strict non-conformance diagnostics for `USE FOR DEBUGGING` (`syn_misc/0094`).
///
/// # Arguments
///
/// * `diag_sp` - Span of the final debugging target (or declarative header when empty).
/// * `ctx` - Active [`UnitLowerCtx`].
fn emit_use_for_debugging_dialect_check(diag_sp: SourceSpan, ctx: &mut UnitLowerCtx<'_>) {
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
fn finalize_debug_proc_targets(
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
fn resolve_single_debug_target(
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
fn resolve_named_debug_target(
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
fn validate_debug_dref_plain(dref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> bool {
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
fn register_debug_data_item(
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
fn widen_debug_item_contents(root_id: DataItemId, content_len: u32, items: &mut [HirDataItem]) {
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
fn configure_cobol2023_debug_item_odo(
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

/// Parameters for [`push_cobol2023_debug_odo_tail`].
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

/// Appends the `OCCURS 1 TO 76 DEPENDING ON` byte element and `77` ODO counter for `Cobol2023` `DEBUG-ITEM`.
///
/// # Arguments
///
/// * `items` - Unit `HirDataItem` arena.
/// * `args` - [`Cobol2023OdoTailArgs`] layout metadata.
fn push_cobol2023_debug_odo_tail(items: &mut Vec<HirDataItem>, args: Cobol2023OdoTailArgs) {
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

/// Evaluates `obj_expr`, verifies `DataCategory::ObjectReference`, and stores it into `EXCEPTION-OBJECT`.
///
/// # Arguments
///
/// * `obj_expr` - Raised exception object AST [`Expr`].
/// * `span` - Enclosing `RAISE` statement span.
/// * `out` - Output [`HirStmt`] vector.
/// * `ctx` - Active [`UnitLowerCtx`].
fn emit_raise_exception_object(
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
fn resolve_exception_object_reg_place(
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

/// Injects `__M13_RT__:SEC_EXIT:<sec_end_pid>` runtime guards for `-fsection-exit-check` and `-fimplicit-goback-check`.
///
/// # Arguments
///
/// * `entry_stmts` - Top-level entry statement block.
/// * `procedures` - Lowered [`HirParagraph`] slice.
/// * `normal_proc_cnt` - Count of non-declarative procedures.
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
fn apply_flow_check_instrumentation(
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
fn inject_section_exit_guard_block(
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
fn format_debug_line_tag(raw_line: &str, plan: &UnitDebugInstrumentationPlan) -> String {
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
fn last_leaf_stmt_span(stmt: &HirStmt) -> SourceSpan {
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
fn remap_cobol2023_dbg_place(pl: &mut HirPlace, spec: &Cobol2023DbgOdoSpec) {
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
fn remap_cobol2023_dbg_expr(expr: &mut HirExpr, spec: &Cobol2023DbgOdoSpec) {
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
fn remap_cobol2023_dbg_cond(cond: &mut coblang_hir::HirCondition, spec: &Cobol2023DbgOdoSpec) {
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
fn bump_cobol2023_dbg_odo_block(stmts: Vec<HirStmt>, spec: &Cobol2023DbgOdoSpec) -> Vec<HirStmt> {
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
fn bump_cobol2023_dbg_leaf_stmt(stmt: HirStmt, spec: &Cobol2023DbgOdoSpec, out: &mut Vec<HirStmt>) {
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
fn remap_cobol2023_dbg_expr_slice(exprs: &mut [HirExpr], spec: &Cobol2023DbgOdoSpec) {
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
fn emit_cobol2023_dbg_loop(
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
fn emit_cobol2023_dbg_assign_arith(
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
fn emit_cobol2023_dbg_move_with_odo_bump(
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
fn lookup_proc_debug_hook(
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
fn instrument_stmt_block(stmts: Vec<HirStmt>, plan: &UnitDebugInstrumentationPlan) -> Vec<HirStmt> {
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
fn emit_jump_debug_stmt(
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
fn emit_stmt_pre_read_hooks(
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
fn instrument_call_debug_stmt(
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
fn emit_alter_debug_traces(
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
fn instrument_loop_debug_stmt(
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

/// Instruments File I/O statements (`OPEN`, `CLOSE`, `READ`, `WRITE`, `REWRITE`, `DELETE`, `START`) with `USE FOR DEBUGGING` hooks or forwards plain statements unchanged.
///
/// # Arguments
///
/// * `stmt` - Non-control-flow [`HirStmt`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
fn instrument_file_or_plain_debug_stmt(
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
fn emit_file_list_debug_traces(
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
fn maybe_emit_direct_record_write_trace(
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
fn attach_or_defer_file_key_trace(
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
fn make_file_debug_trace(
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
fn collect_cond_perform_hooks(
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
fn collect_expr_perform_hooks(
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
fn make_place_debug_trace(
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
fn resolve_site_debug_name(
    pl: &HirPlace,
    dname: &str,
    plan: &UnitDebugInstrumentationPlan,
) -> String {
    plan.site_qual_names
        .get(&(pl.span.file_id, pl.span.start.as_u32()))
        .cloned()
        .unwrap_or_else(|| String::from(dname))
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

/// Returns `true` when `stmt` or any nested statement/expression observes `LAST EXCEPTION`.
///
/// # Arguments
///
/// * `stmt` - Inspected [`Stmt`].
/// * `interner` - Shared [`coblang_diag::SymbolInterner`].
#[must_use]
fn stmt_observes_last_exception(stmt: &Stmt, interner: &coblang_diag::SymbolInterner) -> bool {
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
fn perform_ctrl_observes_last_exception(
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
fn cond_observes_last_exception(cond: &Condition, interner: &coblang_diag::SymbolInterner) -> bool {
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
fn abbrev_rhs_observes_last_exception(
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
fn expr_observes_last_exception(expr: &Expr, interner: &coblang_diag::SymbolInterner) -> bool {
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
fn collect_proc_div_qualified_drefs(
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
fn collect_sentences_qualified_drefs(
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
fn record_dref_qualified(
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
fn collect_expr_qualified_drefs(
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
fn collect_abbrev_rhs_qualified_drefs(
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
fn collect_cond_qualified_drefs(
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
fn collect_perform_ctrl_qualified_drefs(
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
fn collect_stmt_qualified_drefs(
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
fn collect_size_error_qualified_drefs(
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
fn collect_non_arith_stmt_qualified_drefs(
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

/// Mode of [`HirPlace`] access (`ReadAccess` vs `WriteAccess`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaceAccessKind {
    /// Source read access.
    ReadAccess,
    /// Target write/modification access.
    WriteAccess,
}

/// Collects monitored read and write [`HirPlace`] accesses on a single top-level [`HirStmt`].
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Output `(HirPlace, name, section)` vector for `AllReferences` reads.
/// * `writes` - Output `(HirPlace, name, section)` vector for `WriteOnly` / `AllReferences` writes.
fn collect_stmt_data_hooks(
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

/// Collects monitored read/write [`HirPlace`] hooks on string, sort-transfer, `CALL`, pointer, and heap [`HirStmt`] variants.
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
/// * `plan` - Active [`UnitDebugInstrumentationPlan`].
/// * `reads` - Output `(HirPlace, name, section)` vector for `AllReferences` reads.
/// * `writes` - Output `(HirPlace, name, section)` vector for `WriteOnly` / `AllReferences` writes.
fn collect_compound_stmt_data_hooks(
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
fn collect_pointer_and_heap_data_hooks(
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
fn collect_unstring_data_hooks(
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
fn check_based_id_write_hook(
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
fn check_place_hook(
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
fn collect_expr_reads(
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
fn collect_cond_reads(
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
fn stmt_primary_span(stmt: &HirStmt) -> SourceSpan {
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
fn push_scratch_item_place(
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
fn allocate_arith_ec_scratch_pool(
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
fn apply_arith_ec_hoisting(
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
fn expr_has_pow_or_div(expr: &HirExpr) -> bool {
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
fn place_has_pow_or_div(pl: &HirPlace) -> bool {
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
fn cond_has_pow_or_div(cond: &coblang_hir::HirCondition) -> bool {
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
fn hoist_arith_ec_block(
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
fn hoist_assign_or_display_arith_ec(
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
fn hoist_expr_slice_places(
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
fn hoist_assign_arith_stmt(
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
fn next_scratch_dec(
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
const fn dec_const_sym(sym: SymbolId, span: SourceSpan) -> HirExpr {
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
fn normalize_direct_pow_zero_neg(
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
fn hoist_places_in_expr(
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
fn hoist_cond_pow_div(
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
fn hoist_place_subs_and_refmod(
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
fn hoist_subexpr_pow_div(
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
fn hoist_subexpr_pow_div_with_span(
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
fn emit_hoisted_pow_or_div_op(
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
fn build_hoisted_pow_ose(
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
fn collect_proc_div_alt_entry_names(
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
fn collect_stmt_alt_entry_names(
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
fn is_synth_alt_entry_para(p_name: &str) -> bool {
    p_name.starts_with("__COBLANG_ALT_ENTRY_") && !p_name.starts_with("__COBLANG_ALT_ENTRY_GOTO_")
}

/// Returns `true` if `p_name` is a compiler-synthesized `ENTRY` or `ENTRY FOR GO TO` paragraph.
///
/// # Arguments
///
/// * `p_name` - Procedure identifier string.
#[must_use]
fn is_any_synth_entry_para(p_name: &str) -> bool {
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
fn make_rt_hook_stmt(mut cmd: String, payload: String, span: SourceSpan) -> HirStmt {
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

/// Context passed down into [`instrument_prof_stmt_block`] while instrumenting a paragraph body.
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

/// Instruments `entry_stmts` and `procedures` with `-fprof` `MODULE`, `SECTION`, `PARAGRAPH`, `ENTRY`, and `CALL` hooks.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable pre-paragraph statement vector.
/// * `procedures` - Mutable unit procedure slice.
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
fn apply_prof_instrumentation(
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
fn build_static_prof_registrations(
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
fn instrument_prof_procedures(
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
fn push_prof_para_epilogue(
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
fn collect_static_prof_regs_in_stmts(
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

/// Extracts a literal `CALL` target name or `"(dynamic)"` for `-fprof`.
///
/// # Arguments
///
/// * `callee` - `CALL` target [`HirExpr`].
#[must_use]
fn extract_call_prof_name(callee: &HirExpr) -> String {
    if let HirExpr::Const {
        value: HirConstValue::Bytes(bytes),
        ..
    } = callee
    {
        String::from_utf8_lossy(bytes).trim().to_owned()
    } else {
        String::from("(dynamic)")
    }
}

/// Wraps `Call`, `AltEntry`, `Jump`, `FlowExit`, and `Return` statements inside `stmts` with `-fprof` hooks.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `bctx` - Enclosing [`ProfBlockCtx`].
fn instrument_prof_stmt_block(stmts: Vec<HirStmt>, bctx: &ProfBlockCtx<'_>) -> Vec<HirStmt> {
    let sec_name = bctx.sec_name;
    let par_name = bctx.par_name;
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: instrument_prof_stmt_block(body, bctx),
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
                    then_body: instrument_prof_stmt_block(then_body, bctx),
                    else_body: instrument_prof_stmt_block(else_body, bctx),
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
                    body: instrument_prof_stmt_block(body, bctx),
                    cycle_step: instrument_prof_stmt_block(cycle_step, bctx),
                    span,
                });
            }
            HirStmt::AltEntry(spec) => {
                let ent_span = spec.span;
                let ent_str = bctx
                    .plan
                    .alt_entry_names
                    .get(&spec.entry_name)
                    .cloned()
                    .unwrap_or_default();
                out.push(HirStmt::AltEntry(spec));
                out.extend(bctx.reg_stmts.iter().cloned());
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:0:ALT"),
                    String::from("\t\t"),
                    bctx.unit_decl_span,
                ));
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:3:ALT"),
                    format!("{sec_name}\t{par_name}\t"),
                    bctx.par_span,
                ));
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:1:ALT"),
                    format!("{sec_name}\t{par_name}\t{ent_str}"),
                    ent_span,
                ));
            }
            HirStmt::Call(mut spec) => {
                let c_span = spec.span;
                let callee_name = extract_call_prof_name(&spec.callee);
                spec.on_exception = instrument_prof_stmt_block(spec.on_exception, bctx);
                spec.not_on_exception = instrument_prof_stmt_block(spec.not_on_exception, bctx);
                out.push(HirStmt::Call(spec));
                let payload = format!("{sec_name}\t{par_name}\t{callee_name}");
                out.push(make_rt_hook_stmt(
                    String::from("PROF:ENTER:4"),
                    payload.clone(),
                    c_span,
                ));
                out.push(make_rt_hook_stmt(
                    String::from("PROF:LEAVE:4:0"),
                    payload,
                    c_span,
                ));
            }
            other => instrument_prof_exit_or_other_stmt(other, bctx, &mut out),
        }
    }
    out
}

/// Wraps `Jump`, `FlowExit`, and `Return` statements with `-fprof` leave/flush hooks or forwards plain statements unchanged.
///
/// # Arguments
///
/// * `stmt` - Non-branch/non-call [`HirStmt`].
/// * `bctx` - Enclosing [`ProfBlockCtx`].
/// * `out` - Output [`HirStmt`] accumulator.
fn instrument_prof_exit_or_other_stmt(
    stmt: HirStmt,
    bctx: &ProfBlockCtx<'_>,
    out: &mut Vec<HirStmt>,
) {
    let sec_name = bctx.sec_name;
    let par_name = bctx.par_name;
    match stmt {
        HirStmt::Jump {
            targets,
            depending_on,
            span,
        } => {
            out.push(make_rt_hook_stmt(
                String::from("PROF:LEAVE:3:0"),
                format!("{sec_name}\t{par_name}\t"),
                span,
            ));
            out.push(HirStmt::Jump {
                targets,
                depending_on,
                span,
            });
        }
        HirStmt::FlowExit { kind, span } => {
            if matches!(
                kind,
                coblang_hir::HirFlowExitKind::ExitParagraph
                    | coblang_hir::HirFlowExitKind::ExitSection
            ) {
                out.push(make_rt_hook_stmt(
                    String::from("PROF:LEAVE:3:0"),
                    format!("{sec_name}\t{par_name}\t"),
                    span,
                ));
            }
            out.push(HirStmt::FlowExit { kind, span });
        }
        HirStmt::Return { mode, code, span } => {
            if mode == HirReturnMode::StopRun {
                out.push(make_rt_hook_stmt(
                    String::from("PROF:FLUSH"),
                    String::new(),
                    span,
                ));
            } else {
                out.push(make_rt_hook_stmt(
                    String::from("PROF:LEAVE:0:1"),
                    String::from("\t\t"),
                    span,
                ));
            }
            out.push(HirStmt::Return { mode, code, span });
        }
        other => out.push(other),
    }
}

/// Returns `true` if any statement in `entry_stmts` or `procedures[..normal_proc_cnt]` carries a `TRACE:SET_CONT:0` hook.
///
/// # Arguments
///
/// * `entry_stmts` - Unit entry statements.
/// * `procedures` - Unit procedures.
/// * `normal_proc_cnt` - Exclusive upper bound of non-declarative procedures.
#[must_use]
fn unit_has_set_trace_cont(
    entry_stmts: &[HirStmt],
    procedures: &[HirParagraph],
    normal_proc_cnt: u32,
) -> bool {
    block_has_set_trace_cont(entry_stmts)
        || procedures
            .iter()
            .take(normal_proc_cnt as usize)
            .any(|p| block_has_set_trace_cont(&p.statements))
}

/// Recursively checks `stmts` for a `TRACE:SET_CONT:0` [`HirStmt::DebugTrace`] hook.
///
/// # Arguments
///
/// * `stmts` - Statement slice to inspect.
#[must_use]
fn block_has_set_trace_cont(stmts: &[HirStmt]) -> bool {
    stmts.iter().any(|st| match st {
        HirStmt::DebugTrace(dt) => dt.line_text == "__M13_RT__:TRACE:SET_CONT:0",
        HirStmt::Sentence { body, .. } | HirStmt::Loop { body, .. } => {
            block_has_set_trace_cont(body)
        }
        HirStmt::If {
            then_body,
            else_body,
            ..
        } => block_has_set_trace_cont(then_body) || block_has_set_trace_cont(else_body),
        _ => false,
    })
}

/// Instruments `entry_stmts` and `procedures` with `-ftrace` / `-ftraceall` / `$SET TRACE` runtime trace events.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable pre-paragraph statement vector.
/// * `procedures` - Mutable unit procedure slice.
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` for unconditional CLI trace or `"TRACE:SET_"` for `$SET TRACE` candidates.
fn apply_trace_instrumentation(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
) {
    let first_body_span = entry_stmts
        .iter()
        .find(|s| is_user_entry_stmt(s))
        .map(stmt_primary_span)
        .or_else(|| {
            procedures
                .iter()
                .take(normal_proc_cnt as usize)
                .next()
                .map(|p| p.span)
        })
        .unwrap_or(plan.unit_decl_span);
    let orig_entry = std::mem::take(entry_stmts);
    let mut new_entry = vec![make_rt_hook_stmt(
        format!("{hook_prefix}TOGGLE:2"),
        String::new(),
        plan.unit_decl_span,
    )];
    if let Some(decl_sp) = plan.decl_anchor_span {
        new_entry.push(make_rt_hook_stmt(
            format!("{hook_prefix}MOD_ENTRY_DECL"),
            plan.unit_orig_name.clone(),
            decl_sp,
        ));
    } else {
        new_entry.push(make_rt_hook_stmt(
            format!("{hook_prefix}EV:0"),
            plan.unit_orig_name.clone(),
            first_body_span,
        ));
    }
    new_entry.extend(instrument_trace_stmt_block(orig_entry, plan, hook_prefix));
    *entry_stmts = new_entry;

    for para in procedures.iter_mut().take(normal_proc_cnt as usize) {
        let p_orig = plan
            .proc_orig_names
            .get(&para.id)
            .cloned()
            .unwrap_or_default();
        let orig_body = std::mem::take(&mut para.statements);
        let mut p_body = Vec::new();
        if !is_any_synth_entry_para(&p_orig) {
            let kind_id = if para.kind == coblang_hir::HirProcKind::SectionHeader {
                1
            } else {
                2
            };
            p_body.push(make_rt_hook_stmt(
                format!("{hook_prefix}EV:{kind_id}"),
                p_orig,
                para.span,
            ));
        }
        p_body.extend(instrument_trace_stmt_block(orig_body, plan, hook_prefix));
        para.statements = p_body;
    }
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

/// Resolves `(trace_procs, trace_stmts)` for the active unit from CLI `-ftrace`/`-ftraceall`
/// and `$SET TRACE` / `$SET NOTRACE` directives.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `unit_span_opt` - Optional unit span used to bound scoped `$SET` directives.
#[must_use]
fn resolve_unit_trace_modes(
    ctx: &UnitLowerCtx<'_>,
    unit_span_opt: Option<SourceSpan>,
) -> (bool, bool) {
    let mut trace_stmts = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::Traceall)
        == Some(&coblang_diag::FeatureDisposition::Ok);
    let mut trace_procs = trace_stmts
        || ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::Trace)
            == Some(&coblang_diag::FeatureDisposition::Ok)
        || ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SetTrace)
            == Some(&coblang_diag::FeatureDisposition::Ok);
    if ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::SetNotrace)
        == Some(&coblang_diag::FeatureDisposition::Ok)
    {
        trace_procs = false;
        trace_stmts = false;
    }
    for rec in ctx.turn_directives {
        if let Some(us) = unit_span_opt
            && (rec.span.file_id != us.file_id
                || rec.span.start.as_u32() > us.start.as_u32().saturating_add(us.len.as_u32()))
        {
            continue;
        }
        for nm in &rec.exception_names {
            let up = nm.trim().to_ascii_uppercase();
            if matches!(up.as_str(), "TRACE" | "COB-TRACE") {
                match rec.state {
                    TurnCheckingState::Disabled => {
                        trace_procs = false;
                        trace_stmts = false;
                    }
                    TurnCheckingState::Enabled | TurnCheckingState::EnabledWithLocation => {
                        trace_procs = true;
                    }
                }
            } else if up == "NOTRACE" {
                trace_procs = false;
                trace_stmts = false;
            }
        }
    }
    (trace_procs, trace_stmts)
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

/// Returns `true` when `-ftrace` or `-ftraceall` procedure/statement tracing is enabled.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
#[must_use]
fn unit_may_trace_procs(ctx: &UnitLowerCtx<'_>) -> bool {
    resolve_unit_trace_modes(ctx, None).0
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

/// Instruments `stmts` with `Entry:` (`AltEntry`), `Exit:` (`GOBACK`/`EXIT PROGRAM`), and `-ftraceall` verb events.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
fn instrument_trace_stmt_block(
    stmts: Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
) -> Vec<HirStmt> {
    let mut auto_emit = plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::TRACE_STMTS);
    instrument_trace_stmt_block_inner(stmts, plan, hook_prefix, &mut auto_emit)
}

/// Recursively instruments `stmts` for `-ftrace` / `-ftraceall`, honoring `TRACE:AUTO:{0|1}` guards.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
/// * `auto_emit` - Mutable auto-trace state toggled by `TRACE:AUTO:{0|1}` markers.
fn instrument_trace_stmt_block_inner(
    stmts: Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
    auto_emit: &mut bool,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len() * 2);
    for stmt in stmts {
        if let HirStmt::DebugTrace(ref dt) = stmt {
            if dt.line_text == "__M13_RT__:TRACE:AUTO:0" {
                *auto_emit = false;
                continue;
            }
            if dt.line_text == "__M13_RT__:TRACE:AUTO:1" {
                *auto_emit = plan
                    .feature_flags
                    .contains(UnitDebugFeatureFlags::TRACE_STMTS);
                continue;
            }
        }
        match stmt {
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: instrument_trace_stmt_block_inner(body, plan, hook_prefix, auto_emit),
                    span,
                });
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                maybe_push_auto_trace_verb(plan, *auto_emit, hook_prefix, "IF", span, &mut out);
                let mut then_auto = *auto_emit;
                let mut else_auto = *auto_emit;
                out.push(HirStmt::If {
                    cond,
                    then_body: instrument_trace_stmt_block_inner(
                        then_body,
                        plan,
                        hook_prefix,
                        &mut then_auto,
                    ),
                    else_body: instrument_trace_stmt_block_inner(
                        else_body,
                        plan,
                        hook_prefix,
                        &mut else_auto,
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
                let mut body_auto = *auto_emit;
                let mut step_auto = *auto_emit;
                out.push(HirStmt::Loop {
                    kind,
                    test_before,
                    until,
                    body: instrument_trace_stmt_block_inner(
                        body,
                        plan,
                        hook_prefix,
                        &mut body_auto,
                    ),
                    cycle_step: instrument_trace_stmt_block_inner(
                        cycle_step,
                        plan,
                        hook_prefix,
                        &mut step_auto,
                    ),
                    span,
                });
            }
            other => {
                instrument_trace_handler_or_leaf_stmt(
                    other,
                    plan,
                    hook_prefix,
                    *auto_emit,
                    &mut out,
                );
            }
        }
    }
    out
}

/// Instruments two paired handler blocks (`on_size_error`/`not_on_size_error` or `on_exception`/`not_on_exception`) under fresh `TRACE_STMTS` auto-emit flags.
///
/// # Arguments
///
/// * `first` - Primary event handler [`HirStmt`] block.
/// * `second` - Negated event handler [`HirStmt`] block.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
fn instrument_trace_handler_pair(
    first: Vec<HirStmt>,
    second: Vec<HirStmt>,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
) -> (Vec<HirStmt>, Vec<HirStmt>) {
    let trace_stmts = plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::TRACE_STMTS);
    let mut first_auto = trace_stmts;
    let mut second_auto = trace_stmts;
    (
        instrument_trace_stmt_block_inner(first, plan, hook_prefix, &mut first_auto),
        instrument_trace_stmt_block_inner(second, plan, hook_prefix, &mut second_auto),
    )
}

/// Instruments arithmetic, `CALL`, `Return`, and leaf [`HirStmt`] variants for `-ftrace` / `-ftraceall`.
///
/// # Arguments
///
/// * `stmt` - Non-control-flow [`HirStmt`].
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
/// * `auto_emit` - Current auto-trace enablement state.
/// * `out` - Output [`HirStmt`] accumulator.
fn instrument_trace_handler_or_leaf_stmt(
    stmt: HirStmt,
    plan: &UnitDebugInstrumentationPlan,
    hook_prefix: &str,
    auto_emit: bool,
    out: &mut Vec<HirStmt>,
) {
    match stmt {
        HirStmt::AltEntry(spec) => {
            let ent_orig = plan
                .alt_entry_names
                .get(&spec.entry_name)
                .cloned()
                .unwrap_or_default();
            let ent_cmd = if plan
                .feature_flags
                .contains(UnitDebugFeatureFlags::TRACE_STMTS)
            {
                format!("{hook_prefix}EV:0")
            } else {
                format!("{hook_prefix}EV_CUR:0")
            };
            let ent_sp = spec.span;
            out.push(HirStmt::AltEntry(spec));
            out.push(make_rt_hook_stmt(ent_cmd, ent_orig, ent_sp));
        }
        HirStmt::AssignArith {
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            span,
        } => {
            maybe_push_auto_trace_verb(plan, auto_emit, hook_prefix, "COMPUTE", span, out);
            let (on_size_error, not_on_size_error) =
                instrument_trace_handler_pair(on_size_error, not_on_size_error, plan, hook_prefix);
            out.push(HirStmt::AssignArith {
                targets,
                expr,
                on_size_error,
                not_on_size_error,
                span,
            });
        }
        HirStmt::DivideRemainder(mut spec) => {
            maybe_push_auto_trace_verb(plan, auto_emit, hook_prefix, "COMPUTE", spec.span, out);
            let (se, nse) = instrument_trace_handler_pair(
                spec.on_size_error,
                spec.not_on_size_error,
                plan,
                hook_prefix,
            );
            spec.on_size_error = se;
            spec.not_on_size_error = nse;
            out.push(HirStmt::DivideRemainder(spec));
        }
        HirStmt::Call(mut spec) => {
            maybe_push_auto_trace_verb(plan, auto_emit, hook_prefix, "CALL", spec.span, out);
            let (ex, nex) = instrument_trace_handler_pair(
                spec.on_exception,
                spec.not_on_exception,
                plan,
                hook_prefix,
            );
            spec.on_exception = ex;
            spec.not_on_exception = nex;
            out.push(HirStmt::Call(spec));
        }
        HirStmt::Return { mode, code, span } => {
            maybe_push_auto_trace_verb(
                plan,
                auto_emit,
                hook_prefix,
                return_mode_trace_label(mode),
                span,
                out,
            );
            if matches!(mode, HirReturnMode::Goback | HirReturnMode::ExitProgram) {
                out.push(make_rt_hook_stmt(
                    format!("{hook_prefix}EV_CUR:4"),
                    plan.unit_orig_name.clone(),
                    span,
                ));
            }
            out.push(HirStmt::Return { mode, code, span });
        }
        other => {
            if let Some(vname) = trace_verb_label(&other) {
                maybe_push_auto_trace_verb(
                    plan,
                    auto_emit,
                    hook_prefix,
                    vname,
                    stmt_primary_span(&other),
                    out,
                );
            }
            out.push(other);
        }
    }
}

/// Appends an `{hook_prefix}EV:3` verb hook when statement-level auto-tracing is active.
///
/// # Arguments
///
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `auto_emit` - Whether automatic statement tracing is currently unmasked.
/// * `hook_prefix` - `"TRACE:"` or `"TRACE:SET_"`.
/// * `verb` - Canonical `GnuCOBOL` verb label.
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
fn maybe_push_auto_trace_verb(
    plan: &UnitDebugInstrumentationPlan,
    auto_emit: bool,
    hook_prefix: &str,
    verb: &str,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
) {
    if plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::TRACE_STMTS)
        && auto_emit
    {
        out.push(make_rt_hook_stmt(
            format!("{hook_prefix}EV:3"),
            String::from(verb),
            span,
        ));
    }
}

/// Maps a [`HirReturnMode`] to its `GnuCOBOL` `-ftraceall` verb label.
///
/// # Arguments
///
/// * `mode` - Return statement mode.
#[must_use]
const fn return_mode_trace_label(mode: HirReturnMode) -> &'static str {
    match mode {
        HirReturnMode::StopRun => "STOP RUN",
        HirReturnMode::Goback => "GOBACK",
        HirReturnMode::ExitProgram => "EXIT PROGRAM",
    }
}

/// Maps a non-`Return` executable [`HirStmt`] to its `GnuCOBOL` `-ftraceall` verb label.
///
/// # Arguments
///
/// * `stmt` - Inspected [`HirStmt`].
#[must_use]
const fn trace_verb_label(stmt: &HirStmt) -> Option<&'static str> {
    match stmt {
        HirStmt::Move { .. } => Some("MOVE"),
        HirStmt::AssignArith { .. } | HirStmt::DivideRemainder(_) => Some("COMPUTE"),
        HirStmt::Display { .. } | HirStmt::DisplayGuarded { .. } | HirStmt::DisplayEnv { .. } => {
            Some("DISPLAY")
        }
        HirStmt::Accept(_) => Some("ACCEPT"),
        HirStmt::PerformRange { .. } => Some("PERFORM"),
        HirStmt::Jump { .. } => Some("GO TO"),
        HirStmt::Call(_) => Some("CALL"),
        HirStmt::Cancel { .. } => Some("CANCEL"),
        HirStmt::Initialize { .. } => Some("INITIALIZE"),
        HirStmt::StringVerb(_) => Some("STRING"),
        HirStmt::Unstring(_) => Some("UNSTRING"),
        HirStmt::Inspect(_) => Some("INSPECT"),
        HirStmt::SetPointer(_) | HirStmt::SetSwitch { .. } => Some("SET"),
        HirStmt::FlowExit { .. } => Some("EXIT"),
        _ => None,
    }
}

/// Returns `true` when `stmt` represents an executable user statement rather than a
/// compiler-synthesized `SetTurn` or `__M13_RT__:*` runtime setup hook.
///
/// # Arguments
///
/// * `stmt` - Candidate [`HirStmt`].
#[must_use]
fn is_user_entry_stmt(stmt: &HirStmt) -> bool {
    match stmt {
        HirStmt::SetTurn(_) => false,
        HirStmt::DebugTrace(d) => !d.line_text.starts_with("__M13_RT__:"),
        _ => true,
    }
}

/// Returns the non-negative high-order integer digit capacity (`0..=18`) of a fixed-point PIC target.
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
#[must_use]
fn target_fixed_int_digits(ty: &HirType) -> Option<usize> {
    match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. }
        | HirType::BinaryInt {
            digits,
            scale,
            trunc: TruncationPolicy::TruncateToPic,
            ..
        } => {
            let k = i32::from(digits.get()) - i32::from(scale.get());
            usize::try_from(k).ok().filter(|&v| v <= 18)
        }
        _ => None,
    }
}

/// Returns `true` if `expr` references a `COMP-1` / `COMP-2` / `FLOAT-*` floating-point place.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
#[must_use]
fn expr_uses_float_place(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Place(pl) => matches!(
            pl.effective_ty,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
        ),
        HirExpr::Binary { lhs, rhs, .. } => {
            expr_uses_float_place(lhs) || expr_uses_float_place(rhs)
        }
        HirExpr::Neg(inner) => expr_uses_float_place(inner),
        _ => false,
    }
}

/// Assignment targets, wide scratch place, expression, and `10^k` bounds for [`emit_iso2023_truncation_assign`].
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

/// Emits an ISO 2023 fixed-point `AssignArith` pair that records `EC-SIZE-TRUNCATION` when high-order digits are lost.
///
/// # Arguments
///
/// * `req` - [`Iso2023TruncAssignReq`] specifying targets, wide scratch place, expression, and `±10^k` threshold symbols.
/// * `proc_lbl` - Enclosing paragraph/section label for `EXCEPTION-LOCATION`.
/// * `pool` - Unit [`ArithEcScratchPool`].
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
fn emit_iso2023_truncation_assign(
    req: Iso2023TruncAssignReq,
    proc_lbl: &str,
    pool: &ArithEcScratchPool,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
) {
    let Iso2023TruncAssignReq {
        targets,
        t_wide,
        expr,
        pos_sym,
        neg_sym,
    } = req;
    let dummy_decl = HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    };
    let pos_lim = dec_const_sym(pos_sym, span);
    let neg_lim = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: neg_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::Negative,
        },
        span,
    };
    let ec_id = ExceptionCode::EcSizeTruncation.to_abi_id();
    let first_rnd = targets.first().map_or(HirRounding::Truncate, |(_, r)| *r);
    let trunc_chk = HirStmt::If {
        cond: coblang_hir::HirCondition::Or(
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Ge,
                lhs: HirExpr::Place(t_wide.clone()),
                rhs: pos_lim,
            }),
            Box::new(coblang_hir::HirCondition::Compare {
                op: HirRelOp::Le,
                lhs: HirExpr::Place(t_wide.clone()),
                rhs: neg_lim,
            }),
        ),
        then_body: vec![
            HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                section: dummy_decl,
                line_text: format!("__M13_RT__:NOTE_EC:{ec_id}:COMPUTE"),
                name_text: String::from(proc_lbl),
                subscripts: Vec::new(),
                contents: HirDebugContents::Spaces,
                span,
            })),
            HirStmt::CheckException(coblang_hir::HirCheckExceptionStmt {
                location_sym: pool.loc_sym,
                statement_sym: pool.sym_compute,
                span,
            }),
        ],
        else_body: Vec::new(),
        span,
    };
    out.push(HirStmt::AssignArith {
        targets: vec![(t_wide.clone(), first_rnd)],
        expr,
        on_size_error: Vec::new(),
        not_on_size_error: vec![trunc_chk],
        span,
    });
    out.push(HirStmt::AssignArith {
        targets,
        expr: HirExpr::Place(t_wide),
        on_size_error: Vec::new(),
        not_on_size_error: Vec::new(),
        span,
    });
}

/// Collects `Cobol2023` file connectors with declared `FILE STATUS` items so non-`"00"` I/O statuses
/// also populate `LAST EXCEPTION` (`FUNCTION EXCEPTION-STATUS` / `EXCEPTION-STATEMENT` / `EXCEPTION-FILE`).
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `out` - Destination `FileConnectorId -> (file_name, status_place)` map.
fn collect_iso2023_io_status_hooks(
    ctx: &UnitLowerCtx<'_>,
    out: &mut BTreeMap<FileConnectorId, (String, HirPlace)>,
) {
    for fc in ctx.files.iter() {
        if let Some((st_id, st_item)) = fc.status_item.and_then(|id| {
            ctx.layout
                .items
                .get(id.as_u32() as usize)
                .map(|it| (id, it))
        }) {
            let fname = ctx
                .interner
                .resolve_canonical(fc.name)
                .unwrap_or("FILE")
                .to_owned();
            let st_pl = HirPlace {
                item: st_id,
                static_offset: st_item.byte_offset,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: st_item.ty.clone(),
                check_mask: ExceptionCheckMask::NONE,
                span: fc.span,
            };
            out.insert(fc.id, (fname, st_pl));
        }
    }
}

/// Injects `SYNC_IO` status-inspection hooks after file I/O statements on `Cobol2023` units.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable pre-paragraph statement vector.
/// * `procedures` - Mutable unit procedure slice.
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
fn apply_iso2023_io_status_sync(
    entry_stmts: &mut Vec<HirStmt>,
    procedures: &mut [HirParagraph],
    normal_proc_cnt: u32,
    plan: &UnitDebugInstrumentationPlan,
) {
    *entry_stmts = sync_iso2023_io_stmt_block(std::mem::take(entry_stmts), "", plan);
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
            sync_iso2023_io_stmt_block(std::mem::take(&mut para.statements), &proc_lbl, plan);
    }
}

/// Recursively walks `stmts` and appends `SYNC_IO` hooks after `File*` statements referencing `iso2023_io_status_hooks`.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
fn sync_iso2023_io_stmt_block(
    stmts: Vec<HirStmt>,
    proc_lbl: &str,
    plan: &UnitDebugInstrumentationPlan,
) -> Vec<HirStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for st in stmts {
        match st {
            HirStmt::Sentence { body, span } => out.push(HirStmt::Sentence {
                body: sync_iso2023_io_stmt_block(body, proc_lbl, plan),
                span,
            }),
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => out.push(HirStmt::If {
                cond,
                then_body: sync_iso2023_io_stmt_block(then_body, proc_lbl, plan),
                else_body: sync_iso2023_io_stmt_block(else_body, proc_lbl, plan),
                span,
            }),
            HirStmt::Loop {
                kind,
                test_before,
                until,
                body,
                cycle_step,
                span,
            } => out.push(HirStmt::Loop {
                kind,
                test_before,
                until,
                body: sync_iso2023_io_stmt_block(body, proc_lbl, plan),
                cycle_step: sync_iso2023_io_stmt_block(cycle_step, proc_lbl, plan),
                span,
            }),
            HirStmt::FileOpen(s) => {
                let fcs: Vec<FileConnectorId> = s.entries.iter().map(|e| e.file).collect();
                let sp = s.span;
                out.push(HirStmt::FileOpen(s));
                for fc in fcs {
                    maybe_push_io_sync(fc, "OPEN", proc_lbl, sp, plan, &mut out);
                }
            }
            HirStmt::FileClose(s) => {
                let fcs: Vec<FileConnectorId> = s.entries.iter().map(|e| e.file).collect();
                let sp = s.span;
                out.push(HirStmt::FileClose(s));
                for fc in fcs {
                    maybe_push_io_sync(fc, "CLOSE", proc_lbl, sp, plan, &mut out);
                }
            }
            HirStmt::FileRead(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_condition, fc, "READ", proc_lbl, sp, plan);
                s.not_on_condition = sync_iso2023_io_stmt_block(s.not_on_condition, proc_lbl, plan);
                out.push(HirStmt::FileRead(s));
                maybe_push_io_sync(fc, "READ", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileWrite(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_event, fc, "WRITE", proc_lbl, sp, plan);
                s.not_on_event = sync_iso2023_io_stmt_block(s.not_on_event, proc_lbl, plan);
                out.push(HirStmt::FileWrite(s));
                maybe_push_io_sync(fc, "WRITE", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileRewrite(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_invalid_key, fc, "REWRITE", proc_lbl, sp, plan);
                s.not_on_invalid_key =
                    sync_iso2023_io_stmt_block(s.not_on_invalid_key, proc_lbl, plan);
                out.push(HirStmt::FileRewrite(s));
                maybe_push_io_sync(fc, "REWRITE", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileDelete(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_invalid_key, fc, "DELETE", proc_lbl, sp, plan);
                s.not_on_invalid_key =
                    sync_iso2023_io_stmt_block(s.not_on_invalid_key, proc_lbl, plan);
                out.push(HirStmt::FileDelete(s));
                maybe_push_io_sync(fc, "DELETE", proc_lbl, sp, plan, &mut out);
            }
            HirStmt::FileStart(mut s) => {
                let fc = s.file;
                let sp = s.span;
                prepend_and_sync_handler(&mut s.on_invalid_key, fc, "START", proc_lbl, sp, plan);
                s.not_on_invalid_key =
                    sync_iso2023_io_stmt_block(s.not_on_invalid_key, proc_lbl, plan);
                out.push(HirStmt::FileStart(s));
                maybe_push_io_sync(fc, "START", proc_lbl, sp, plan, &mut out);
            }
            other => out.push(other),
        }
    }
    out
}

/// Prepends a `SYNC_IO` hook at the start of a non-empty inline conditional handler and recurses into it.
///
/// # Arguments
///
/// * `handler` - Mutable inline conditional handler statement list.
/// * `fc` - Target [`FileConnectorId`].
/// * `verb` - Canonical COBOL I/O verb name.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `span` - Statement source span.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
fn prepend_and_sync_handler(
    handler: &mut Vec<HirStmt>,
    fc: FileConnectorId,
    verb: &str,
    proc_lbl: &str,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
) {
    if !handler.is_empty() {
        let mut next = Vec::with_capacity(handler.len() + 1);
        maybe_push_io_sync(fc, verb, proc_lbl, span, plan, &mut next);
        next.extend(sync_iso2023_io_stmt_block(
            std::mem::take(handler),
            proc_lbl,
            plan,
        ));
        *handler = next;
    }
}

/// Appends a `__M13_RT__:SYNC_IO:{verb}` [`HirStmt::DebugTrace`] hook if `fc` has a `Cobol2023` `FILE STATUS` item.
///
/// # Arguments
///
/// * `fc` - Target [`FileConnectorId`].
/// * `verb` - Canonical COBOL I/O verb name.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `span` - Statement source span.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
fn maybe_push_io_sync(
    fc: FileConnectorId,
    verb: &str,
    proc_lbl: &str,
    span: SourceSpan,
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    if let Some((fname, st_pl)) = plan.iso2023_io_status_hooks.get(&fc) {
        let dummy_decl = HirDeclRef {
            owner_unit: ProgramUnitId::new(0),
            proc_start: ProcedureId::new(0),
            proc_end: ProcedureId::new(0),
        };
        out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: dummy_decl,
            line_text: format!("__M13_RT__:SYNC_IO:{verb}"),
            name_text: format!("{proc_lbl}\t{fname}"),
            subscripts: Vec::new(),
            contents: HirDebugContents::PlaceValue(st_pl.clone()),
            span,
        })));
    }
}

/// Maps a resolved [`HirType`] to its [`DumpValueSpec`] for `-fdump` formatting.
///
/// # Arguments
///
/// * `ty` - Resolved item [`HirType`].
/// * `target_endianness` - Active [`coblang_common::TargetEndianness`] for `BinaryEndianness::Native`.
#[must_use]
fn hir_type_to_dump_spec(
    ty: &HirType,
    target_endianness: coblang_common::TargetEndianness,
) -> DumpValueSpec {
    match ty {
        HirType::Group { .. } => DumpValueSpec::Group,
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => {
            let (signed, leading_sign, separate_sign) = match sign {
                NumericSignSpec::Unsigned => (false, false, false),
                NumericSignSpec::EmbeddedTrailing => (true, false, false),
                NumericSignSpec::EmbeddedLeading => (true, true, false),
                NumericSignSpec::SeparateTrailing => (true, false, true),
                NumericSignSpec::SeparateLeading => (true, true, true),
            };
            DumpValueSpec::ZonedDecimal {
                digits: digits.get(),
                scale: u8::try_from(scale.get().max(0)).unwrap_or(0),
                signed,
                leading_sign,
                separate_sign,
            }
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => DumpValueSpec::PackedDecimal {
            digits: digits.get(),
            scale: u8::try_from(scale.get().max(0)).unwrap_or(0),
            signed: *sign == Signedness::Signed,
            comp6: *unsigned_comp6 == Comp6Mode::UnsignedComp6,
        },
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian,
            trunc,
        } => {
            let sc_u8 = u8::try_from(scale.get().max(0)).unwrap_or(0);
            let min_d = if *trunc == TruncationPolicy::FullBinaryRange && *byte_width == 1 {
                3_u8
            } else {
                1_u8
            };
            let disp_digits = digits.get().max(min_d);
            let big_endian = match endian {
                BinaryEndianness::BigEndian => true,
                BinaryEndianness::Native => target_endianness.is_big_endian(),
            };
            DumpValueSpec::BinaryInt {
                digits: disp_digits,
                scale: sc_u8,
                signed: *sign == Signedness::Signed,
                big_endian,
            }
        }
        HirType::Pointer | HirType::ProgramPointer => DumpValueSpec::Pointer,
        HirType::Index => DumpValueSpec::BinaryInt {
            digits: 9,
            scale: 0,
            signed: true,
            big_endian: target_endianness.is_big_endian(),
        },
        _ => DumpValueSpec::Alphanumeric,
    }
}

/// Shared immutable context passed down while recursively expanding Data Division trees for `-fdump`.
struct DumpTreeWalkCtx<'a, 'b> {
    /// Active unit lowering context.
    ctx: &'a UnitLowerCtx<'b>,
    /// `FileConnectorId -> original_fd_name` lookup table.
    fd_names: &'a BTreeMap<FileConnectorId, String>,
}

/// Collects non-synthesized data items (including `FILLER` and `OCCURS` expansions) in `ctx.layout.items` for `-fdump`.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `out` - Output [`DumpVarHookSpec`] vector.
/// * `fd_names_out` - Output `FileConnectorId -> original_fd_name` map.
fn collect_unit_dump_vars(
    ctx: &UnitLowerCtx<'_>,
    out: &mut Vec<DumpVarHookSpec>,
    fd_names_out: &mut BTreeMap<FileConnectorId, String>,
) {
    let fd_scope_ok = ctx
        .dialect
        .dump_divisions_mask
        .contains(coblang_diag::DumpDivisionScope::File);
    for fc in ctx.files.iter() {
        let fd_orig = ctx
            .interner
            .resolve_original(fc.name)
            .unwrap_or("FILE")
            .to_owned();
        if fd_scope_ok && let Some(st_id) = fc.status_item {
            let st_ty = ctx.layout.items.get(st_id.as_u32() as usize).map_or(
                HirType::Alphanumeric {
                    byte_len: 2,
                    justified: JustifiedSpec::Left,
                },
                |it| it.ty.clone(),
            );
            out.push(DumpVarHookSpec {
                section_code: 0,
                level_flags: DumpValueSpec::Alphanumeric.to_packed_bits(1),
                slot_and_offset: 0,
                is_dynamic_base: false,
                display_name: format!("\x01FD_STATUS\t{fd_orig}"),
                place: HirPlace {
                    item: st_id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: Vec::new(),
                    refmod: None,
                    effective_ty: st_ty,
                    check_mask: ExceptionCheckMask::NONE,
                    span: fc.span,
                },
            });
        }
        let _ignored = fd_names_out.insert(fc.id, fd_orig);
    }

    let walk_ctx = DumpTreeWalkCtx {
        ctx,
        fd_names: fd_names_out,
    };
    let mut next_slot_id = 1_u32;
    for item in &ctx.layout.items {
        if item.parent.is_none() && item.ty != HirType::Index {
            collect_root_indexed_by_dump_vars(item, &walk_ctx, &mut next_slot_id, out);
            collect_dump_item_recursive(item, &[], 0, &walk_ctx, &mut next_slot_id, out);
        }
    }
}

/// Emits `INDEX` [`DumpVarHookSpec`] entries (`level == 0`) for every `INDEXED BY` variable owned by `root` or its descendants.
///
/// # Arguments
///
/// * `item` - Current [`HirDataItem`] inside a top-level Data Division tree.
/// * `wctx` - Shared [`DumpTreeWalkCtx`].
/// * `next_slot_id` - Monotonic 1-based slot identifier counter.
/// * `out` - Output [`DumpVarHookSpec`] accumulator.
fn collect_root_indexed_by_dump_vars(
    item: &HirDataItem,
    wctx: &DumpTreeWalkCtx<'_, '_>,
    next_slot_id: &mut u32,
    out: &mut Vec<DumpVarHookSpec>,
) {
    use coblang_diag::DumpDivisionScope as Scope;
    let (sec_code, scope, fd_name) = match item.section {
        HirStorageSection::FileSection(fc_id) => (
            0_i64,
            Scope::File,
            wctx.fd_names.get(&fc_id).map_or("FILE", String::as_str),
        ),
        HirStorageSection::WorkingStorage
        | HirStorageSection::ExternalWorkingStorage { .. }
        | HirStorageSection::InheritedGlobal { .. }
        | HirStorageSection::BasedStorage => (1_i64, Scope::WorkingStorage, ""),
        HirStorageSection::LocalStorage => (2_i64, Scope::LocalStorage, ""),
        HirStorageSection::Linkage => (3_i64, Scope::Linkage, ""),
        _ => return,
    };
    if !wctx.ctx.dialect.dump_divisions_mask.contains(scope) {
        return;
    }
    let parent_dims = item
        .parent
        .and_then(|pid| wctx.ctx.layout.items.get(pid.as_u32() as usize))
        .map_or(0, |p| p.dimensions.len());
    let own_dims = item.dimensions.get(parent_dims..).unwrap_or(&[]);
    let idx_spec =
        hir_type_to_dump_spec(&HirType::Index, wctx.ctx.dialect.target_arch.endianness());
    let level_flags = idx_spec.to_packed_bits(0);
    for dim in own_dims {
        for idx_item in dim
            .indexed_by
            .iter()
            .filter_map(|idx_id| wctx.ctx.layout.items.get(idx_id.as_u32() as usize))
        {
            let idx_orig = idx_item
                .name
                .and_then(|s| wctx.ctx.interner.resolve_original(s).ok())
                .unwrap_or("INDEX");
            let slot_id = *next_slot_id;
            *next_slot_id = next_slot_id.saturating_add(1);
            out.push(DumpVarHookSpec {
                section_code: sec_code,
                level_flags,
                slot_and_offset: i64::from(slot_id),
                is_dynamic_base: false,
                display_name: format!("{fd_name}\t{idx_orig}\t"),
                place: HirPlace {
                    item: idx_item.id,
                    static_offset: ByteOffset::ZERO,
                    subscripts: Vec::new(),
                    refmod: None,
                    effective_ty: HirType::Index,
                    check_mask: ExceptionCheckMask::NONE,
                    span: idx_item.span,
                },
            });
        }
    }
    for ch in item
        .children
        .iter()
        .filter_map(|cid| wctx.ctx.layout.items.get(cid.as_u32() as usize))
    {
        collect_root_indexed_by_dump_vars(ch, wctx, next_slot_id, out);
    }
}

/// Recursively expands `item` (and its `OCCURS` dimensions + non-`REDEFINES` children) into `out`.
///
/// # Arguments
///
/// * `item` - Current [`HirDataItem`].
/// * `inherited_subs` - Active 1-based ancestor subscripts.
/// * `inherited_off` - Accumulated byte offset from ancestor `OCCURS` strides.
/// * `wctx` - Shared [`DumpTreeWalkCtx`].
/// * `next_slot_id` - Monotonic 1-based slot identifier counter.
/// * `out` - Output [`DumpVarHookSpec`] accumulator.
fn collect_dump_item_recursive(
    item: &HirDataItem,
    inherited_subs: &[u32],
    inherited_off: u32,
    wctx: &DumpTreeWalkCtx<'_, '_>,
    next_slot_id: &mut u32,
    out: &mut Vec<DumpVarHookSpec>,
) {
    use coblang_diag::DumpDivisionScope as Scope;
    if item.redefines.is_some() {
        return;
    }
    let orig_name = if let Some(sym) = item.name {
        let orig = wctx.ctx.interner.resolve_original(sym).unwrap_or("");
        if orig.is_empty() | orig.starts_with("__") | orig.eq_ignore_ascii_case("DEBUG-ITEM") {
            return;
        }
        orig
    } else {
        "FILLER"
    };
    let (sec_code, scope, fd_name, is_dyn) = match item.section {
        HirStorageSection::FileSection(fc_id) => (
            0_i64,
            Scope::File,
            wctx.fd_names.get(&fc_id).map_or("FILE", String::as_str),
            false,
        ),
        HirStorageSection::WorkingStorage
        | HirStorageSection::ExternalWorkingStorage { .. }
        | HirStorageSection::InheritedGlobal { .. } => (1_i64, Scope::WorkingStorage, "", false),
        HirStorageSection::BasedStorage => (1_i64, Scope::WorkingStorage, "", true),
        HirStorageSection::LocalStorage => (2_i64, Scope::LocalStorage, "", false),
        HirStorageSection::Linkage => (3_i64, Scope::Linkage, "", true),
        _ => return,
    };
    if !wctx.ctx.dialect.dump_divisions_mask.contains(scope) {
        return;
    }
    let level_u8 = item.level.as_u8();
    let val_spec = hir_type_to_dump_spec(&item.ty, wctx.ctx.dialect.target_arch.endianness());
    let level_flags = val_spec.to_packed_bits(level_u8);
    let own_dims = item.dimensions.get(inherited_subs.len()..).unwrap_or(&[]);
    expand_own_dump_dims(
        DumpItemAttr {
            item,
            orig_name,
            fd_name,
            sec_code,
            level_flags,
            is_dyn,
        },
        own_dims,
        inherited_subs,
        inherited_off,
        wctx,
        next_slot_id,
        out,
    );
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

/// Expands `own_dims` for `attr.item`, emitting a [`DumpVarHookSpec`] and recursing into `item.children` for each occurrence.
///
/// # Arguments
///
/// * `attr` - Invariant [`DumpItemAttr`] metadata for the current item.
/// * `own_dims` - Remaining own `OCCURS` dimensions on `attr.item`.
/// * `cur_subs` - Active 1-based subscripts accumulated so far.
/// * `cur_off` - Accumulated byte offset from `OCCURS` strides.
/// * `wctx` - Shared [`DumpTreeWalkCtx`].
/// * `next_slot_id` - Monotonic 1-based slot identifier counter.
/// * `out` - Output [`DumpVarHookSpec`] accumulator.
fn expand_own_dump_dims(
    attr: DumpItemAttr<'_>,
    own_dims: &[HirOccursDim],
    cur_subs: &[u32],
    cur_off: u32,
    wctx: &DumpTreeWalkCtx<'_, '_>,
    next_slot_id: &mut u32,
    out: &mut Vec<DumpVarHookSpec>,
) {
    if let Some((dim, rest_dims)) = own_dims.split_first() {
        let bound = dim.max.min(256);
        let mut sub_buf = cur_subs.to_vec();
        for occ in 0..bound {
            sub_buf.push(occ + 1);
            let next_off = cur_off.saturating_add(occ.saturating_mul(dim.element_byte_stride));
            expand_own_dump_dims(attr, rest_dims, &sub_buf, next_off, wctx, next_slot_id, out);
            let _ignored = sub_buf.pop();
        }
        return;
    }
    let DumpItemAttr {
        item,
        orig_name,
        fd_name,
        sec_code,
        level_flags,
        is_dyn,
    } = attr;
    let slot_id = *next_slot_id;
    *next_slot_id = next_slot_id.saturating_add(1);
    let slot_and_offset = (i64::from(cur_off) << 32) | i64::from(slot_id);
    let mut subs_csv = String::new();
    for (i, &s) in cur_subs.iter().enumerate() {
        if i > 0 {
            subs_csv.push(',');
        }
        subs_csv.push_str(&s.to_string());
    }
    out.push(DumpVarHookSpec {
        section_code: sec_code,
        level_flags,
        slot_and_offset,
        is_dynamic_base: is_dyn,
        display_name: format!("{fd_name}\t{orig_name}\t{subs_csv}"),
        place: HirPlace {
            item: item.id,
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: item.ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span: item.span,
        },
    });
    for child in item
        .children
        .iter()
        .filter_map(|cid| wctx.ctx.layout.items.get(cid.as_u32() as usize))
    {
        collect_dump_item_recursive(child, cur_subs, cur_off, wctx, next_slot_id, out);
    }
}

/// Allocates 8-byte `-fmemory-check` canary `HirDataItem`s after top-level Working-Storage items.
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `span` - Synthetic unit header [`SourceSpan`].
/// * `out` - Output [`MemGuardHookSpec`] vector.
fn allocate_unit_mem_guards(
    ctx: &mut UnitLowerCtx<'_>,
    span: SourceSpan,
    out: &mut Vec<MemGuardHookSpec>,
) {
    let mut roots_to_guard = Vec::new();
    for item in &ctx.layout.items {
        if item.parent.is_none()
            && (item.section == HirStorageSection::WorkingStorage)
            && matches!(
                item.level,
                LevelNumber::Hierarchy(1) | LevelNumber::Independent77
            )
            && let Some(sym) = item.name
        {
            let orig = ctx.interner.resolve_original(sym).unwrap_or("");
            if !orig.is_empty() & !orig.starts_with("__") & !orig.eq_ignore_ascii_case("DEBUG-ITEM")
            {
                roots_to_guard.push((item.id, orig.to_owned(), item.total_byte_size.max(1)));
            }
        }
    }
    let guard_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let pointer_only =
        ctx.dialect.memory_check_policy == coblang_diag::MemoryCheckPolicy::PointerOnly;
    for (root_id, root_name, cur_sz) in roots_to_guard {
        let cid_u32 = u32::try_from(ctx.layout.items.len()).unwrap_or(0);
        let canary_id = DataItemId::new(cid_u32);
        let _ignored = ctx
            .layout
            .items
            .get_mut(root_id.as_u32() as usize)
            .map(|root_mut| {
                root_mut.total_byte_size = cur_sz.saturating_add(8);
                root_mut.children.push(canary_id);
            });
        ctx.layout.items.push(HirDataItem {
            id: canary_id,
            scope: ctx.scope,
            name: None,
            level: LevelNumber::Hierarchy(49),
            parent: Some(root_id),
            children: Vec::new(),
            section: HirStorageSection::WorkingStorage,
            ty: guard_ty.clone(),
            byte_offset: ByteOffset::new(cur_sz),
            total_byte_size: 8,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span,
        });
        out.push(MemGuardHookSpec {
            after_item_name: if pointer_only {
                String::from("*")
            } else {
                root_name
            },
            canary_place: HirPlace {
                item: canary_id,
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: guard_ty.clone(),
                check_mask: ExceptionCheckMask::NONE,
                span,
            },
        });
    }
}

/// Checks whether `stmts` contains at least one AST `CALL` statement.
///
/// # Arguments
///
/// * `stmts` - AST statement slice.
#[must_use]
fn ast_stmts_have_call(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|st| match st {
        Stmt::Call { .. } => true,
        Stmt::If {
            then_body,
            else_body,
            ..
        } => ast_stmts_have_call(then_body) || ast_stmts_have_call(else_body),
        Stmt::PerformInline { body, .. } => ast_stmts_have_call(body),
        Stmt::Evaluate {
            branches,
            when_other,
            ..
        } => {
            branches.iter().any(|w| ast_stmts_have_call(&w.body)) || ast_stmts_have_call(when_other)
        }
        _ => false,
    })
}

/// Appends a trailing 136-byte `*INIT` internal call-table canary after the last Working-Storage
/// `01`/`77` root when `-debug` is active alongside `LINKAGE`/`BASED` items and `CALL` (`run_misc/0211`).
///
/// # Arguments
///
/// * `ctx` - Active [`UnitLowerCtx`].
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `span` - Synthetic unit header [`SourceSpan`].
/// * `out` - Output [`MemGuardHookSpec`] vector.
fn allocate_unit_init_call_guard(
    ctx: &mut UnitLowerCtx<'_>,
    proc_div: &ProcedureDivision,
    span: SourceSpan,
    out: &mut Vec<MemGuardHookSpec>,
) {
    let has_ptr_section = ctx.layout.items.iter().any(|it| {
        matches!(
            it.section,
            HirStorageSection::Linkage | HirStorageSection::BasedStorage
        )
    });
    if !has_ptr_section {
        return;
    }
    let has_call = proc_div
        .initial_sentences
        .iter()
        .any(|s| ast_stmts_have_call(&s.statements))
        || proc_div.paragraphs.iter().any(|p| {
            p.sentences
                .iter()
                .any(|s| ast_stmts_have_call(&s.statements))
        })
        || proc_div.sections.iter().any(|sec| {
            sec.initial_sentences
                .iter()
                .any(|s| ast_stmts_have_call(&s.statements))
                || sec.paragraphs.iter().any(|p| {
                    p.sentences
                        .iter()
                        .any(|s| ast_stmts_have_call(&s.statements))
                })
        });
    if !has_call {
        return;
    }
    let last_ws_root = ctx
        .layout
        .items
        .iter()
        .rev()
        .find(|item| {
            item.parent.is_none()
                && item.section == HirStorageSection::WorkingStorage
                && matches!(
                    item.level,
                    LevelNumber::Hierarchy(1) | LevelNumber::Independent77
                )
                && item
                    .name
                    .and_then(|s| ctx.interner.resolve_original(s).ok())
                    .is_some_and(|orig| {
                        !orig.starts_with("__") && !orig.eq_ignore_ascii_case("DEBUG-ITEM")
                    })
        })
        .map(|item| (item.id, item.total_byte_size.max(1)));
    let Some((root_id, cur_sz)) = last_ws_root else {
        return;
    };
    let guard_ty = HirType::Alphanumeric {
        byte_len: 136,
        justified: JustifiedSpec::Left,
    };
    let cid_u32 = u32::try_from(ctx.layout.items.len()).unwrap_or(0);
    let canary_id = DataItemId::new(cid_u32);
    let _ignored = ctx
        .layout
        .items
        .get_mut(root_id.as_u32() as usize)
        .map(|root_mut| {
            root_mut.total_byte_size = cur_sz.saturating_add(136);
            root_mut.children.push(canary_id);
        });
    ctx.layout.items.push(HirDataItem {
        id: canary_id,
        scope: ctx.scope,
        name: None,
        level: LevelNumber::Hierarchy(49),
        parent: Some(root_id),
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: guard_ty.clone(),
        byte_offset: ByteOffset::new(cur_sz),
        total_byte_size: 136,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span,
    });
    out.push(MemGuardHookSpec {
        after_item_name: String::from("*INIT"),
        canary_place: HirPlace {
            item: canary_id,
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: guard_ty,
            check_mask: ExceptionCheckMask::NONE,
            span,
        },
    });
}

/// Injects `DUMP:{ENTER,VAR,LOC,LEAVE}` and `MEM:{INIT,CHECK}` hooks into `entry_stmts` and `procedures`.
///
/// # Arguments
///
/// * `entry_stmts` - Mutable top-level `PROCEDURE DIVISION` entry statements.
/// * `procedures` - Mutable unit [`HirParagraph`] list.
/// * `normal_proc_cnt` - Exclusive upper bound of non-declarative `ProcedureId`s.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
fn apply_dump_and_memcheck_instrumentation(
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
    let u_span = plan.unit_decl_span;
    let norm_len = (normal_proc_cnt as usize).min(procedures.len());
    let entry_span = entry_stmts
        .iter()
        .find(|s| is_user_entry_stmt(s))
        .map(stmt_primary_span)
        .or_else(|| procedures.first().filter(|_| norm_len > 0).map(|p| p.span))
        .unwrap_or(u_span);
    let mut prologue = Vec::new();
    let flag_ch = if plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::DUMP_ENABLED)
    {
        '1'
    } else {
        '0'
    };
    prologue.push(make_rt_hook_stmt(
        format!("DUMP:ENTER:{flag_ch}"),
        format!("{}\tJan 25 2002 12:00:00", plan.unit_orig_name),
        entry_span,
    ));
    for dv in &plan.dump_vars {
        prologue.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: dummy_decl,
            line_text: format!(
                "__M13_RT__:DUMP:VAR:{}:{}:{}",
                dv.section_code, dv.level_flags, dv.slot_and_offset
            ),
            name_text: dv.display_name.clone(),
            subscripts: Vec::new(),
            contents: HirDebugContents::PlaceValue(dv.place.clone()),
            span: dv.place.span,
        })));
    }
    for mg in &plan.mem_guards {
        prologue.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
            section: dummy_decl,
            line_text: String::from("__M13_RT__:MEM:INIT"),
            name_text: mg.after_item_name.clone(),
            subscripts: Vec::new(),
            contents: HirDebugContents::PlaceValue(mg.canary_place.clone()),
            span: u_span,
        })));
    }

    let inst_entry = instrument_dump_mem_block(std::mem::take(entry_stmts), "", plan);
    prologue.extend(inst_entry);
    *entry_stmts = prologue;

    let mut cur_sec: Option<String> = None;
    for para in procedures.iter_mut().take(norm_len) {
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
            instrument_dump_mem_block(std::mem::take(&mut para.statements), &proc_lbl, plan);
    }

    let tail = match procedures
        .get_mut(norm_len.wrapping_sub(1))
        .filter(|_| norm_len > 0)
    {
        Some(p) => &mut p.statements,
        None => entry_stmts,
    };
    if !matches!(
        tail.last(),
        Some(HirStmt::Return { .. } | HirStmt::Jump { .. })
    ) {
        tail.push(make_rt_hook_stmt(
            String::from("DUMP:LOC"),
            String::from("\x01FALLTHROUGH\t"),
            u_span,
        ));
    }
}

/// Appends `DUMP:VAR` refresh hooks for pointer-backed (`BasedStorage` / `Linkage`) items after pointer mutations.
///
/// # Arguments
///
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `span` - Mutating statement [`SourceSpan`].
/// * `out` - Output [`HirStmt`] accumulator.
fn append_dynamic_dump_var_refresh(
    plan: &UnitDebugInstrumentationPlan,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
) {
    let dummy_decl = HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    };
    for dv in &plan.dump_vars {
        if dv.is_dynamic_base {
            out.push(HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
                section: dummy_decl,
                line_text: format!(
                    "__M13_RT__:DUMP:VAR:{}:{}:{}",
                    dv.section_code, dv.level_flags, dv.slot_and_offset
                ),
                name_text: dv.display_name.clone(),
                subscripts: Vec::new(),
                contents: HirDebugContents::PlaceValue(dv.place.clone()),
                span,
            })));
        }
    }
}

/// Recursively instruments a statement block with `DUMP:LOC`, `DUMP:LEAVE`, and `MEM:CHECK` hooks.
///
/// # Arguments
///
/// * `stmts` - Input [`HirStmt`] block.
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
fn instrument_dump_mem_block(
    stmts: Vec<HirStmt>,
    proc_lbl: &str,
    plan: &UnitDebugInstrumentationPlan,
) -> Vec<HirStmt> {
    let has_init_call_guard = plan.mem_guards.iter().any(|g| g.after_item_name == "*INIT");
    let want_mem = !plan.mem_guards.is_empty() && !has_init_call_guard;
    let mut out = Vec::with_capacity(stmts.len() * 2);
    for stmt in stmts {
        match stmt {
            HirStmt::DisplayGuarded {
                operands,
                device,
                advancing,
                on_exception,
                not_on_exception,
                span,
            } => {
                out.push(make_rt_hook_stmt(
                    String::from("DUMP:LOC"),
                    format!("{proc_lbl}\tDISPLAY"),
                    span,
                ));
                out.push(HirStmt::DisplayGuarded {
                    operands,
                    device,
                    advancing,
                    on_exception: instrument_dump_mem_block(on_exception, proc_lbl, plan),
                    not_on_exception: instrument_dump_mem_block(not_on_exception, proc_lbl, plan),
                    span,
                });
            }
            HirStmt::Sentence { body, span } => {
                out.push(HirStmt::Sentence {
                    body: instrument_dump_mem_block(body, proc_lbl, plan),
                    span,
                });
            }
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => {
                out.push(make_rt_hook_stmt(
                    String::from("DUMP:LOC"),
                    format!("{proc_lbl}\tIF"),
                    span,
                ));
                out.push(HirStmt::If {
                    cond,
                    then_body: instrument_dump_mem_block(then_body, proc_lbl, plan),
                    else_body: instrument_dump_mem_block(else_body, proc_lbl, plan),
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
                    body: instrument_dump_mem_block(body, proc_lbl, plan),
                    cycle_step: instrument_dump_mem_block(cycle_step, proc_lbl, plan),
                    span,
                });
            }
            HirStmt::PerformRange {
                start_proc,
                end_proc,
                span,
            } => {
                emit_perform_range_dump_mem(
                    start_proc, end_proc, span, proc_lbl, want_mem, &mut out,
                );
            }
            other => {
                emit_other_dump_mem_stmt(
                    other,
                    proc_lbl,
                    (has_init_call_guard, want_mem),
                    plan,
                    &mut out,
                );
            }
        }
    }
    out
}

/// Wraps an out-of-line [`HirStmt::PerformRange`] with `DUMP:LOC` stack push/pop and optional `MEM:CHECK` hooks.
///
/// # Arguments
///
/// * `start_proc` - First performed [`ProcedureId`].
/// * `end_proc` - Last performed [`ProcedureId`].
/// * `span` - Statement [`SourceSpan`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `want_mem` - Whether post-statement `MEM:CHECK` hooks are active.
/// * `out` - Output [`HirStmt`] accumulator.
fn emit_perform_range_dump_mem(
    start_proc: ProcedureId,
    end_proc: ProcedureId,
    span: SourceSpan,
    proc_lbl: &str,
    want_mem: bool,
    out: &mut Vec<HirStmt>,
) {
    out.push(make_rt_hook_stmt(
        String::from("DUMP:LOC"),
        format!("{proc_lbl}\tPERFORM"),
        span,
    ));
    out.push(make_rt_hook_stmt(
        String::from("DUMP:LOC"),
        String::from("\x01PUSH\t"),
        span,
    ));
    out.push(HirStmt::PerformRange {
        start_proc,
        end_proc,
        span,
    });
    out.push(make_rt_hook_stmt(
        String::from("DUMP:LOC"),
        String::from("\x01POP\t"),
        span,
    ));
    if want_mem {
        out.push(make_rt_hook_stmt(
            String::from("MEM:CHECK"),
            String::new(),
            span,
        ));
    }
}

/// Emits `DUMP:LOC`, `*INIT` call guard, `FD_OPEN`/`FD_CLOSE`, dynamic dump refresh, and `MEM:CHECK` hooks around a leaf [`HirStmt`].
///
/// # Arguments
///
/// * `other` - Leaf [`HirStmt`].
/// * `proc_lbl` - Enclosing paragraph/section label.
/// * `guard_flags` - `(has_init_call_guard, want_mem)` memory-check flags.
/// * `plan` - Unit [`UnitDebugInstrumentationPlan`].
/// * `out` - Output [`HirStmt`] accumulator.
fn emit_other_dump_mem_stmt(
    other: HirStmt,
    proc_lbl: &str,
    guard_flags: (bool, bool),
    plan: &UnitDebugInstrumentationPlan,
    out: &mut Vec<HirStmt>,
) {
    let (has_init_call_guard, want_mem) = guard_flags;
    if let HirStmt::Return { mode, code, span } = other {
        if want_mem {
            out.push(make_rt_hook_stmt(
                String::from("MEM:CHECK"),
                String::new(),
                span,
            ));
        }
        out.push(make_rt_hook_stmt(
            String::from("DUMP:LEAVE"),
            String::new(),
            span,
        ));
        out.push(HirStmt::Return { mode, code, span });
        return;
    }
    let sp = stmt_primary_span(&other);
    let dump_enabled = plan
        .feature_flags
        .contains(UnitDebugFeatureFlags::DUMP_ENABLED);
    let is_ptr_mut = dump_enabled
        && matches!(
            other,
            HirStmt::Allocate(_) | HirStmt::Free { .. } | HirStmt::SetPointer(_)
        );
    let fd_events: Vec<(&'static str, FileConnectorId)> = if dump_enabled {
        match &other {
            HirStmt::FileOpen(s) => s.entries.iter().map(|e| ("FD_OPEN", e.file)).collect(),
            HirStmt::FileClose(s) => s.entries.iter().map(|e| ("FD_CLOSE", e.file)).collect(),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    if !matches!(
        other,
        HirStmt::DebugTrace(_) | HirStmt::CheckException(_) | HirStmt::SetTurn(_)
    ) {
        let verb = trace_verb_label(&other).unwrap_or("STATEMENT");
        out.push(make_rt_hook_stmt(
            String::from("DUMP:LOC"),
            format!("{proc_lbl}\t{verb}"),
            sp,
        ));
    }
    if has_init_call_guard && matches!(other, HirStmt::Call(_)) {
        out.push(make_rt_hook_stmt(
            String::from("MEM:CHECK"),
            String::new(),
            sp,
        ));
    }
    out.push(other);
    for (ev_tag, fc_id) in fd_events {
        let fd_nm = plan
            .dump_file_names
            .get(&fc_id)
            .map_or("FILE", String::as_str);
        out.push(make_rt_hook_stmt(
            String::from("DUMP:LOC"),
            format!("\x01{ev_tag}\t{fd_nm}"),
            sp,
        ));
    }
    if is_ptr_mut {
        append_dynamic_dump_var_refresh(plan, sp, out);
    }
    if want_mem {
        out.push(make_rt_hook_stmt(
            String::from("MEM:CHECK"),
            String::new(),
            sp,
        ));
    }
}
