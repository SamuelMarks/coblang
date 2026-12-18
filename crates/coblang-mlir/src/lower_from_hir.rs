//! HIR-to-`cobol` MLIR 20 dialect lowering pass.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    CoblangError, DataItemId, DigitCount, FeatureTag, LevelNumber, PointerByteWidth, ProgramUnitId,
    Result, ScaleFactor, SourceSpan,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{
    BinaryEndianness, DataCategory, DynamicOdoPresence, ExceptionCheckMask, HirAdvancing, HirBinOp,
    HirCondition, HirConstValue, HirDataItem, HirDisplayDevice, HirDivideRemainderSpec, HirExpr,
    HirFigurative, HirFlowExitKind, HirInitFiller, HirInitValueMode, HirInitialState, HirLoopKind,
    HirLoopTest, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirOccursDim, HirOdoSlideMode,
    HirPerformStyle, HirPlace, HirProgram, HirRecursivity, HirRelOp, HirReturnMode, HirRounding,
    HirSortTableSpec, HirStmt, HirStorageSection, HirTruthValue, HirType, ResolvedHirModule,
    Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_rt_core::{
    LineAdvancing, OutputDevice, TrimDirection,
    desc_codec::{encode_data_category, encode_field_spec},
    field_ops::{
        ClassTestKind, DecimalArithOp, NegZeroPolicy, RelCmpOp, RuntimeMoveSourceKind,
        rounding_to_abi_code,
    },
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::attribute::{IntegerAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{
    Block, Location, Module, Operation, OperationRef, Region, RegionLike, Type, Value,
};

use crate::cfg_perform::PERFORM_STACK_STORAGE_BYTES;
use crate::context::CobolMlirContext;
use crate::fast_decimal::{
    CachedFastDecimal, FastDecimalArithEmitSpec, FastDecimalBlockCache, FastDecimalExpr,
    FastDecimalLoadKind, FastDecimalLoweringPolicy, FastDecimalStoreKind, FastNumericEditedMoveReq,
    FastNumericWidth, HoistedLoopDecimalSlot, ZonedZeroSignPolicy, classify_fast_decimal_expr,
    collect_fast_decimal_expr_loads, collect_fast_decimal_plan_accesses,
    compute_non_aliased_fast_items, emit_fast_decimal_arith, emit_fast_decimal_cmp,
    emit_pack_signed_fast_decimal_value, eval_fast_decimal_expr, eval_fast_decimal_load_with_sign,
    try_classify_fast_decimal_arith, try_classify_fast_decimal_cmp,
};
use crate::ops::{
    BoundsCheckMode, CobolAlterOp, CobolFieldViewOp, CobolFlowExitOp, CobolGetReturnCodeOp,
    CobolGobackOp, CobolGotoOp, CobolInitOp, CobolLoopOp, CobolMoveOp, CobolPerformRangeOp,
    CobolProgramOp, CobolRefModOp, CobolRtDispatchOp, CobolSentenceOp, CobolSetReturnCodeOp,
    CobolStopRunOp, CobolStorageOp, CobolSubscriptOp, CobolTrimOp, CobolYieldOp,
    EntryConventionMode, FieldAttrDesc, GobackMode, InitPolicy, InitialStateMode, MoveEncodingKind,
    RecursivityMode, RtDispatchTarget, StorageKind, llvm_ptr_type,
};
use crate::opt_fastpath::{
    FastAlphaSource, FastIntArithPlan, FastIntBinOp, FastIntBoundRule, FastIntExpr, FastIntWidth,
    FastMovePlan, ModuloSemantics, select_fast_cmp_width, try_classify_fast_int_arith_for_target,
    try_classify_fast_int_cmp_for_target, try_classify_fast_int_move_for_target,
    try_classify_fast_move,
};
use crate::storage_init::{
    ProgramStoragePlan, RootBackingKind, RootInitStrategy, SubscriptedInitPlan,
    build_program_storage_plan_with_owners, build_serialized_init_plan,
    build_serialized_table_sort_plan, enumerate_subscripted_init_plans, format_hir_decimal_ascii,
    make_runtime_field_spec,
};
use crate::verifier::{VerifiedCobolMlirModule, verify_cobol_module};

/// Reserved C/POSIX/runtime symbol names that must never receive an unprefixed C alias.
const RESERVED_C_SYMBOLS: &[&str] = &[
    "main",
    "exit",
    "_exit",
    "abort",
    "stat",
    "open",
    "read",
    "write",
    "close",
    "free",
    "malloc",
    "calloc",
    "realloc",
    "printf",
    "puts",
    "system",
    "errno",
    "posix_errno",
    "posix_exit",
    "posix_open",
    "posix_read",
    "posix_write",
    "posix_close",
    "posix_stat",
    "time",
    "localtime",
];

/// Shared module-level lowering state across all flattened programs in a compilation group.
pub(crate) struct ModuleLowerState<'a, 'ctx> {
    /// Owning MLIR context.
    pub(crate) ctx: &'ctx CobolMlirContext,
    /// Target pointer, `INDEX`, and `OBJECT REFERENCE` byte width (`Bytes4` on `wasm32-*`, `Bytes8` on 64-bit).
    pub(crate) pointer_width: PointerByteWidth,
    /// Target memory byte order (`Little` on x86/ARM/RISC-V/WASM, `Big` on `s390x`/`powerpc64`).
    pub(crate) target_endianness: coblang_common::TargetEndianness,
    /// Source map for exact file/line/column locations.
    pub(crate) source_map: &'a SourceMap,
    /// Symbol interner.
    pub(crate) interner: &'a SymbolInterner,
    /// Target `cobol` MLIR module being populated.
    pub(crate) module: Module<'ctx>,
    /// Case-folded uppercase top-level program name -> canonical mangled symbol.
    pub(crate) in_module_programs: BTreeMap<String, String>,
    /// Pre-assigned unique `(canon_sym, raw_c_alias)` per `ProgramUnitId`.
    pub(crate) program_symbols: BTreeMap<ProgramUnitId, (String, String)>,
    /// Pre-assigned `(canon_sym, raw_c_alias)` for alternate `ENTRY` points `(unit_id, pid)`.
    pub(crate) alt_entry_symbols: BTreeMap<(ProgramUnitId, u32), (String, String)>,
    /// Deduplicated `StaticConst` byte blobs (`payload -> (sym_name, actual_byte_len)`).
    const_pool: BTreeMap<Vec<u8>, (String, u32)>,
    /// Monotonic counter for read-only literal/descriptor globals.
    const_counter: u32,
    /// Prepared OO COBOL class & method registration entries.
    pub(crate) oo_regs: Vec<crate::lower_m20::PreparedOoClassReg>,
    /// Monotonic counter for writable M20 scratch globals.
    m20_scratch_counter: u32,
    /// Per-unit Milestone M13 exception & NIST `DB` debug metadata indexed by `ProgramUnitId`.
    pub(crate) m13_units: BTreeMap<ProgramUnitId, &'a coblang_hir::HirM13UnitSpec>,
    /// Set of `ProgramUnitId`s representing `FUNCTION-ID` User-Defined Functions.
    pub(crate) udf_unit_ids: BTreeSet<ProgramUnitId>,
    /// Formal parameter types + formatting profile for in-module `__UDF_<EXT>` units.
    pub(crate) udf_param_types:
        BTreeMap<String, (Vec<Option<HirType>>, coblang_hir::HirProgramFormatting)>,
    /// Last emitted sequential `-ftraceall` `(FileId, line, verb)` tuple inside the active basic block.
    pub(crate) last_emitted_stmt_trace: Option<(coblang_common::FileId, i32, String)>,
    /// Per-module Milestone M11 containment, `AS` alias, marker, and SSA post-lowering fixup state.
    pub(crate) m11_rules: RefCell<crate::lower_m11::ModuleM11UnitRules>,
    /// Active inline-vs-outlined lowering policy for wide `19..=37`-digit decimal operations.
    pub(crate) decimal_policy: FastDecimalLoweringPolicy,
    /// Set of synthesized module-private `@__cobol_dec_*` helper function symbols already emitted in `module`.
    pub(crate) outlined_decimal_helpers: BTreeSet<String>,
    /// Next monotonic counter for ISO-2023 `@__cobol_async_task_*` helper bodies.
    pub(crate) next_async_task_id: u32,
    /// Queued `(helper_sym, task_stmts, span)` bodies drained after unit paragraphs are emitted.
    pub(crate) pending_async_helpers: Vec<(String, Vec<HirStmt>, SourceSpan)>,
    /// First deferred [`CoblangError`] recorded by [`keep_ok`] / [`keep_unit`] during lowering.
    pub(crate) deferred_error: RefCell<Option<CoblangError>>,
}

/// Dominated entry-block SSA constant and `CobolFieldViewOp` deduplication pool.
#[derive(Default)]
struct EntryValuePool<'ctx, 'b> {
    /// Deduplicated `i8` constants (`val -> Value`).
    i8_consts: BTreeMap<u8, Value<'ctx, 'b>>,
    /// Deduplicated `i32` constants (`val -> Value`).
    i32_consts: BTreeMap<i32, Value<'ctx, 'b>>,
    /// Deduplicated `i64` constants (`val -> Value`).
    i64_consts: BTreeMap<i64, Value<'ctx, 'b>>,
    /// Deduplicated `(storage_sym, offset, byte_len) -> !llvm.ptr` field views.
    field_views: BTreeMap<(String, u32, u32), Value<'ctx, 'b>>,
}

/// Execution context of a lowered `cobol.program` body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyExecContext {
    /// Top-level program entry (`GobackMode::ExitProgram`).
    ProgramEntry,
    /// Pre-paragraph `__cobol_proc_<sym>_entry` helper (`GobackMode::ParaFallthrough`, non-`ALTER`able).
    EntryHelper,
    /// Named paragraph/section `__cobol_proc_<sym>_<pid>` helper (`GobackMode::ParaFallthrough`).
    Paragraph {
        /// Paragraph `ProcedureId`.
        pid: u32,
        /// Inclusive last paragraph ID of the enclosing `SECTION` (or `pid` when unsectioned).
        section_end: u32,
    },
}

/// Kind of top-level or nested compilation unit lowered by [`ProgramLowerCtx`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoweringUnitKind {
    /// `PROGRAM-ID` program unit.
    Program,
    /// `FUNCTION-ID` User-Defined Function unit.
    UserDefinedFunction,
}

/// Per-program lowering context shared across the entry body and paragraph helper bodies.
pub(crate) struct ProgramLowerCtx<'p, 'ctx, 'b> {
    /// Source HIR program.
    pub(crate) prog: &'p HirProgram,
    /// Target pointer, `INDEX`, and `OBJECT REFERENCE` byte width.
    pub(crate) pointer_width: PointerByteWidth,
    /// Target memory byte order (`Little` vs `Big`).
    pub(crate) target_endianness: coblang_common::TargetEndianness,
    /// Owning `RETURN-CODE` storage symbol (`__coblang_rc_<root_idx>`).
    rc_slot_sym: String,
    /// Shared 8-byte native `i64` subscript scratch slot (`__coblang_idx_scratch`).
    pub(crate) idx_scratch_sym: String,
    /// `DataItemId` of this scope's synthesized `RETURN-CODE` special register.
    return_code_item_id: Option<DataItemId>,
    /// Solved Working-Storage / Local-Storage plan.
    pub(crate) storage: &'p ProgramStoragePlan,
    /// Per-unit ISO-2014 dynamic-table and `RAISING` lowering metadata.
    pub(crate) cobol2014: &'p crate::lower_cobol2014::UnitCobol2014Plan,
    /// Direct contained child uppercase program name -> assigned canonical symbol.
    pub(crate) local_children: &'p BTreeMap<String, String>,
    /// Canonical mangled symbol of the enclosing `HirProgram`.
    pub(crate) canon_sym: String,
    /// Execution context of the active `cobol.program` body.
    pub(crate) body_ctx: BodyExecContext,
    /// Whether this unit is a `PROGRAM-ID` program or a `FUNCTION-ID` User-Defined Function.
    pub(crate) unit_kind: LoweringUnitKind,
    /// `true` when the unit contains `>>TURN` directives or `EC-*` declaratives.
    pub(crate) has_ec_tracking: bool,
    /// `true` when the unit declares at least one `USE AFTER EXCEPTION` `EC-*` declarative.
    pub(crate) has_ec_declaratives: bool,
    /// Enclosing paragraph/section label for ISO `EXCEPTION-LOCATION` formatting.
    pub(crate) active_proc_label: Option<String>,
    /// Map of `ALTER`able paragraph IDs -> initial target ID (`-1` when bare `GO TO.`).
    alterable_procs: &'p BTreeMap<u32, i32>,
    /// Function entry block dominating all nested `scf.if` regions.
    pub(crate) entry_block: &'b Block<'ctx>,
    /// Anchor operation at index 0 of `entry_block` for inserting hoisted constants/views.
    seed_anchor: OperationRef<'ctx, 'b>,
    /// Dominated `i32` zero constant in the active function's entry block.
    pub(crate) fallback_val: Value<'ctx, 'b>,
    /// Deduplicated entry-block SSA constants and field views.
    entry_pool: RefCell<EntryValuePool<'ctx, 'b>>,
    /// Enclosing `IF` statement [`SourceSpan`] overriding multi-line condition place spans.
    cond_stmt_span: std::cell::Cell<Option<SourceSpan>>,
    /// Standalone `01`/`77` non-aliased static scalar items eligible for basic-block SSA register forwarding.
    pub(crate) non_aliased_fast_items: BTreeSet<DataItemId>,
    /// Active entry-block `alloca` slots hoisting scalar `COMP-3` / `ZonedDecimal` items across a pure `PERFORM` loop.
    pub(crate) hoisted_loop_decimals:
        RefCell<BTreeMap<DataItemId, HoistedLoopDecimalSlot<'ctx, 'b>>>,
}

impl<'p, 'ctx> ProgramLowerCtx<'p, 'ctx, '_> {
    /// Returns `true` when lowering a `FUNCTION-ID` User-Defined Function body.
    #[must_use]
    pub(crate) const fn is_udf_unit(&self) -> bool {
        matches!(self.unit_kind, LoweringUnitKind::UserDefinedFunction)
    }
    /// Clones a standalone [`ProgramLowerCtx`] bound to `helper_entry_block` for synthesizing an outlined helper `func.func`.
    ///
    /// # Arguments
    ///
    /// * `helper_entry_block` - Entry block of the synthesized helper function.
    /// * `seed_anchor` - Anchor `arith.constant 0 : i32` operation at index 0 of `helper_entry_block`.
    /// * `fallback_val` - Dominated `0 : i32` SSA value produced by `seed_anchor`.
    pub(crate) fn for_outlined_helper<'h>(
        &self,
        helper_entry_block: &'h Block<'ctx>,
        seed_anchor: OperationRef<'ctx, 'h>,
        fallback_val: Value<'ctx, 'h>,
    ) -> ProgramLowerCtx<'p, 'ctx, 'h> {
        let mut init_pool = EntryValuePool::default();
        init_pool.i32_consts.insert(0, fallback_val);
        ProgramLowerCtx {
            prog: self.prog,
            pointer_width: self.pointer_width,
            target_endianness: self.target_endianness,
            rc_slot_sym: self.rc_slot_sym.clone(),
            idx_scratch_sym: self.idx_scratch_sym.clone(),
            return_code_item_id: self.return_code_item_id,
            storage: self.storage,
            cobol2014: self.cobol2014,
            local_children: self.local_children,
            canon_sym: self.canon_sym.clone(),
            body_ctx: self.body_ctx,
            unit_kind: LoweringUnitKind::Program,
            has_ec_tracking: false,
            has_ec_declaratives: false,
            active_proc_label: None,
            alterable_procs: self.alterable_procs,
            entry_block: helper_entry_block,
            seed_anchor,
            fallback_val,
            entry_pool: RefCell::new(init_pool),
            cond_stmt_span: std::cell::Cell::new(None),
            non_aliased_fast_items: BTreeSet::new(),
            hoisted_loop_decimals: RefCell::new(BTreeMap::new()),
        }
    }
}

/// Lowered SSA view `(ptr, byte_len, spec, root_id)` for an addressable [`HirPlace`].
pub(crate) struct LoweredPlaceView<'ctx, 'b> {
    /// `!llvm.ptr` pointing to the first byte of the resolved element/slice.
    pub(crate) ptr: Value<'ctx, 'b>,
    /// `i64` byte length of the resolved element/slice.
    pub(crate) len_i64: Value<'ctx, 'b>,
    /// Effective runtime field descriptor.
    pub(crate) spec: coblang_rt_core::desc_codec::RuntimeFieldSpec,
    /// Root `01`/`77` storage ID (`None` for `RETURN-CODE` special register).
    pub(crate) root_id: Option<DataItemId>,
}

/// Formats a [`SourceSpan`] as `file:line:col` for error diagnostics.
///
/// # Arguments
///
/// * `map` - Source map.
/// * `span` - Span to format.
fn format_span_loc(map: &SourceMap, span: SourceSpan) -> String {
    match map.resolve_span(span) {
        Ok(loc) => format!("{}:{}:{}", loc.file_path, loc.line.get(), loc.column.get()),
        Err(_) => format!(
            "file#{}:offset#{}",
            span.file_id.as_u32(),
            span.start.as_u32()
        ),
    }
}

/// Builds a [`CoblangError::UnimplementedFeature`] with resolved source location.
///
/// # Arguments
///
/// * `feature` - Taxonomy [`FeatureTag`] blocking lowering.
/// * `construct` - Human-readable construct description.
/// * `map` - Source map.
/// * `span` - Construct source span.
pub(crate) fn unimpl(
    feature: FeatureTag,
    construct: impl Into<String>,
    map: &SourceMap,
    span: SourceSpan,
) -> CoblangError {
    CoblangError::UnimplementedFeature {
        feature,
        construct: construct.into(),
        location: format_span_loc(map, span),
    }
}

/// Appends `op` to `block` and returns its first result (or `fallback` if zero results).
///
/// # Arguments
///
/// * `block` - Target MLIR block.
/// * `op` - Newly constructed operation.
/// * `fallback` - Dominated fallback SSA value.
pub(crate) fn append_val<'ctx, 'b>(
    block: &'b Block<'ctx>,
    op: Operation<'ctx>,
    fallback: Value<'ctx, 'b>,
) -> Value<'ctx, 'b> {
    block
        .append_operation(op)
        .result(0)
        .map_or(fallback, Into::into)
}

/// Appends a 2-result `op` to `block` and returns `(res0, res1)`.
///
/// # Arguments
///
/// * `block` - Target MLIR block.
/// * `op` - Two-result operation (`cobol.refmod` or `cobol.trim`).
/// * `fallback` - Dominated fallback SSA value.
pub(crate) fn append_val_pair<'ctx, 'b>(
    block: &'b Block<'ctx>,
    op: Operation<'ctx>,
    fallback: Value<'ctx, 'b>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let op_ref = block.append_operation(op);
    let r0 = op_ref.result(0).map_or(fallback, Into::into);
    let r1 = op_ref.result(1).map_or(fallback, Into::into);
    (r0, r1)
}

/// Lowers a validated [`ResolvedHirModule`] into a [`VerifiedCobolMlirModule`].
///
/// # Arguments
///
/// * `ctx` - Initialized [`CobolMlirContext`].
/// * `hir` - Semantic-checked [`ResolvedHirModule`].
/// * `source_map` - [`SourceMap`] for location attachment.
/// * `interner` - [`SymbolInterner`] for identifier decoding.
///
/// # Errors
///
/// Returns [`CoblangError::UnimplementedFeature`] for constructs scheduled for Milestones M8–M20,
/// [`CoblangError::HirLowering`] if the module has zero programs, or [`CoblangError::MlirVerification`]
/// if dialect verification fails.
pub fn lower_hir_to_cobol_mlir<'ctx>(
    ctx: &'ctx CobolMlirContext,
    hir: &ResolvedHirModule,
    source_map: &SourceMap,
    interner: &SymbolInterner,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    lower_hir_to_cobol_mlir_with_policy(
        ctx,
        hir,
        source_map,
        interner,
        FastDecimalLoweringPolicy::default(),
    )
}

/// Lowers a resolved HIR compilation group into a verified `cobol` MLIR module using an explicit [`FastDecimalLoweringPolicy`].
///
/// # Arguments
///
/// * `ctx` - Owning [`CobolMlirContext`].
/// * `hir` - Resolved HIR module produced by `coblang-sema`.
/// * `source_map` - Source file map for diagnostic and MLIR debug locations.
/// * `interner` - Symbol interner resolving identifiers and decimal literals.
/// * `decimal_policy` - Policy controlling inline vs. module-outlined wide decimal helpers.
///
/// # Errors
///
/// Returns [`CoblangError::UnimplementedFeature`] for unsupported constructs,
/// [`CoblangError::HirLowering`] if the module has zero programs, or [`CoblangError::MlirVerification`]
/// if dialect verification fails.
pub fn lower_hir_to_cobol_mlir_with_policy<'ctx>(
    ctx: &'ctx CobolMlirContext,
    hir: &ResolvedHirModule,
    source_map: &SourceMap,
    interner: &SymbolInterner,
    decimal_policy: FastDecimalLoweringPolicy,
) -> Result<VerifiedCobolMlirModule<'ctx>> {
    if hir.0.programs.is_empty() && hir.0.classes.is_empty() && hir.0.functions.is_empty() {
        return Err(CoblangError::HirLowering {
            construct: coblang_common::HirConstructKind::HirModule,
            location: String::from("<module>"),
            message: String::from("compilation group contains zero PROGRAM-ID units"),
        });
    }

    let mut flattened: Vec<(&HirProgram, String)> = Vec::new();
    let mut sym_tables = ProgramSymbolTables {
        in_module_programs: BTreeMap::new(),
        program_symbols: BTreeMap::new(),
        alt_entry_symbols: BTreeMap::new(),
        used_syms: BTreeSet::new(),
    };
    let mut emitted_rc_roots = Vec::new();
    let mut udf_unit_ids = BTreeSet::new();

    for (root_idx, root_prog) in hir.0.programs.iter().enumerate() {
        let rc_sym = format!("__coblang_rc_{root_idx}");
        emitted_rc_roots.push((rc_sym.clone(), root_prog.span));
        collect_program_tree(
            root_prog,
            &rc_sym,
            interner,
            &mut sym_tables,
            &mut flattened,
        );
    }
    for (cls_idx, cls) in hir.0.classes.iter().enumerate() {
        let rc_sym = format!("__coblang_rc_cls_{cls_idx}");
        emitted_rc_roots.push((rc_sym.clone(), cls.span));
        for (meth_idx, meth_prog) in cls.methods.iter().enumerate() {
            let logical = format!("__OO_M_{cls_idx}_{meth_idx}");
            let canon = mangle_program_symbol(&logical, SymbolMangleStyle::CobolCanonical);
            let _ignored = sym_tables.used_syms.insert(canon.clone());
            sym_tables.in_module_programs.insert(logical, canon.clone());
            sym_tables
                .program_symbols
                .insert(meth_prog.id, (canon, String::new()));
            flattened.push((meth_prog, rc_sym.clone()));
        }
    }
    let mut udf_param_types = BTreeMap::new();
    register_udf_units_m12(
        &hir.0.functions,
        interner,
        &mut sym_tables,
        &mut emitted_rc_roots,
        &mut udf_unit_ids,
        &mut udf_param_types,
        &mut flattened,
    );
    let oo_regs =
        crate::lower_m20::prepare_oo_class_registrations(&hir.0.classes, source_map, interner)?;
    let m13_units: BTreeMap<ProgramUnitId, &coblang_hir::HirM13UnitSpec> =
        hir.0.m13_units.iter().map(|u| (u.unit_id, u)).collect();

    let has_oo = !oo_regs.is_empty();
    let mut state = ModuleLowerState {
        ctx,
        pointer_width: hir.0.pointer_width,
        target_endianness: hir.0.target_endianness,
        source_map,
        interner,
        module: Module::new(ctx.unknown_location()),
        in_module_programs: sym_tables.in_module_programs,
        program_symbols: sym_tables.program_symbols,
        alt_entry_symbols: sym_tables.alt_entry_symbols,
        const_pool: BTreeMap::new(),
        const_counter: 0,
        oo_regs,
        m20_scratch_counter: 0,
        m13_units,
        udf_unit_ids,
        udf_param_types,
        last_emitted_stmt_trace: None,
        m11_rules: RefCell::new(crate::lower_m11::ModuleM11UnitRules::default()),
        decimal_policy,
        outlined_decimal_helpers: BTreeSet::new(),
        next_async_task_id: 0,
        pending_async_helpers: Vec::new(),
        deferred_error: RefCell::new(None),
    };
    emit_module_shared_globals(has_oo, emitted_rc_roots, &mut state)?;

    for (prog, rc_sym) in flattened {
        lower_single_program(prog, &rc_sym, &mut state)?;
    }

    verify_cobol_module(state.module)
}

/// Emits module-wide OO startup guard, index scratch, and `RETURN-CODE` storage ops.
///
/// # Arguments
///
/// * `has_oo` - Whether the compilation group defines any `CLASS-ID` units.
/// * `emitted_rc_roots` - Root `(rc_sym, span)` list requiring 4-byte `RETURN-CODE` slots.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if emitting any module-level `cobol.storage` op fails.
fn emit_module_shared_globals(
    has_oo: bool,
    emitted_rc_roots: Vec<(String, SourceSpan)>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    if has_oo {
        let tmp = std::mem::take(&mut state.oo_regs);
        let res = crate::lower_m20::emit_oo_guard_global(&tmp, state);
        state.oo_regs = tmp;
        keep_unit(res, state);
    }
    let idx_scratch_op = crate::ops::unwrap_built_op(
        CobolStorageOp {
            sym_name: "__coblang_idx_scratch",
            storage_kind: StorageKind::Working,
            byte_size: 8,
            alignment: 8,
            init_bytes: &[0; 8],
        }
        .build(state.ctx, state.ctx.unknown_location()),
        state.ctx.unknown_location(),
    );
    let _ignored = state.module.body().append_operation(idx_scratch_op);

    for (rc_sym, span) in emitted_rc_roots {
        let loc = state.loc(span)?;
        let rc_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &rc_sym,
                storage_kind: StorageKind::Working,
                byte_size: 4,
                alignment: 4,
                init_bytes: &[0, 0, 0, 0],
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = state.module.body().append_operation(rc_op);
    }
    finish_ok((), state)
}

/// Accumulated symbol deduplication and lookup tables while flattening a [`HirProgram`] tree.
struct ProgramSymbolTables {
    /// Case-folded uppercase program name -> canonical mangled symbol.
    in_module_programs: BTreeMap<String, String>,
    /// Per-`ProgramUnitId` `(canon_sym, raw_c_alias)` assignment.
    program_symbols: BTreeMap<ProgramUnitId, (String, String)>,
    /// Per-`(ProgramUnitId, pid)` `(canon_sym, raw_c_alias)` assignment for `ENTRY` statements.
    alt_entry_symbols: BTreeMap<(ProgramUnitId, u32), (String, String)>,
    /// Set of already-allocated linker symbols in this module.
    used_syms: BTreeSet<String>,
}

/// Extracts a leading [`coblang_hir::HirAltEntrySpec`] from `para` if `para` begins with `ENTRY`.
///
/// # Arguments
///
/// * `para` - Paragraph to inspect.
#[must_use]
fn find_para_alt_entry(para: &coblang_hir::HirParagraph) -> Option<&coblang_hir::HirAltEntrySpec> {
    for st in &para.statements {
        match st {
            HirStmt::AltEntry(spec) => return Some(spec.as_ref()),
            HirStmt::Sentence { body, .. } => {
                for inner in body {
                    if let HirStmt::AltEntry(spec) = inner {
                        return Some(spec.as_ref());
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Recursively collects `prog` and its nested subprograms with unique symbols and shared root `rc_slot_sym`.
///
/// # Arguments
///
/// * `prog` - Program node to visit.
/// * `rc_sym` - Root `RETURN-CODE` storage symbol inherited by contained programs.
/// * `interner` - Symbol interner.
/// * `tables` - Mutable [`ProgramSymbolTables`] tracking allocated symbols.
/// * `out` - Flattened `(program, rc_sym)` list.
fn collect_program_tree<'a>(
    prog: &'a HirProgram,
    rc_sym: &str,
    interner: &SymbolInterner,
    tables: &mut ProgramSymbolTables,
    out: &mut Vec<(&'a HirProgram, String)>,
) {
    let orig = interner.resolve_original(prog.name).unwrap_or("PROG");
    let base_canon = mangle_program_symbol(orig, SymbolMangleStyle::CobolCanonical);
    let canon = if tables.used_syms.insert(base_canon.clone()) {
        base_canon
    } else {
        let unique = format!("{base_canon}_u{}", prog.id.as_u32());
        let _ignored = tables.used_syms.insert(unique.clone());
        unique
    };
    let candidate_alias = compute_raw_c_alias(orig);
    let raw_alias =
        if !candidate_alias.is_empty() && tables.used_syms.insert(candidate_alias.clone()) {
            candidate_alias
        } else {
            String::new()
        };

    let prog_enc = canon
        .strip_prefix("__coblang_prog_")
        .unwrap_or(&canon)
        .to_owned();
    tables
        .in_module_programs
        .entry(orig.trim().to_ascii_uppercase())
        .or_insert_with(|| canon.clone());
    tables.program_symbols.insert(prog.id, (canon, raw_alias));

    for para in &prog.procedures {
        if let Some(alt) = find_para_alt_entry(para) {
            let alt_orig = interner.resolve_original(alt.entry_name).unwrap_or("ENTRY");
            let alt_prog_mangled =
                mangle_program_symbol(alt_orig, SymbolMangleStyle::CobolCanonical);
            let alt_enc = alt_prog_mangled
                .strip_prefix("__coblang_prog_")
                .unwrap_or(&alt_prog_mangled);
            let alt_base = format!("__coblang_alt_{prog_enc}__{alt_enc}");
            let alt_canon = if tables.used_syms.insert(alt_base.clone()) {
                alt_base
            } else {
                let unique = format!(
                    "__coblang_alt_{prog_enc}_e{}_{}__{alt_enc}",
                    prog.id.as_u32(),
                    para.id.as_u32()
                );
                let _ignored = tables.used_syms.insert(unique.clone());
                unique
            };
            let alt_cand = compute_raw_c_alias(alt_orig);
            let alt_raw = if !alt_cand.is_empty() && tables.used_syms.insert(alt_cand.clone()) {
                alt_cand
            } else {
                String::new()
            };
            tables
                .in_module_programs
                .entry(alt_orig.trim().to_ascii_uppercase())
                .or_insert_with(|| alt_canon.clone());
            tables
                .alt_entry_symbols
                .insert((prog.id, para.id.as_u32()), (alt_canon, alt_raw));
        }
    }
    out.push((prog, String::from(rc_sym)));
    for child in &prog.nested {
        collect_program_tree(child, rc_sym, interner, tables, out);
    }
}

impl<'ctx> ModuleLowerState<'_, 'ctx> {
    /// Resolves `span` to an MLIR [`Location`].
    ///
    /// # Arguments
    ///
    /// * `span` - Source span.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `span` cannot be resolved in `source_map`.
    pub(crate) fn loc(&self, span: SourceSpan) -> Result<Location<'ctx>> {
        self.ctx.span_to_location(self.source_map, span)
    }

    /// Resolves `span` to an MLIR [`Location`], falling back to `unknown_location` when unmapped.
    ///
    /// # Arguments
    ///
    /// * `span` - Source span.
    #[must_use]
    pub(crate) fn loc_or_unknown(&self, span: SourceSpan) -> Location<'ctx> {
        let fallback = self.ctx.unknown_location();
        self.ctx
            .span_to_location(self.source_map, span)
            .unwrap_or(fallback)
    }

    /// Deduplicates and emits a read-only `cobol.storage` constant byte buffer, returning `(sym_name, actual_byte_len)`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Payload bytes (`""` allocates a 1-byte placeholder with returned len `0`).
    /// * `loc` - MLIR source location.
    fn intern_const_bytes(&mut self, bytes: &[u8], loc: Location<'ctx>) -> (String, u32) {
        if let Some(existing) = self.const_pool.get(bytes) {
            return existing.clone();
        }
        let id = self.const_counter;
        self.const_counter = self.const_counter.saturating_add(1);
        let sym = format!("__coblang_const_{id}");
        let actual_len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let backing: &[u8] = if bytes.is_empty() { &[0] } else { bytes };
        let backing_len = u32::try_from(backing.len()).unwrap_or(1);
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::StaticConst,
                byte_size: backing_len,
                alignment: 1,
                init_bytes: backing,
            }
            .build(self.ctx, loc),
            loc,
        );
        let _ignored = self.module.body().append_operation(op);
        self.const_pool
            .insert(bytes.to_vec(), (sym.clone(), actual_len));
        (sym, actual_len)
    }

    /// Serializes and deduplicates `spec` into a `StaticConst` global, returning `(sym_name, byte_len)`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Runtime field specification.
    /// * `loc` - MLIR source location.
    fn intern_field_spec(
        &mut self,
        spec: &coblang_rt_core::desc_codec::RuntimeFieldSpec,
        loc: Location<'ctx>,
    ) -> (String, u32) {
        let encoded = encode_field_spec(spec);
        self.intern_const_bytes(&encoded, loc)
    }

    /// Allocates a writable `Working` global slot of `byte_size` bytes for M20 inline returns/scratch.
    ///
    /// # Arguments
    ///
    /// * `byte_size` - Requested byte capacity for the scratch global.
    /// * `loc` - MLIR source location for the `cobol.storage` op.
    pub(crate) fn alloc_m20_scratch_global(
        &mut self,
        byte_size: u32,
        loc: Location<'ctx>,
    ) -> String {
        let id = self.m20_scratch_counter;
        self.m20_scratch_counter = self.m20_scratch_counter.saturating_add(1);
        let sym = format!("__coblang_m20_scratch_{id}");
        let sz = byte_size.max(8);
        let zeros = vec![0_u8; usize::try_from(sz).unwrap_or(8)];
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &sym,
                storage_kind: StorageKind::Working,
                byte_size: sz,
                alignment: 8,
                init_bytes: &zeros,
            }
            .build(self.ctx, loc),
            loc,
        );
        let _ignored = self.module.body().append_operation(op);
        sym
    }
}

/// Unwraps `res` into `T`, recording the first error in `state.deferred_error` and returning `fallback`.
///
/// # Arguments
///
/// * `res` - Fallible lowering result.
/// * `fallback` - Dummy fallback value returned after deferring an error.
/// * `state` - Module lowering state recording the first [`CoblangError`].
pub(crate) fn keep_ok<T>(res: Result<T>, fallback: T, state: &ModuleLowerState<'_, '_>) -> T {
    match res {
        Ok(val) => val,
        Err(err) => {
            let _ignored: &mut CoblangError = state.deferred_error.borrow_mut().get_or_insert(err);
            fallback
        }
    }
}

/// Unwraps `res`, deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `res` - Fallible unit lowering result.
/// * `state` - Module lowering state recording the first [`CoblangError`].
pub(crate) fn keep_unit(res: Result<()>, state: &ModuleLowerState<'_, '_>) {
    keep_ok(res, (), state);
}

/// Returns `Ok(val)` unless `state.deferred_error` holds a deferred [`CoblangError`].
///
/// # Arguments
///
/// * `val` - Value produced by the lowering step.
/// * `state` - Module lowering state inspected for deferred errors.
///
/// # Errors
///
/// Returns the first deferred [`CoblangError`] recorded in `state.deferred_error`, if any.
pub(crate) fn finish_ok<T>(val: T, state: &ModuleLowerState<'_, '_>) -> Result<T> {
    state
        .deferred_error
        .borrow_mut()
        .take()
        .map_or(Ok(val), Err)
}

/// Builds a dummy [`LoweredPlaceView`] backed by `prog_ctx.fallback_val` for deferred-error paths.
///
/// # Arguments
///
/// * `prog_ctx` - Active program lowering context.
#[must_use]
pub(crate) const fn dummy_place_view<'ctx, 'b, 'e: 'b>(
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
) -> LoweredPlaceView<'ctx, 'b> {
    LoweredPlaceView {
        ptr: prog_ctx.fallback_val,
        len_i64: prog_ctx.fallback_val,
        spec: make_runtime_field_spec(HirType::Index, prog_ctx.prog.formatting),
        root_id: None,
    }
}

/// Resolves `span` to `(file_path, 1_based_line)`, defaulting to `("", 0)` when unmapped.
///
/// # Arguments
///
/// * `span` - Source span to resolve.
/// * `source_map` - Compilation source map.
#[must_use]
pub(crate) fn resolve_span_or_unknown(span: SourceSpan, source_map: &SourceMap) -> (String, u32) {
    source_map
        .resolve_span(span)
        .map_or_default(|r| (r.file_path, r.line.get()))
}

/// Computes a non-colliding raw C alias for `orig_name` (or `""` if reserved/invalid).
///
/// # Arguments
///
/// * `orig_name` - Original `PROGRAM-ID` spelling.
fn compute_raw_c_alias(orig_name: &str) -> String {
    let alias = mangle_program_symbol(orig_name, SymbolMangleStyle::RawC);
    if RESERVED_C_SYMBOLS
        .iter()
        .any(|&reserved| reserved.eq_ignore_ascii_case(&alias))
    {
        String::new()
    } else {
        alias
    }
}

/// Deferred `.bss` startup initialization payload kind.
enum DeferredBssAction {
    /// Execute a serialized `INITIALIZE TO VALUE` binary plan via `InitBegin` + `InitExec`.
    InitPlan(Vec<u8>),
    /// Fill the root buffer with a single uniform byte via `CobolInitOp` (`llvm.intr.memset` / WASM `memory.fill`).
    UniformMemset(u8),
}

/// Deferred `.bss` startup initialization descriptor for `.bss`-backed Working-Storage roots.
struct DeferredBssRoot {
    /// Global storage symbol name.
    sym_name: String,
    /// Declared root byte size.
    byte_size: u32,
    /// Startup initialization action (`InitPlan` or `UniformMemset`).
    action: DeferredBssAction,
}

/// Emits `CobolStorageOp` globals for `storage` and returns `(optional_guard_sym, deferred_roots)`.
///
/// # Arguments
///
/// * `storage` - Solved program Working-Storage plan.
/// * `canon_sym` - Mangled program symbol name.
/// * `prog_loc` - Program MLIR location.
/// * `state` - Module-wide lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if emitting any `cobol.storage` global fails.
fn emit_program_storage_globals(
    storage: &ProgramStoragePlan,
    canon_sym: &str,
    prog_loc: Location<'_>,
    state: &ModuleLowerState<'_, '_>,
) -> Result<(Option<String>, Vec<DeferredBssRoot>)> {
    let mut deferred_roots: Vec<DeferredBssRoot> = Vec::new();
    for root in &storage.roots {
        if root.backing == RootBackingKind::InheritedGlobalBuffer {
            continue;
        }
        if root.backing == RootBackingKind::IndirectBasePointer {
            let op = crate::ops::unwrap_built_op(
                CobolStorageOp {
                    sym_name: &root.sym_name,
                    storage_kind: StorageKind::Working,
                    byte_size: 48,
                    alignment: 8,
                    init_bytes: &[0; 48],
                }
                .build(state.ctx, prog_loc),
                prog_loc,
            );
            let _ignored = state.module.body().append_operation(op);
            continue;
        }
        if root.backing == RootBackingKind::ExternalPointer {
            let op = crate::ops::unwrap_built_op(
                CobolStorageOp {
                    sym_name: &root.sym_name,
                    storage_kind: StorageKind::Working,
                    byte_size: 8,
                    alignment: 8,
                    init_bytes: &[0; 8],
                }
                .build(state.ctx, prog_loc),
                prog_loc,
            );
            let _ignored = state.module.body().append_operation(op);
            continue;
        }
        let init_slice: &[u8] = match &root.init {
            RootInitStrategy::StaticImage(bytes) => bytes.as_slice(),
            RootInitStrategy::UniformFillBss {
                byte_size,
                fill_byte,
            } => {
                if *fill_byte != 0 {
                    deferred_roots.push(DeferredBssRoot {
                        sym_name: root.sym_name.clone(),
                        byte_size: *byte_size,
                        action: DeferredBssAction::UniformMemset(*fill_byte),
                    });
                }
                &[0]
            }
            RootInitStrategy::DeferredBss {
                byte_size,
                plan_bytes,
            } => {
                deferred_roots.push(DeferredBssRoot {
                    sym_name: root.sym_name.clone(),
                    byte_size: *byte_size,
                    action: DeferredBssAction::InitPlan(plan_bytes.clone()),
                });
                &[0]
            }
        };
        let op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &root.sym_name,
                storage_kind: StorageKind::Working,
                byte_size: root.byte_size.max(1),
                alignment: root.alignment,
                init_bytes: init_slice,
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(op);
    }

    let bss_guard_sym = if deferred_roots.is_empty() {
        None
    } else {
        let gsym = format!("__cobol_bss_guard_{canon_sym}");
        let g_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &gsym,
                storage_kind: StorageKind::Working,
                byte_size: 1,
                alignment: 1,
                init_bytes: &[0],
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(g_op);
        Some(gsym)
    };
    finish_ok((bss_guard_sym, deferred_roots), state)
}

/// Lowers one `HirProgram` (storage globals, main entry body, and paragraph helper ops).
///
/// # Arguments
///
/// * `prog` - Resolved HIR program.
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `state` - Module-wide lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if storage planning, global emission, or body lowering fails.
fn lower_single_program(
    prog: &HirProgram,
    rc_slot_sym: &str,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let (canon_sym, raw_alias) = state
        .program_symbols
        .get(&prog.id)
        .cloned()
        .unwrap_or_default();

    let storage = build_program_storage_plan_with_owners(
        prog,
        &canon_sym,
        &state.program_symbols,
        state.source_map,
        state.interner,
    )?;
    let prog_loc = state.loc(prog.span)?;
    let (bss_guard_sym, deferred_roots) = keep_ok(
        emit_program_storage_globals(&storage, &canon_sym, prog_loc, state),
        (None, Vec::new()),
        state,
    );

    let return_code_item_id = prog.data_items.iter().find_map(|item| {
        if item.section == HirStorageSection::SpecialRegister
            && item
                .name
                .and_then(|s| state.interner.resolve_canonical(s).ok())
                == Some("RETURN-CODE")
        {
            Some(item.id)
        } else {
            None
        }
    });

    let mut local_children = BTreeMap::new();
    for child in &prog.nested {
        let child_orig = state
            .interner
            .resolve_original(child.name)
            .unwrap_or("PROG");
        let (c_sym, _) = state
            .program_symbols
            .get(&child.id)
            .cloned()
            .unwrap_or_default();
        local_children.insert(child_orig.trim().to_ascii_uppercase(), c_sym);
    }

    let alterable_procs = collect_alterable_procs(prog);
    keep_unit(
        emit_perform_and_alter_globals(prog, &canon_sym, &alterable_procs, prog_loc, state),
        state,
    );
    let cobol2014_plan = crate::lower_cobol2014::UnitCobol2014Plan::from_program(prog);
    keep_unit(
        crate::lower_cobol2014::emit_unit_dyntbl_globals(
            &cobol2014_plan,
            &canon_sym,
            prog_loc,
            state,
        ),
        state,
    );

    let body_env = ProgramBodySharedEnv {
        prog,
        canon_sym: &canon_sym,
        return_code_item_id,
        storage: &storage,
        cobol2014: &cobol2014_plan,
        local_children: &local_children,
        alterable_procs: &alterable_procs,
    };

    emit_program_entry_and_paragraphs(
        (&canon_sym, &raw_alias, rc_slot_sym),
        bss_guard_sym
            .as_deref()
            .map(|g| (g, deferred_roots.as_slice())),
        &body_env,
        state,
    )
}

/// Emits the main program entry `CobolProgramOp`, optional `__cobol_proc_<sym>_entry`, and all paragraph helpers.
///
/// # Arguments
///
/// * `syms` - `(canon_sym, raw_alias, rc_slot_sym)` tuple.
/// * `bss_startup` - Optional `(guard_sym, deferred_roots)` for `.bss` tables `> 64 KiB`.
/// * `body_env` - Shared [`ProgramBodySharedEnv`].
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if entry, alternate entry, or paragraph lowering fails.
fn emit_program_entry_and_paragraphs(
    syms: (&str, &str, &str),
    bss_startup: Option<(&str, &[DeferredBssRoot])>,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let (canon_sym, raw_alias, rc_slot_sym) = syms;
    let prog = body_env.prog;

    let normal_proc_limit = prog.fallthrough_limit_pid.map_or_else(
        || u32::try_from(prog.procedures.len()).unwrap_or(u32::MAX),
        coblang_common::ProcedureId::as_u32,
    );

    if normal_proc_limit == 0 {
        emit_program_or_para_body(
            &ProgramBodySpec {
                syms: (canon_sym, raw_alias, rc_slot_sym),
                stmts: &prog.entry_statements,
                trailing_range: None,
                body_ctx: BodyExecContext::ProgramEntry,
                bss_startup,
                span: prog.span,
            },
            body_env,
            state,
        )?;
    } else if prog.entry_statements.is_empty() {
        let end_bound = if prog.fallthrough_limit_pid.is_some() {
            normal_proc_limit - 1
        } else {
            u32::MAX
        };
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (canon_sym, raw_alias, rc_slot_sym),
                    stmts: &[],
                    trailing_range: Some((0, end_bound)),
                    body_ctx: BodyExecContext::ProgramEntry,
                    bss_startup,
                    span: prog.span,
                },
                body_env,
                state,
            ),
            state,
        );
    } else {
        let last_pid = normal_proc_limit - 1;
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (canon_sym, raw_alias, rc_slot_sym),
                    stmts: &[],
                    trailing_range: Some((u32::MAX, last_pid)),
                    body_ctx: BodyExecContext::ProgramEntry,
                    bss_startup,
                    span: prog.span,
                },
                body_env,
                state,
            ),
            state,
        );
        let entry_helper_sym = format!("__cobol_proc_{canon_sym}_entry");
        emit_program_or_para_body(
            &ProgramBodySpec {
                syms: (&entry_helper_sym, "", rc_slot_sym),
                stmts: &prog.entry_statements,
                trailing_range: None,
                body_ctx: BodyExecContext::EntryHelper,
                bss_startup: None,
                span: prog.span,
            },
            body_env,
            state,
        )?;
    }

    emit_all_paragraph_bodies(
        canon_sym,
        normal_proc_limit,
        rc_slot_sym,
        bss_startup,
        body_env,
        state,
    );
    emit_pending_async_helpers(rc_slot_sym, body_env, state)
}

/// Emits alternate `ENTRY` wrappers and `__cobol_proc_<sym>_<pid>` paragraph helpers for `body_env.prog`.
///
/// # Arguments
///
/// * `canon_sym` - Canonical owning program symbol.
/// * `normal_proc_limit` - First procedure ID excluded from normal fallthrough.
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `bss_startup` - Optional `(guard_sym, deferred_roots)` for `.bss` tables `> 64 KiB`.
/// * `body_env` - Shared [`ProgramBodySharedEnv`].
/// * `state` - Module lowering state.
fn emit_all_paragraph_bodies(
    canon_sym: &str,
    normal_proc_limit: u32,
    rc_slot_sym: &str,
    bss_startup: Option<(&str, &[DeferredBssRoot])>,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) {
    for para in &body_env.prog.procedures {
        keep_unit(
            emit_alt_entry_if_present(
                para,
                normal_proc_limit,
                rc_slot_sym,
                bss_startup,
                body_env,
                state,
            ),
            state,
        );
        let helper_sym = format!("__cobol_proc_{canon_sym}_{}", para.id.as_u32());
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (&helper_sym, "", rc_slot_sym),
                    stmts: &para.statements,
                    trailing_range: None,
                    body_ctx: BodyExecContext::Paragraph {
                        pid: para.id.as_u32(),
                        section_end: para.section_end.as_u32(),
                    },
                    bss_startup: None,
                    span: para.span,
                },
                body_env,
                state,
            ),
            state,
        );
    }
}

/// Drains `state.pending_async_helpers` queued by `CALL ... ASYNC` / `PERFORM ... ASYNC` into `() -> i32` helper functions.
///
/// # Arguments
///
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `body_env` - Shared program body environment.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering any queued async helper body fails.
fn emit_pending_async_helpers(
    rc_slot_sym: &str,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    while let Some((async_sym, async_stmts, async_sp)) = state.pending_async_helpers.pop() {
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (&async_sym, "", rc_slot_sym),
                    stmts: &async_stmts,
                    trailing_range: None,
                    body_ctx: BodyExecContext::EntryHelper,
                    bss_startup: None,
                    span: async_sp,
                },
                body_env,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Emits a callable `CobolProgramOp` when `para` begins with a [`coblang_hir::HirAltEntrySpec`].
///
/// # Arguments
///
/// * `para` - Paragraph being lowered.
/// * `normal_proc_limit` - Count of non-declarative paragraphs in `body_env.prog`.
/// * `rc_slot_sym` - Owning `RETURN-CODE` storage symbol.
/// * `bss_startup` - Optional `.bss` deferred initialization roots.
/// * `body_env` - Shared program body environment.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering the alternate entry body fails.
fn emit_alt_entry_if_present(
    para: &coblang_hir::HirParagraph,
    normal_proc_limit: u32,
    rc_slot_sym: &str,
    bss_startup: Option<(&str, &[DeferredBssRoot])>,
    body_env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let prog = body_env.prog;
    if let Some(alt) = find_para_alt_entry(para) {
        let (alt_canon, alt_raw) = state
            .alt_entry_symbols
            .get(&(prog.id, para.id.as_u32()))
            .cloned()
            .unwrap_or_default();
        let mut alt_prog = prog.clone();
        alt_prog.using_params.clone_from(&alt.using_params);
        let alt_env = ProgramBodySharedEnv {
            prog: &alt_prog,
            ..*body_env
        };
        let end_bound = if prog.fallthrough_limit_pid.is_some() {
            normal_proc_limit.saturating_sub(1)
        } else {
            u32::MAX
        };
        keep_unit(
            emit_program_or_para_body(
                &ProgramBodySpec {
                    syms: (&alt_canon, &alt_raw, rc_slot_sym),
                    stmts: &[],
                    trailing_range: Some((para.id.as_u32(), end_bound)),
                    body_ctx: BodyExecContext::ProgramEntry,
                    bss_startup,
                    span: alt.span,
                },
                &alt_env,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Per-body specification passed to [`emit_program_or_para_body`].
struct ProgramBodySpec<'a> {
    /// `(sym_name, raw_c_alias, rc_slot_sym)` tuple.
    syms: (&'a str, &'a str, &'a str),
    /// Statements to lower inside the entry block.
    stmts: &'a [HirStmt],
    /// Optional `(start_proc, end_proc)` sequential fallthrough range.
    trailing_range: Option<(u32, u32)>,
    /// Execution context (`ProgramEntry`, `EntryHelper`, or `Paragraph`).
    body_ctx: BodyExecContext,
    /// Optional `(guard_sym, deferred_roots)` for `.bss` tables `> 64 KiB`.
    bss_startup: Option<(&'a str, &'a [DeferredBssRoot])>,
    /// Originating source span.
    span: SourceSpan,
}

/// Shared program-level references passed to [`emit_program_or_para_body`].
struct ProgramBodySharedEnv<'a> {
    /// Enclosing HIR program.
    prog: &'a HirProgram,
    /// Canonical mangled program symbol.
    canon_sym: &'a str,
    /// `DataItemId` of `RETURN-CODE` special register.
    return_code_item_id: Option<DataItemId>,
    /// Solved Working-Storage plan.
    storage: &'a ProgramStoragePlan,
    /// Per-unit ISO-2014 dynamic-table and `RAISING` metadata.
    cobol2014: &'a crate::lower_cobol2014::UnitCobol2014Plan,
    /// Direct nested child programs.
    local_children: &'a BTreeMap<String, String>,
    /// `ALTER`able paragraph IDs -> initial target ID.
    alterable_procs: &'a BTreeMap<u32, i32>,
}

/// Scans `prog` for paragraphs modified by `ALTER` or containing a bare `GO TO.` statement.
///
/// # Arguments
///
/// * `prog` - Resolved HIR program.
fn collect_alterable_procs(prog: &HirProgram) -> BTreeMap<u32, i32> {
    let mut alter_targets = BTreeSet::new();
    scan_stmts_for_alter(&prog.entry_statements, &mut alter_targets);
    for para in &prog.procedures {
        scan_stmts_for_alter(&para.statements, &mut alter_targets);
    }

    let mut map = BTreeMap::new();
    for para in &prog.procedures {
        let pid = para.id.as_u32();
        let has_bare_goto = para.statements.iter().any(|s| {
            matches!(
                s,
                HirStmt::Jump {
                    targets,
                    depending_on: None,
                    ..
                } if targets.is_empty()
            )
        });
        if alter_targets.contains(&pid) || has_bare_goto {
            let init_target = para
                .statements
                .iter()
                .find_map(|s| match s {
                    HirStmt::Jump {
                        targets,
                        depending_on: None,
                        ..
                    } => targets.first().and_then(|t| i32::try_from(t.as_u32()).ok()),
                    _ => None,
                })
                .unwrap_or(-1);
            map.insert(pid, init_target);
        }
    }
    map
}

/// Recursively collects `from_proc` IDs referenced in any [`HirStmt::Alter`] inside `stmts`.
///
/// # Arguments
///
/// * `stmts` - Statement slice to inspect.
/// * `out` - Set of alterable paragraph IDs.
fn scan_stmts_for_alter(stmts: &[HirStmt], out: &mut BTreeSet<u32>) {
    for st in stmts {
        match st {
            HirStmt::Alter { pairs, .. } => {
                for (from_p, _) in pairs {
                    let _ignored = out.insert(from_p.as_u32());
                }
            }
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                scan_stmts_for_alter(then_body, out);
                scan_stmts_for_alter(else_body, out);
            }
            HirStmt::Loop {
                body, cycle_step, ..
            } => {
                scan_stmts_for_alter(body, out);
                scan_stmts_for_alter(cycle_step, out);
            }
            HirStmt::Sentence { body, .. } => scan_stmts_for_alter(body, out),
            HirStmt::AssignArith {
                on_size_error,
                not_on_size_error,
                ..
            } => {
                scan_stmts_for_alter(on_size_error, out);
                scan_stmts_for_alter(not_on_size_error, out);
            }
            HirStmt::DivideRemainder(spec) => {
                scan_stmts_for_alter(&spec.on_size_error, out);
                scan_stmts_for_alter(&spec.not_on_size_error, out);
            }
            HirStmt::Accept(spec) => {
                scan_stmts_for_alter(&spec.on_exception, out);
                scan_stmts_for_alter(&spec.not_on_exception, out);
            }
            HirStmt::StringVerb(spec) => {
                scan_stmts_for_alter(&spec.on_overflow, out);
                scan_stmts_for_alter(&spec.not_on_overflow, out);
            }
            HirStmt::Unstring(spec) => {
                scan_stmts_for_alter(&spec.on_overflow, out);
                scan_stmts_for_alter(&spec.not_on_overflow, out);
            }
            HirStmt::Call(spec) => {
                scan_stmts_for_alter(&spec.on_exception, out);
                scan_stmts_for_alter(&spec.not_on_exception, out);
            }
            _ => {}
        }
    }
}

/// Emits zero-heap-allocation `PerformStack` / `PerformContinuationSlot` and `ALTER` globals for `prog`.
///
/// # Arguments
///
/// * `prog` - Enclosing HIR program.
/// * `canon_sym` - Mangled program symbol.
/// * `alterable_procs` - Discovered `ALTER`able paragraph map.
/// * `prog_loc` - Program source location.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if constructing any `PERFORM`, `ALTER`, or segment global fails.
fn emit_perform_and_alter_globals(
    prog: &HirProgram,
    canon_sym: &str,
    alterable_procs: &BTreeMap<u32, i32>,
    prog_loc: Location<'_>,
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    keep_unit(
        crate::lower_m11::emit_cancel_pending_global(canon_sym, prog_loc, state),
        state,
    );
    if !prog.procedures.is_empty() {
        let (pfm_sym, pfm_bytes) = match prog.perform_style {
            HirPerformStyle::IsoStack => (
                format!("__cobol_pfm_stk_{canon_sym}"),
                PERFORM_STACK_STORAGE_BYTES,
            ),
            HirPerformStyle::OsVsContinuation => {
                let n = u32::try_from(prog.procedures.len()).unwrap_or(1).max(1);
                (
                    format!("__cobol_pfm_slots_{canon_sym}"),
                    n.saturating_mul(4),
                )
            }
        };
        let pfm_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &pfm_sym,
                storage_kind: StorageKind::Working,
                byte_size: pfm_bytes,
                alignment: 4,
                init_bytes: &[0],
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(pfm_op);
    }

    for (&pid, &init_target) in alterable_procs {
        let asym = format!("__cobol_alter_{canon_sym}_{pid}");
        let init_bytes = if state.target_endianness.is_big_endian() {
            init_target.to_be_bytes()
        } else {
            init_target.to_le_bytes()
        };
        let a_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &asym,
                storage_kind: StorageKind::Working,
                byte_size: 4,
                alignment: 4,
                init_bytes: &init_bytes,
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(a_op);
    }
    if has_independent_segment_alter(prog, alterable_procs) {
        let seg_sym = format!("__cobol_active_seg_{canon_sym}");
        let neg_one = (-1_i32).to_ne_bytes();
        let seg_op = crate::ops::unwrap_built_op(
            CobolStorageOp {
                sym_name: &seg_sym,
                storage_kind: StorageKind::Working,
                byte_size: 4,
                alignment: 4,
                init_bytes: &neg_one,
            }
            .build(state.ctx, prog_loc),
            prog_loc,
        );
        let _ignored = state.module.body().append_operation(seg_op);
    }
    finish_ok((), state)
}

/// Returns `true` when `prog` has at least one `ALTER`able procedure in an independent segment (`>= 50`).
///
/// # Arguments
///
/// * `prog` - Enclosing [`HirProgram`].
/// * `alterable_procs` - Discovered `ALTER`able paragraph map.
fn has_independent_segment_alter(prog: &HirProgram, alterable_procs: &BTreeMap<u32, i32>) -> bool {
    alterable_procs.keys().any(|&pid| {
        prog.procedures
            .get(pid as usize)
            .is_some_and(|p| p.segment_priority >= 50)
    })
}

/// Emits one `CobolProgramOp` (either the main program entry or a paragraph helper).
///
/// # Arguments
///
/// * `spec` - Per-body [`ProgramBodySpec`].
/// * `env` - Shared [`ProgramBodySharedEnv`].
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if span resolution, statement lowering, or `cobol.program` building fails.
fn emit_program_or_para_body(
    spec: &ProgramBodySpec<'_>,
    env: &ProgramBodySharedEnv<'_>,
    state: &mut ModuleLowerState<'_, '_>,
) -> Result<()> {
    let (sym_name, _, rc_slot_sym) = spec.syms;
    let loc = state.loc_or_unknown(spec.span);
    let region = Region::new();
    let entry_block = region.append_block(Block::new(&[]));

    let i32_ty = IntegerType::new(state.ctx.raw(), 32).into();
    let seed_op = arith::constant(
        state.ctx.raw(),
        IntegerAttribute::new(i32_ty, 0).into(),
        loc,
    );
    let appended_seed = entry_block.append_operation(seed_op);
    for seed_val in (0..1).filter_map(|i| appended_seed.result(i).ok().map(Into::into)) {
        let mut init_pool = EntryValuePool::default();
        init_pool.i32_consts.insert(0, seed_val);
        let unit_kind = if state.udf_unit_ids.contains(&env.prog.id) {
            LoweringUnitKind::UserDefinedFunction
        } else {
            LoweringUnitKind::Program
        };
        let has_ec_declaratives = env.cobol2014.raising_spec.is_some()
            || state
                .m13_units
                .get(&env.prog.id)
                .is_some_and(|u| !u.ec_declaratives.is_empty());
        let has_ec_tracking = has_ec_declaratives
            || env
                .prog
                .entry_statements
                .iter()
                .chain(env.prog.procedures.iter().flat_map(|p| p.statements.iter()))
                .any(|s| matches!(s, HirStmt::SetTurn(_) | HirStmt::CheckException(_)));
        let active_proc_label = resolve_active_proc_label(spec.body_ctx, env.prog, state.interner);
        let prog_ctx = ProgramLowerCtx {
            prog: env.prog,
            pointer_width: state.pointer_width,
            target_endianness: state.target_endianness,
            rc_slot_sym: String::from(rc_slot_sym),
            idx_scratch_sym: String::from("__coblang_idx_scratch"),
            return_code_item_id: env.return_code_item_id,
            storage: env.storage,
            cobol2014: env.cobol2014,
            local_children: env.local_children,
            canon_sym: String::from(env.canon_sym),
            body_ctx: spec.body_ctx,
            unit_kind,
            has_ec_tracking,
            has_ec_declaratives,
            active_proc_label,
            alterable_procs: env.alterable_procs,
            entry_block: &entry_block,
            seed_anchor: appended_seed,
            fallback_val: seed_val,
            entry_pool: RefCell::new(init_pool),
            cond_stmt_span: std::cell::Cell::new(None),
            non_aliased_fast_items: compute_non_aliased_fast_items(env.prog),
            hoisted_loop_decimals: RefCell::new(BTreeMap::new()),
        };
        keep_unit(
            emit_body_startup_prologues(spec, env, &entry_block, &prog_ctx, state, loc),
            state,
        );
        state.last_emitted_stmt_trace = None;
        lower_stmt_slice(spec.stmts, &entry_block, &prog_ctx, state)?;
        if let Some((sp, ep)) = spec.trailing_range {
            let target_prog_opt = (sym_name != env.canon_sym).then_some(env.canon_sym);
            let pr_op = crate::ops::unwrap_built_op(
                CobolPerformRangeOp {
                    start_proc: sp,
                    end_proc: ep,
                }
                .build_with_target_prog(target_prog_opt, state.ctx, loc),
                loc,
            );
            let _ignored = entry_block.append_operation(pr_op);
        }
        if spec.body_ctx == BodyExecContext::ProgramEntry {
            emit_program_entry_epilogue(spec.span, &entry_block, &prog_ctx, state, loc);
        }
    }

    let end_mode = match spec.body_ctx {
        BodyExecContext::ProgramEntry => GobackMode::ExitProgram,
        BodyExecContext::EntryHelper | BodyExecContext::Paragraph { .. } => {
            GobackMode::ParaFallthrough
        }
    };
    let fallthrough =
        crate::ops::unwrap_built_op(CobolGobackOp { mode: end_mode }.build(state.ctx, loc), loc);
    let _ignored = entry_block.append_operation(fallthrough);
    append_built_cobol_program_op(spec, env, region, state, loc)
}

/// Synchronizes `RETURNING` outputs and implicit fallthrough debug hooks at the end of a `ProgramEntry` body.
///
/// # Arguments
///
/// * `span` - Owning program [`SourceSpan`].
/// * `entry_block` - Program entry [`Block`].
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_program_entry_epilogue<'ctx, 'b, 'e: 'b>(
    span: SourceSpan,
    entry_block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if prog_ctx.is_udf_unit() {
        keep_unit(
            crate::lower_m11::emit_udf_returning_len_sync(entry_block, prog_ctx, state, loc),
            state,
        );
    } else {
        keep_unit(
            crate::lower_m13::emit_implicit_fallthrough_debug_epilogue(
                span,
                entry_block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        keep_unit(
            crate::lower_m11::emit_returning_item_sync(entry_block, prog_ctx, state, loc),
            state,
        );
    }
}

/// Builds and appends the `CobolProgramOp` wrapping `region` to `state.module`.
///
/// # Arguments
///
/// * `spec` - Per-body [`ProgramBodySpec`].
/// * `env` - Shared [`ProgramBodySharedEnv`].
/// * `region` - Populated MLIR body region.
/// * `state` - Module lowering state.
/// * `loc` - MLIR source location.
///
/// # Errors
///
/// Propagates MLIR operation construction errors.
fn append_built_cobol_program_op<'ctx>(
    spec: &ProgramBodySpec<'_>,
    env: &ProgramBodySharedEnv<'_>,
    region: Region<'ctx>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (sym_name, raw_c_alias, rc_slot_sym) = spec.syms;
    let initial_state = match env.prog.initial_state {
        HirInitialState::RetainStorage => InitialStateMode::Retained,
        HirInitialState::ResetInitial => InitialStateMode::Initial,
    };
    let recursivity = match env.prog.recursivity {
        HirRecursivity::NonRecursive => RecursivityMode::NonRecursive,
        HirRecursivity::Recursive => RecursivityMode::Recursive,
    };
    let c_abi_sig = if spec.body_ctx == BodyExecContext::ProgramEntry && !raw_c_alias.is_empty() {
        encode_program_c_abi_params(env.prog, env.storage, state.pointer_width)
    } else {
        String::new()
    };
    let prog_op = crate::ops::unwrap_built_op(
        CobolProgramOp {
            sym_name: String::from(sym_name),
            raw_c_alias: String::from(raw_c_alias),
            rc_slot_sym: String::from(rc_slot_sym),
            initial_state,
            recursivity,
            entry_convention: EntryConventionMode::Cobol,
            body: region,
        }
        .build_with_c_abi_params(&c_abi_sig, state.ctx, loc),
        loc,
    );
    let _ignored = state.module.body().append_operation(prog_op);
    finish_ok((), state)
}

/// Encodes the C-ABI parameter signature of `prog.using_params` for `raw_c_alias` wrapper generation.
///
/// # Arguments
///
/// * `prog` - Enclosing [`HirProgram`] (or alternate `ENTRY` clone).
/// * `storage` - Solved [`ProgramStoragePlan`].
/// * `ptr_width` - Target pointer storage width (`Bytes4` vs `Bytes8`).
fn encode_program_c_abi_params(
    prog: &HirProgram,
    storage: &ProgramStoragePlan,
    ptr_width: PointerByteWidth,
) -> String {
    let mut parts = Vec::new();
    for up in &prog.using_params {
        if up.source != coblang_hir::HirParamSource::Using {
            continue;
        }
        let item_loc = storage
            .items
            .get(up.item.as_u32() as usize)
            .and_then(Option::as_ref);
        if up.length_mode == coblang_hir::HirParamLengthMode::AnyLength {
            parts.push(String::from("ref_cstr"));
        } else if up.mode == coblang_hir::HirPassingMode::ByValue {
            let tag = match item_loc.map(|l| &l.field_spec.desc.ty) {
                Some(HirType::FloatBinary {
                    width: coblang_hir::FloatBinaryWidth::Bits32,
                }) => "val_f32",
                Some(HirType::FloatDecimal {
                    width: coblang_hir::FloatDecimalWidth::Decimal64,
                }) => "val_dec64",
                Some(HirType::FloatDecimal {
                    width: coblang_hir::FloatDecimalWidth::Decimal128,
                }) => "val_dec128",
                Some(HirType::FloatBinary { .. }) => "val_f64",
                Some(HirType::BinaryInt {
                    byte_width, sign, ..
                }) if *byte_width <= 4 => {
                    if *sign == Signedness::Unsigned {
                        "val_u32"
                    } else {
                        "val_i32"
                    }
                }
                Some(HirType::ZonedDecimal { digits, sign, .. }) if digits.get() <= 9 => {
                    if *sign == coblang_hir::NumericSignSpec::Unsigned {
                        "val_u32"
                    } else {
                        "val_i32"
                    }
                }
                Some(HirType::Pointer | HirType::ProgramPointer | HirType::Index)
                    if ptr_width == PointerByteWidth::Bytes4 =>
                {
                    "val_u32"
                }
                _ => "val_i64",
            };
            parts.push(String::from(tag));
        } else {
            let sz = item_loc.map_or(0, |l| l.elem_byte_len);
            parts.push(format!("ref_{sz}"));
        }
    }
    parts.join(",")
}

/// Emits once-per-run-unit startup `InitExec` calls for `.bss` roots exceeding 64 KiB.
///
/// # Arguments
///
/// * `guard_sym` - Global guard byte symbol preventing duplicate re-init on re-entry.
/// * `roots` - Deferred `.bss` roots to initialize.
/// * `block` - Target entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if emitting guard pointer views or `InitExec` dispatches fails.
fn emit_deferred_bss_startup<'ctx, 'b, 'e: 'b>(
    guard_sym: &str,
    roots: &[DeferredBssRoot],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let guard_ptr = emit_storage_ptr(guard_sym, 0, 1, block, prog_ctx, state, loc);
    let cur_flag = append_val(
        block,
        llvm::load(
            state.ctx.raw(),
            guard_ptr,
            i8_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    let zero_8 = emit_i8(0, block, prog_ctx, state, loc);
    let need_init = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, cur_flag, zero_8, loc),
        prog_ctx.fallback_val,
    );

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let one_8 = emit_i8(1, &then_blk, prog_ctx, state, loc);
    let _ignored = then_blk.append_operation(llvm::store(
        state.ctx.raw(),
        one_8,
        guard_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    for root in roots {
        let root_ptr = emit_storage_ptr(
            &root.sym_name,
            0,
            root.byte_size,
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        match &root.action {
            DeferredBssAction::UniformMemset(fill_byte) => {
                let init_op = crate::ops::unwrap_built_op(
                    CobolInitOp {
                        dst_view: root_ptr,
                        policy: InitPolicy::DefinedValue,
                        byte_len: root.byte_size.max(1),
                        fill_byte: *fill_byte,
                    }
                    .build(state.ctx, loc),
                    loc,
                );
                let _ignored = then_blk.append_operation(init_op);
            }
            DeferredBssAction::InitPlan(plan_bytes) => {
                let len_64 = emit_i64(i64::from(root.byte_size), &then_blk, prog_ctx, state, loc);
                let (plan_ptr, plan_len) =
                    emit_const_slice(plan_bytes, &then_blk, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::InitBegin,
                    &[],
                    &then_blk,
                    prog_ctx,
                    state,
                    loc,
                );
                let _ignored = emit_rt_call(
                    RtDispatchTarget::InitExec,
                    &[root_ptr, len_64, plan_ptr, plan_len],
                    &then_blk,
                    prog_ctx,
                    state,
                    loc,
                );
            }
        }
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(need_init, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Inserts a hoisted constant/field-view `op` right after `prog_ctx.seed_anchor` in `entry_block`.
///
/// # Arguments
///
/// * `op` - Newly constructed MLIR operation.
/// * `prog_ctx` - Program lowering context owning `entry_block`.
fn insert_hoisted_val<'ctx, 'b>(
    op: Operation<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
) -> Value<'ctx, 'b> {
    prog_ctx
        .entry_block
        .insert_operation_after(prog_ctx.seed_anchor, op)
        .result(0)
        .map_or(prog_ctx.fallback_val, Into::into)
}

/// Emits (or reuses a dominated entry-block) `i32` integer constant.
///
/// # Arguments
///
/// * `val` - Constant `i32` value.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_i32<'ctx, 'b, 'e: 'b>(
    val: i32,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Some(&cached) = prog_ctx.entry_pool.borrow().i32_consts.get(&val) {
        return cached;
    }
    let ty = IntegerType::new(state.ctx.raw(), 32).into();
    let op = arith::constant(
        state.ctx.raw(),
        IntegerAttribute::new(ty, i64::from(val)).into(),
        loc,
    );
    let v = insert_hoisted_val(op, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().i32_consts.insert(val, v);
    v
}

/// Emits (or reuses a dominated entry-block) `i64` integer constant.
///
/// # Arguments
///
/// * `val` - Constant `i64` value.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_i64<'ctx, 'b, 'e: 'b>(
    val: i64,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Some(&cached) = prog_ctx.entry_pool.borrow().i64_consts.get(&val) {
        return cached;
    }
    let ty = IntegerType::new(state.ctx.raw(), 64).into();
    let op = arith::constant(state.ctx.raw(), IntegerAttribute::new(ty, val).into(), loc);
    let v = insert_hoisted_val(op, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().i64_consts.insert(val, v);
    v
}

/// Emits (or reuses a dominated entry-block) `i8` integer constant.
///
/// # Arguments
///
/// * `val` - Constant `u8` byte value.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_i8<'ctx, 'b, 'e: 'b>(
    val: u8,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Some(&cached) = prog_ctx.entry_pool.borrow().i8_consts.get(&val) {
        return cached;
    }
    let ty = IntegerType::new(state.ctx.raw(), 8).into();
    let op = arith::constant(
        state.ctx.raw(),
        IntegerAttribute::new(ty, i64::from(val)).into(),
        loc,
    );
    let v = insert_hoisted_val(op, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().i8_consts.insert(val, v);
    v
}

/// Emits (or reuses a dominated entry-block) `!llvm.ptr` pointing to byte `offset` of `storage_sym`.
///
/// # Arguments
///
/// * `storage_sym` - Global storage symbol name.
/// * `offset` - Static byte offset inside `storage_sym`.
/// * `byte_len` - Field byte length.
/// * `_block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_storage_ptr<'ctx, 'b, 'e: 'b>(
    storage_sym: &str,
    offset: u32,
    byte_len: u32,
    _block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let norm_len = byte_len.max(1);
    let key = (String::from(storage_sym), offset, norm_len);
    if let Some(&cached) = prog_ctx.entry_pool.borrow().field_views.get(&key) {
        return cached;
    }
    let fv = crate::ops::unwrap_built_op(
        CobolFieldViewOp {
            storage_sym,
            byte_offset: offset,
            byte_len: norm_len,
            attr: FieldAttrDesc {
                kind_tag: 0,
                digits: 0,
                scale: 0,
            },
        }
        .build(state.ctx, loc),
        loc,
    );
    let v = insert_hoisted_val(fv, prog_ctx);
    let _ignored = prog_ctx.entry_pool.borrow_mut().field_views.insert(key, v);
    v
}

/// Emits `(ptr: !llvm.ptr, len_i64: i64)` for a deduplicated read-only byte slice.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice to intern.
/// * `block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_const_slice<'ctx, 'b, 'e: 'b>(
    bytes: &[u8],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (sym, actual_len) = state.intern_const_bytes(bytes, loc);
    let ptr = emit_storage_ptr(&sym, 0, actual_len.max(1), block, prog_ctx, state, loc);
    let len_val = emit_i64(i64::from(actual_len), block, prog_ctx, state, loc);
    (ptr, len_val)
}

/// Emits `(spec_ptr: !llvm.ptr, spec_len_i64: i64)` for `spec`.
///
/// # Arguments
///
/// * `spec` - Runtime field descriptor to serialize and intern.
/// * `block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_spec_slice<'ctx, 'b, 'e: 'b>(
    spec: &coblang_rt_core::desc_codec::RuntimeFieldSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (sym, len) = state.intern_field_spec(spec, loc);
    let ptr = emit_storage_ptr(&sym, 0, len.max(1), block, prog_ctx, state, loc);
    let len_val = emit_i64(i64::from(len), block, prog_ctx, state, loc);
    (ptr, len_val)
}

/// Emits a `cobol.rt_dispatch` operation and returns its result (or `fallback_val` if void).
///
/// # Arguments
///
/// * `target` - Runtime dispatch ABI target.
/// * `operands` - SSA argument values.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_rt_call<'ctx, 'b, 'e: 'b>(
    target: RtDispatchTarget,
    operands: &[Value<'ctx, 'b>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let op = crate::ops::unwrap_built_op(
        CobolRtDispatchOp { target, operands }.build(state.ctx, loc),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Extracts the source [`SourceSpan`] of any [`HirExpr`].
///
/// # Arguments
///
/// * `expr` - HIR expression node.
pub(crate) fn expr_span(expr: &HirExpr) -> SourceSpan {
    match expr {
        HirExpr::Place(p) | HirExpr::AddressOf(p) | HirExpr::LengthOf(p) => p.span,
        HirExpr::Const { span, .. }
        | HirExpr::Binary { span, .. }
        | HirExpr::CallFunction { span, .. } => *span,
        HirExpr::Neg(inner) => expr_span(inner),
        HirExpr::M12Call(c) => c.span,
        HirExpr::M20(m) => m.span(),
    }
}

/// Resolves any addressable [`HirPlace`] (including `RETURN-CODE`, subscripts, and `RefMod`) into [`LoweredPlaceView`].
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if subscript, refmod, or storage view lowering fails.
pub(crate) fn lower_place_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    lower_place_view_with_policy(
        place,
        crate::lower_m11::NullPtrPolicy::CheckNonNull,
        block,
        prog_ctx,
        state,
    )
}

/// Lowers `place` into a [`LoweredPlaceView`] allowing `NULL` base pointers (propagating `NULL` for `ADDRESS OF`).
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if subscript, refmod, or storage view lowering fails.
pub(crate) fn lower_place_view_allow_null<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    lower_place_view_with_policy(
        place,
        crate::lower_m11::NullPtrPolicy::AllowNullForAddressOf,
        block,
        prog_ctx,
        state,
    )
}

/// Lowers `place` via [`lower_place_view`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_place_view_ok<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> LoweredPlaceView<'ctx, 'b> {
    let fb = dummy_place_view(prog_ctx);
    keep_ok(lower_place_view(place, block, prog_ctx, state), fb, state)
}

/// Lowers `place` via [`lower_place_view_allow_null`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_place_view_allow_null_ok<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> LoweredPlaceView<'ctx, 'b> {
    let fb = dummy_place_view(prog_ctx);
    keep_ok(
        lower_place_view_allow_null(place, block, prog_ctx, state),
        fb,
        state,
    )
}

/// Evaluates `expr` via [`eval_expr_as_i64`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `expr` - HIR integer expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn eval_expr_as_i64_ok<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Value<'ctx, 'b> {
    let fb = prog_ctx.fallback_val;
    keep_ok(eval_expr_as_i64(expr, block, prog_ctx, state), fb, state)
}

/// Lowers `stmt` via [`lower_stmt`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `stmt` - HIR statement to lower.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_stmt_ok<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) {
    keep_unit(lower_stmt(stmt, block, prog_ctx, state), state);
}

/// Lowers `stmts` via [`lower_stmt_slice`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `stmts` - HIR statement slice to lower.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(crate) fn lower_stmt_slice_ok<'ctx, 'b, 'e: 'b>(
    stmts: &[HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) {
    keep_unit(lower_stmt_slice(stmts, block, prog_ctx, state), state);
}

/// Lowers `src` via [`lower_move_source_args`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `src` - Source HIR expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn lower_move_source_args_ok<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
) {
    let fb = prog_ctx.fallback_val;
    keep_ok(
        lower_move_source_args(src, block, prog_ctx, state, loc),
        (fb, fb, fb, fb, fb),
        state,
    )
}

/// Resolves `(ptr, static_elem_byte_len)` for module-entry `-fdump` variable registration (`DUMP:VAR`)
/// without dereferencing runtime `OCCURS DEPENDING ON` linkage items that may still be `NULL` (`0149`/`0150`).
///
/// # Arguments
///
/// * `place` - Unsubscripted [`HirPlace`] being registered for `-fdump`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if `place` cannot be resolved in `prog_ctx.storage.items`.
pub(crate) fn lower_place_static_dump_registration<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let loc = state.loc_or_unknown(place.span);
    let Some(Some(item_loc)) = prog_ctx.storage.items.get(place.item.as_u32() as usize) else {
        return Err(unimpl(
            FeatureTag::FeatureMoveInit,
            "unresolved -fdump storage item",
            state.source_map,
            place.span,
        ));
    };
    let (mut ptr, opt_raw_base) = keep_ok(
        crate::lower_m11::emit_item_base_ptr(
            item_loc,
            place,
            crate::lower_m11::NullPtrPolicy::AllowNullForAddressOf,
            block,
            prog_ctx,
            state,
            loc,
        ),
        (prog_ctx.fallback_val, None),
        state,
    );
    if let Some(raw_base) = opt_raw_base {
        ptr =
            crate::lower_m11::select_null_if_base_null(raw_base, ptr, block, prog_ctx, state, loc);
    }
    let len_i64 = emit_i64(
        i64::from(item_loc.elem_byte_len),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((ptr, len_i64), state)
}

/// Lowers `place` into a [`LoweredPlaceView`] under the specified [`crate::lower_m11::NullPtrPolicy`].
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `policy` - Null-pointer check policy for `BASED` / `LINKAGE` roots.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if `place` cannot be resolved or subscript/refmod lowering fails.
fn lower_place_view_with_policy<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    policy: crate::lower_m11::NullPtrPolicy,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    let loc = state.loc(place.span)?;

    if let Some(special_view) = try_lower_special_place_view(place, block, prog_ctx, state, loc) {
        return finish_ok(special_view, state);
    }

    let Some(Some(item_loc)) = prog_ctx.storage.items.get(place.item.as_u32() as usize) else {
        return Err(unimpl(
            FeatureTag::FeatureMoveInit,
            "unresolved storage item",
            state.source_map,
            place.span,
        ));
    };

    let hir_item = prog_ctx.prog.data_items.get(place.item.as_u32() as usize);
    let (mut ptr, opt_raw_base) = keep_ok(
        crate::lower_m11::emit_item_base_ptr(item_loc, place, policy, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, None),
        state,
    );

    if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets
        && let Some(slide_delta) = keep_ok(
            compute_slide_offset_delta(
                hir_item,
                place.check_mask,
                place.span,
                block,
                prog_ctx,
                state,
            ),
            None,
            state,
        )
    {
        let raw = state.ctx.raw();
        let i8_ty = IntegerType::new(raw, 8).into();
        let ptr_ty = llvm_ptr_type(state.ctx);
        let gep = llvm::get_element_ptr_dynamic(raw, ptr, &[slide_delta], i8_ty, ptr_ty, loc);
        ptr = append_val(block, gep, prog_ctx.fallback_val);
    }

    if !place.subscripts.is_empty() {
        ptr = keep_ok(
            lower_place_subscripts(place, hir_item, ptr, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        );
    }

    let (base_item_len_val, mut len_i64) = keep_ok(
        compute_place_item_lengths(
            place,
            hir_item,
            item_loc.elem_byte_len,
            block,
            prog_ctx,
            state,
            loc,
        ),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );

    if let Some(rm) = &place.refmod {
        let base_view = RefModBaseView {
            ptr,
            byte_len: base_item_len_val,
        };
        let (sliced_ptr, sliced_len) = keep_ok(
            lower_place_refmod(place, rm, &base_view, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        ptr = sliced_ptr;
        len_i64 = sliced_len;
    }

    if policy == crate::lower_m11::NullPtrPolicy::AllowNullForAddressOf
        && let Some(raw_base) = opt_raw_base
    {
        ptr =
            crate::lower_m11::select_null_if_base_null(raw_base, ptr, block, prog_ctx, state, loc);
    }

    finish_ok(
        LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(place.effective_ty.clone(), prog_ctx.prog.formatting),
            root_id: Some(item_loc.root_id),
        },
        state,
    )
}

/// Checks special-register and dynamic-table place interceptors (`RETURN-CODE`, `WHEN-COMPILED`, M20, COBOL 2014).
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn try_lower_special_place_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Option<LoweredPlaceView<'ctx, 'b>> {
    if Some(place.item) == prog_ctx.return_code_item_id {
        let rc_res = lower_return_code_place_view(block, prog_ctx, state, loc);
        return Some(keep_ok(rc_res, dummy_place_view(prog_ctx), state));
    }
    if let Some(wc_view) = keep_ok(
        try_lower_when_compiled_place_view(place, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Some(wc_view);
    }
    if let Some(m20_view) = keep_ok(
        crate::lower_m20::try_lower_m20_special_reg_view(place, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Some(m20_view);
    }
    keep_ok(
        crate::lower_cobol2014::try_lower_dyntbl_place_view(place, block, prog_ctx, state, loc),
        None,
        state,
    )
}

/// Builds a [`LoweredPlaceView`] when `place` references the 16-byte `WHEN-COMPILED` special register.
///
/// # Arguments
///
/// * `place` - Candidate [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if EBCDIC transcoding, constant interning, or `refmod` lowering fails.
fn try_lower_when_compiled_place_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<LoweredPlaceView<'ctx, 'b>>> {
    let is_when_compiled = prog_ctx
        .prog
        .data_items
        .get(place.item.as_u32() as usize)
        .is_some_and(|it| {
            it.section == HirStorageSection::SpecialRegister
                && it
                    .name
                    .and_then(|s| state.interner.resolve_canonical(s).ok())
                    == Some("WHEN-COMPILED")
        });
    if !is_when_compiled {
        return Ok(None);
    }
    let ascii = format_when_compiled_ascii();
    let payload: Vec<u8> = match prog_ctx.prog.formatting.internal_charset {
        coblang_hir::HirInternalCharset::Ebcdic => coblang_decimal::transcode_bytes(
            &ascii,
            coblang_decimal::Codepage::Iso8859_1,
            coblang_decimal::Codepage::Cp1140,
            coblang_decimal::UnmappedCharPolicy::Substitute('?'),
        )
        .unwrap_or_default(),
        coblang_hir::HirInternalCharset::Ascii => ascii.to_vec(),
    };
    let (mut ptr, mut len_i64) = emit_const_slice(&payload, block, prog_ctx, state, loc);
    if let Some(rm) = &place.refmod {
        let base_view = RefModBaseView {
            ptr,
            byte_len: len_i64,
        };
        let (sliced_ptr, sliced_len) = keep_ok(
            lower_place_refmod(place, rm, &base_view, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        ptr = sliced_ptr;
        len_i64 = sliced_len;
    }
    finish_ok(
        Some(LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(place.effective_ty.clone(), prog_ctx.prog.formatting),
            root_id: None,
        }),
        state,
    )
}

/// Formats the current UTC compile timestamp into the 16-byte `WHEN-COMPILED` layout (`MM/DD/YYhh.mm.ss`).
#[must_use]
fn format_when_compiled_ascii() -> [u8; 16] {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) + 719_468;
    let rem = secs % 86_400;
    let era = days / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y_base = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let is_jan_feb = u64::from(mp >= 10);
    let month = mp + 3 - 12 * is_jan_feb;
    let year = (y_base + is_jan_feb) % 100;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let d2 = |v: u64| -> (u8, u8) {
        (
            b'0' + u8::try_from((v / 10) % 10).unwrap_or(0),
            b'0' + u8::try_from(v % 10).unwrap_or(0),
        )
    };
    let (m0, m1) = d2(month);
    let (d0, d1) = d2(day);
    let (y0, y1) = d2(year);
    let (h0, h1) = d2(hour);
    let (mi0, mi1) = d2(min);
    let (s0, s1) = d2(sec);
    [
        m0, m1, b'/', d0, d1, b'/', y0, y1, h0, h1, b'.', mi0, mi1, b'.', s0, s1,
    ]
}

/// Builds a [`LoweredPlaceView`] pointing to the 4-byte `RETURN-CODE` special-register slot.
///
/// # Arguments
///
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `DigitCount` validation or `cobol.field_view` emission fails.
fn lower_return_code_place_view<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    let rc_digits = if prog_ctx.prog.formatting.sign_convention
        == coblang_hir::HirSignConvention::IbmMainframe
    {
        DigitCount::try_new(4).unwrap_or(DigitCount::ONE)
    } else {
        DigitCount::try_new(9).unwrap_or(DigitCount::ONE)
    };
    let rc_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: rc_digits,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    };
    let ptr = emit_storage_ptr(&prog_ctx.rc_slot_sym, 0, 4, block, prog_ctx, state, loc);
    let len_i64 = emit_i64(4, block, prog_ctx, state, loc);
    finish_ok(
        LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(rc_ty, prog_ctx.prog.formatting),
            root_id: None,
        },
        state,
    )
}

/// Base storage pointer and active byte length passed into [`lower_place_refmod`].
pub(crate) struct RefModBaseView<'ctx, 'b> {
    /// Base storage pointer (`!llvm.ptr`).
    pub(crate) ptr: Value<'ctx, 'b>,
    /// Active un-sliced byte length (`i64`).
    pub(crate) byte_len: Value<'ctx, 'b>,
}

/// Pre-lowered slice inputs for `emit_refmod_bound_check`.
struct RefModBoundCheckReq<'a, 'ctx, 'b> {
    /// Enclosing `HirPlace`.
    place: &'a HirPlace,
    /// Optional resolved `HirDataItem`.
    hir_item: Option<&'a HirDataItem>,
    /// Un-sliced base `HirType`.
    base_ty: &'a HirType,
    /// Un-sliced base view byte length (`i64`).
    base_byte_len: Value<'ctx, 'b>,
    /// Lowered 1-based offset (`i64`).
    off_val: Value<'ctx, 'b>,
    /// Optional lowered character length (`i64`).
    opt_len_val: Option<Value<'ctx, 'b>>,
}

/// Emits the runtime `EC-BOUND-REF-MOD` diagnostic check (`RtDispatchTarget::CheckRefMod`).
///
/// # Arguments
///
/// * `req` - Pre-lowered reference-modification bound-check operands.
/// * `dyn_ec_rm` - Whether dynamic `EC-BOUND-REF-MOD` location arming is active.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_refmod_bound_check<'ctx, 'b, 'e: 'b>(
    req: &RefModBoundCheckReq<'_, 'ctx, 'b>,
    dyn_ec_rm: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let diag_span = prog_ctx
        .cond_stmt_span
        .get()
        .filter(|s| s.file_id == req.place.span.file_id)
        .unwrap_or(req.place.span);
    let base_label = format_span_file_line(diag_span, state.source_map);
    let item_orig = req
        .hir_item
        .and_then(|it| it.name)
        .and_then(|sym| state.interner.resolve_original(sym).ok())
        .unwrap_or("?");
    let site_label = format!("{base_label}\t{item_orig}");
    let (loc_ptr, loc_len) = emit_const_slice(site_label.as_bytes(), block, prog_ctx, state, loc);
    let is_fatal = emit_i32(
        resolve_bound_fatal_code(
            req.place.check_mask,
            ExceptionCheckMask::BOUND_REF_MOD,
            prog_ctx,
        ),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (has_len_val, len_arg_val) = req.opt_len_val.map_or_else(
        || {
            (
                emit_i32(0, block, prog_ctx, state, loc),
                emit_i64(0, block, prog_ctx, state, loc),
            )
        },
        |lv| {
            let has_code = if req
                .place
                .check_mask
                .contains(ExceptionCheckMask::REF_MOD_ZERO_OK)
            {
                2
            } else {
                1
            };
            (emit_i32(has_code, block, prog_ctx, state, loc), lv)
        },
    );
    let max_units = crate::lower_m17::compute_refmod_max_units(
        req.base_ty,
        req.base_byte_len,
        block,
        prog_ctx,
        state,
        loc,
    );
    if dyn_ec_rm {
        crate::lower_m13::emit_arm_stmt_location("", diag_span, block, prog_ctx, state, loc);
    }
    let _ignored = emit_rt_call(
        RtDispatchTarget::CheckRefMod,
        &[
            max_units,
            req.off_val,
            has_len_val,
            len_arg_val,
            is_fatal,
            loc_ptr,
            loc_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Lowers `place.refmod` into an optional `EC-BOUND-REF-MOD` check followed by `cobol.refmod`.
///
/// # Arguments
///
/// * `place` - Enclosing `HirPlace`.
/// * `rm` - `HirRefMod` slice specification.
/// * `base_view` - Un-sliced `RefModBaseView` (`ptr` + `byte_len`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if offset/length expression lowering or `cobol.refmod` construction fails.
pub(crate) fn lower_place_refmod<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    rm: &coblang_hir::HirRefMod,
    base_view: &RefModBaseView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let hir_item = prog_ctx.prog.data_items.get(place.item.as_u32() as usize);
    let base_ty = hir_item.map_or(&place.effective_ty, |it| &it.ty);
    let check_rm = place.check_mask.contains(ExceptionCheckMask::BOUND_REF_MOD);
    let dyn_ec_rm = prog_ctx.has_ec_tracking;
    if !check_rm
        && !dyn_ec_rm
        && let Some((const_off_zb, const_len)) =
            try_const_in_bounds_sbcs_refmod(place, rm, base_ty, prog_ctx.prog, state.interner)
    {
        let sliced_ptr = if const_off_zb == 0 {
            base_view.ptr
        } else {
            let off_v = emit_i64(const_off_zb, block, prog_ctx, state, loc);
            let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
            let ptr_ty = llvm_ptr_type(state.ctx);
            append_val(
                block,
                llvm::get_element_ptr_dynamic(
                    state.ctx.raw(),
                    base_view.ptr,
                    &[off_v],
                    i8_ty,
                    ptr_ty,
                    loc,
                ),
                base_view.ptr,
            )
        };
        let len_v = emit_i64(const_len, block, prog_ctx, state, loc);
        return Ok((sliced_ptr, len_v));
    }
    let off_val = eval_expr_as_i64_ok(&rm.offset, block, prog_ctx, state);
    let opt_len_val = rm
        .length
        .as_ref()
        .map(|le| eval_expr_as_i64_ok(le, block, prog_ctx, state));
    if check_rm || dyn_ec_rm {
        emit_refmod_bound_check(
            &RefModBoundCheckReq {
                place,
                hir_item,
                base_ty,
                base_byte_len: base_view.byte_len,
                off_val,
                opt_len_val,
            },
            dyn_ec_rm,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let bounds_mode = if check_rm || (dyn_ec_rm && prog_ctx.has_ec_declaratives) {
        BoundsCheckMode::Checked
    } else {
        BoundsCheckMode::Unchecked
    };
    let eff_opt_len = match (opt_len_val, base_ty) {
        (None, HirType::Utf8Chars { max_chars, .. }) => {
            let cap_plus_one = emit_i64(i64::from(*max_chars) + 1, block, prog_ctx, state, loc);
            Some(append_val(
                block,
                arith::subi(cap_plus_one, off_val, loc),
                prog_ctx.fallback_val,
            ))
        }
        (other, _) => other,
    };
    let rm_op = crate::ops::unwrap_built_op(
        CobolRefModOp {
            view_ptr: base_view.ptr,
            base_len: base_view.byte_len,
            one_based_offset: off_val,
            opt_char_len: eff_opt_len,
            char_width: crate::lower_m17::char_width_for_hir_type(base_ty),
            bounds_mode,
        }
        .build(state.ctx, loc),
        loc,
    );
    finish_ok(append_val_pair(block, rm_op, prog_ctx.fallback_val), state)
}

/// Returns `true` when `item` (`base_ty`) is a fixed-byte-length single-byte-character storage item
/// without dynamic `PIC L`, `ANY LENGTH`, or dynamic `OCCURS DEPENDING ON` group sizing.
///
/// # Arguments
///
/// * `item` - Target [`DataItemId`].
/// * `base_ty` - Un-sliced [`HirType`] of `item`.
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub(crate) fn is_static_sbcs_item(item: DataItemId, base_ty: &HirType, prog: &HirProgram) -> bool {
    crate::lower_m17::char_width_for_hir_type(base_ty) == crate::ops::CharByteWidth::SingleByte
        && !prog.pic_l_depending.contains_key(&item)
        && !prog
            .using_params
            .iter()
            .any(|p| p.item == item && p.length_mode == coblang_hir::HirParamLengthMode::AnyLength)
        && !matches!(
            base_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
}

/// Evaluates `rm` to `(zero_based_byte_offset, byte_len)` when `place` is a static-length
/// single-byte-character (`SBCS`) item and `rm` is provably in-bounds at compile time.
///
/// # Arguments
///
/// * `place` - Enclosing [`HirPlace`].
/// * `rm` - Reference-modification specifier.
/// * `base_ty` - Un-sliced [`HirType`] of `place.item`.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
fn try_const_in_bounds_sbcs_refmod(
    place: &HirPlace,
    rm: &coblang_hir::HirRefMod,
    base_ty: &HirType,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<(i64, i64)> {
    if !is_static_sbcs_item(place.item, base_ty, prog) {
        return None;
    }
    let static_base_len = i64::from(base_ty.static_byte_size());
    let one_based = try_const_unscaled_i64(&rm.offset, interner)?;
    if one_based < 1 || one_based > static_base_len {
        return None;
    }
    let zero_based = one_based - 1;
    let eff_len = match &rm.length {
        Some(le) => try_const_unscaled_i64(le, interner)?,
        None => static_base_len - zero_based,
    };
    if eff_len < 1 || zero_based.saturating_add(eff_len) > static_base_len {
        return None;
    }
    Some((zero_based, eff_len))
}

/// Formats `span` into a `file:line` diagnostic location string.
///
/// # Arguments
///
/// * `span` - Source span.
/// * `source_map` - Compilation source map.
fn format_span_file_line(span: SourceSpan, source_map: &SourceMap) -> String {
    let (file_path, line_no) = resolve_span_or_unknown(span, source_map);
    format!("{file_path}:{line_no}")
}

/// Evaluates a scalar [`DataItemId`] (such as an `OCCURS DEPENDING ON` object) as an `i64` SSA value.
///
/// # Arguments
///
/// * `item_id` - Target scalar [`DataItemId`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if span resolution or scalar place evaluation fails.
fn eval_scalar_item_as_i64<'ctx, 'b, 'e: 'b>(
    item_id: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let Some(odo_item) = prog_ctx.prog.data_items.get(item_id.as_u32() as usize) else {
        return finish_ok(emit_i64(0, block, prog_ctx, state, loc), state);
    };
    let odo_place = HirPlace {
        item: odo_item.id,
        static_offset: odo_item.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: odo_item.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span,
    };
    eval_expr_as_i64(&HirExpr::Place(odo_place), block, prog_ctx, state)
}

/// Computes the C-ABI `is_fatal` code (`1` fatal, `0` non-fatal, `-1` dynamic declarative, `-2` dynamic fatal)
/// for a bounds check site.
///
/// # Arguments
///
/// * `check_mask` - Static site [`ExceptionCheckMask`].
/// * `check_bit` - Category bit (`BOUND_SUBSCRIPT`, `BOUND_ODO`, or `BOUND_REF_MOD`).
/// * `prog_ctx` - Program lowering context.
#[must_use]
const fn resolve_bound_fatal_code(
    check_mask: ExceptionCheckMask,
    check_bit: ExceptionCheckMask,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> i32 {
    if check_mask.contains(check_bit) {
        if check_mask.contains(ExceptionCheckMask::BOUND_FATAL) {
            1
        } else if prog_ctx.has_ec_declaratives {
            -1
        } else if prog_ctx.has_ec_tracking {
            -2
        } else {
            0
        }
    } else if prog_ctx.has_ec_tracking {
        if prog_ctx.has_ec_declaratives { -1 } else { -2 }
    } else {
        0
    }
}

/// Evaluates `dim.depending_on` if present, emitting `coblang_rt_check_odo` when `BOUND_ODO` is active.
///
/// # Arguments
///
/// * `dim_and_table` - `(dim, table_name)` pair for the ODO dimension.
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if ODO item evaluation or runtime check dispatch fails.
fn eval_odo_dim_checked<'ctx, 'b, 'e: 'b>(
    dim_and_table: (&HirOccursDim, &str),
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    let (dim, table_name) = dim_and_table;
    let Some(odo_id) = dim.depending_on else {
        return Ok(None);
    };
    let loc = state.loc_or_unknown(span);
    let odo_val = keep_ok(
        eval_scalar_item_as_i64(odo_id, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let check_odo = check_mask.contains(ExceptionCheckMask::BOUND_ODO);
    if check_odo || prog_ctx.has_ec_tracking {
        let base_label = format_span_file_line(span, state.source_map);
        let odo_orig = prog_ctx
            .prog
            .data_items
            .get(odo_id.as_u32() as usize)
            .and_then(|it| it.name)
            .and_then(|sym| state.interner.resolve_original(sym).ok())
            .unwrap_or("?");
        let site_text = format!("{base_label}\t{odo_orig}\t{table_name}");
        let (loc_ptr, loc_len) =
            emit_const_slice(site_text.as_bytes(), block, prog_ctx, state, loc);
        let min_v = emit_i64(i64::from(dim.min), block, prog_ctx, state, loc);
        let max_v = emit_i64(i64::from(dim.max), block, prog_ctx, state, loc);
        let is_fatal = emit_i32(
            resolve_bound_fatal_code(check_mask, ExceptionCheckMask::BOUND_ODO, prog_ctx),
            block,
            prog_ctx,
            state,
            loc,
        );
        if prog_ctx.has_ec_tracking {
            crate::lower_m13::emit_arm_stmt_location("", span, block, prog_ctx, state, loc);
        }
        let _ignored = emit_rt_call(
            RtDispatchTarget::CheckOdo,
            &[odo_val, min_v, max_v, is_fatal, loc_ptr, loc_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok(Some(odo_val), state)
}

/// Clamps `val` into `[0, max_u32]` as an `i64` SSA value so dynamic length calculations never underflow or overflow.
///
/// # Arguments
///
/// * `val` - Raw `i64` count value.
/// * `max_u32` - Upper bound.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn clamp_count_i64<'ctx, 'b, 'e: 'b>(
    val: Value<'ctx, 'b>,
    max_u32: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let max64 = emit_i64(i64::from(max_u32), block, prog_ctx, state, loc);
    let is_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, val, z64, loc),
        prog_ctx.fallback_val,
    );
    let non_neg = append_val(
        block,
        arith::select(is_neg, z64, val, loc),
        prog_ctx.fallback_val,
    );
    let is_over = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, non_neg, max64, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::select(is_over, max64, non_neg, loc),
        prog_ctx.fallback_val,
    )
}

/// Lowers `place.subscripts`, emitting `EC-BOUND-ODO` / `EC-BOUND-SUBSCRIPT` checks and dynamic `ODOSLIDE` strides when active.
///
/// # Arguments
///
/// * `place` - Subscripted [`HirPlace`].
/// * `hir_item` - Resolved [`HirDataItem`] if available.
/// * `base_ptr` - Base storage pointer before subscripting.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if subscript expression evaluation, bounds checking, or `cobol.subscript` construction fails.
fn lower_place_subscripts<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    hir_item: Option<&HirDataItem>,
    base_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let mut idx_vals = Vec::with_capacity(place.subscripts.len());
    let mut strides = Vec::with_capacity(place.subscripts.len());
    let mut last_odo_val: Option<Value<'ctx, 'b>> = None;
    let check_sub = place
        .check_mask
        .contains(ExceptionCheckMask::BOUND_SUBSCRIPT);
    let dyn_ec_sub = prog_ctx.has_ec_tracking;
    if !check_sub
        && !dyn_ec_sub
        && prog_ctx.prog.odo_slide != HirOdoSlideMode::SlideOffsets
        && !item_has_active_odo_dim(hir_item, place.subscripts.len())
    {
        return lower_static_unchecked_subscripts(place, base_ptr, block, prog_ctx, state, loc);
    }
    let item_orig = hir_item
        .and_then(|it| it.name)
        .and_then(|sym| state.interner.resolve_original(sym).ok())
        .unwrap_or("?");
    let diag_span = prog_ctx
        .cond_stmt_span
        .get()
        .filter(|s| s.file_id == place.span.file_id)
        .unwrap_or(place.span);
    let base_label_opt = if check_sub || dyn_ec_sub {
        Some(format_span_file_line(diag_span, state.source_map))
    } else {
        None
    };
    let is_fatal = emit_i32(
        resolve_bound_fatal_code(
            place.check_mask,
            ExceptionCheckMask::BOUND_SUBSCRIPT,
            prog_ctx,
        ),
        block,
        prog_ctx,
        state,
        loc,
    );

    for (dim_idx, (sub_expr, stride)) in place.subscripts.iter().enumerate() {
        let mut idx_val = eval_expr_as_i64_ok(sub_expr, block, prog_ctx, state);
        if let Some(dim) = hir_item.and_then(|it| it.dimensions.get(dim_idx)) {
            let (checked_idx, odo_opt) = lower_checked_place_dim(
                (dim, item_orig, base_label_opt.as_deref()),
                idx_val,
                is_fatal,
                (place, diag_span, loc),
                block,
                prog_ctx,
                state,
            );
            idx_val = checked_idx;
            if odo_opt.is_some() {
                last_odo_val = odo_opt;
            }
        }
        idx_vals.push(idx_val);
        strides.push(i32::try_from(*stride).unwrap_or(i32::MAX));
    }

    if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets
        && let Some(slid_ptr) = keep_ok(
            try_lower_slide_subscripts(
                hir_item, &idx_vals, base_ptr, place.span, block, prog_ctx, state,
            ),
            None,
            state,
        )
    {
        return Ok(slid_ptr);
    }

    let bounds_mode = if check_sub {
        BoundsCheckMode::Checked
    } else {
        BoundsCheckMode::Unchecked
    };
    let sub_op = crate::ops::unwrap_built_op(
        CobolSubscriptOp {
            base_ptr,
            indices: &idx_vals,
            strides: &strides,
            odo_limit: last_odo_val,
            bounds_mode,
        }
        .build(state.ctx, loc),
        loc,
    );
    finish_ok(append_val(block, sub_op, prog_ctx.fallback_val), state)
}

/// Evaluates one `OCCURS` dimension's ODO upper bound and optional `EC-BOUND-SUBSCRIPT` check.
///
/// # Arguments
///
/// * `dim_meta` - `(dim, item_orig, base_label_opt)` tuple.
/// * `idx_val` - Raw 1-based subscript `i64` SSA value.
/// * `is_fatal` - Fatal check flag (`i32`).
/// * `site` - `(place, diag_span, loc)` tuple.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn lower_checked_place_dim<'ctx, 'b, 'e: 'b>(
    dim_meta: (&HirOccursDim, &str, Option<&str>),
    mut idx_val: Value<'ctx, 'b>,
    is_fatal: Value<'ctx, 'b>,
    site: (&HirPlace, SourceSpan, Location<'ctx>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> (Value<'ctx, 'b>, Option<Value<'ctx, 'b>>) {
    let (dim, item_orig, base_label_opt) = dim_meta;
    let (place, diag_span, loc) = site;
    let max_static_only = place
        .check_mask
        .contains(ExceptionCheckMask::SUBSCRIPT_MAX_STATIC);
    let odo_opt = keep_ok(
        eval_odo_dim_checked(
            (dim, item_orig),
            place.check_mask,
            diag_span,
            block,
            prog_ctx,
            state,
        ),
        None,
        state,
    );
    if let Some(base_label) = base_label_opt {
        let sub_odo_opt = if max_static_only { None } else { odo_opt };
        let site_label = if sub_odo_opt.is_some() {
            format!("{base_label}\t{item_orig}\todo")
        } else {
            format!("{base_label}\t{item_orig}")
        };
        let (loc_ptr, loc_len) =
            emit_const_slice(site_label.as_bytes(), block, prog_ctx, state, loc);
        idx_val = keep_ok(
            emit_checked_subscript_dim(
                (idx_val, dim.max, sub_odo_opt),
                (is_fatal, loc_ptr, loc_len, place.span),
                block,
                prog_ctx,
                state,
                loc,
            ),
            prog_ctx.fallback_val,
            state,
        );
    }
    (idx_val, odo_opt)
}

/// Returns `true` if any of the first `sub_cnt` dimensions of `hir_item` specifies `OCCURS DEPENDING ON`.
///
/// # Arguments
///
/// * `hir_item` - Resolved [`HirDataItem`], if available.
/// * `sub_cnt` - Number of subscripts on the access site.
fn item_has_active_odo_dim(hir_item: Option<&HirDataItem>, sub_cnt: usize) -> bool {
    hir_item.is_some_and(|it| {
        it.dimensions
            .iter()
            .take(sub_cnt)
            .any(|d| d.depending_on.is_some())
    })
}

/// Lowers static-stride `OCCURS` subscripts directly to folded constant offsets and `llvm.getelementptr`
/// when neither `DEPENDING ON`, `ODOSLIDE`, nor `EC-BOUND-SUBSCRIPT` checks are active.
///
/// # Arguments
///
/// * `place` - Subscripted [`HirPlace`].
/// * `base_ptr` - Base storage pointer before subscripting.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if dynamic subscript evaluation fails.
fn lower_static_unchecked_subscripts<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    base_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let mut const_byte_off: i64 = 0;
    let mut dyn_byte_off: Option<Value<'ctx, 'b>> = None;
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);

    for (sub_expr, stride) in &place.subscripts {
        let stride_i64 = i64::from(*stride);
        if let Some(c_idx) = try_const_unscaled_i64(sub_expr, state.interner) {
            const_byte_off =
                const_byte_off.wrapping_add(c_idx.wrapping_sub(1).wrapping_mul(stride_i64));
        } else {
            let idx_val = eval_expr_as_i64_ok(sub_expr, block, prog_ctx, state);
            let zb = append_val(
                block,
                arith::subi(idx_val, one_64, loc),
                prog_ctx.fallback_val,
            );
            let scaled = if stride_i64 == 1 {
                zb
            } else {
                let s64 = emit_i64(stride_i64, block, prog_ctx, state, loc);
                append_val(block, arith::muli(zb, s64, loc), prog_ctx.fallback_val)
            };
            dyn_byte_off = Some(dyn_byte_off.map_or(scaled, |prev| {
                append_val(block, arith::addi(prev, scaled, loc), prog_ctx.fallback_val)
            }));
        }
    }

    let total_off = match (dyn_byte_off, const_byte_off) {
        (None, 0) => return Ok(base_ptr),
        (None, c_off) => emit_i64(c_off, block, prog_ctx, state, loc),
        (Some(d_off), 0) => d_off,
        (Some(d_off), c_off) => {
            let c_val = emit_i64(c_off, block, prog_ctx, state, loc);
            append_val(block, arith::addi(d_off, c_val, loc), prog_ctx.fallback_val)
        }
    };
    let raw = state.ctx.raw();
    let i8_ty = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let gep = llvm::get_element_ptr_dynamic(raw, base_ptr, &[total_off], i8_ty, ptr_ty, loc);
    finish_ok(append_val(block, gep, prog_ctx.fallback_val), state)
}

/// Extracts a compile-time unscaled `i64` constant from `expr` (`ZERO` or scale-`0` decimal literal).
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `interner` - Symbol interner resolving decimal text.
#[must_use]
fn try_const_unscaled_i64(expr: &HirExpr, interner: &SymbolInterner) -> Option<i64> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            ..
        } => Some(0),
        HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, sign },
            ..
        } if scale.get() == 0 => {
            let trimmed = interner.resolve_original(*text).unwrap_or("").trim();
            let is_neg = *sign == coblang_hir::HirDecimalSign::Negative || trimmed.starts_with('-');
            let mag = trimmed.trim_start_matches(['+', '-']).parse::<i64>().ok()?;
            Some(if is_neg { -mag } else { mag })
        }
        _ => None,
    }
}

/// Lowers dynamic `ODOSLIDE` subscript strides when an ancestor dimension owns a dynamic ODO group.
///
/// # Arguments
///
/// * `item_opt` - Subscripted [`HirDataItem`], if resolved.
/// * `idx_vals` - Evaluated 1-based `i64` subscript values.
/// * `base_ptr` - Base storage pointer.
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if dynamic element stride calculation fails.
fn try_lower_slide_subscripts<'ctx, 'b, 'e: 'b>(
    item_opt: Option<&HirDataItem>,
    idx_vals: &[Value<'ctx, 'b>],
    base_ptr: Value<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    let dim_owners =
        item_opt.map_or_default(|it| collect_dimension_owner_items(it, &prog_ctx.prog.data_items));
    if !dim_owners.iter().any(|owner| {
        matches!(
            owner.ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
    }) {
        return Ok(None);
    }
    let loc = state.loc_or_unknown(span);
    let raw = state.ctx.raw();
    let i8_ty = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let mut cur_ptr = base_ptr;
    for (idx_val, owner) in idx_vals.iter().copied().zip(dim_owners.iter().copied()) {
        let dyn_stride = keep_ok(
            compute_dynamic_elem_len(
                owner,
                ExceptionCheckMask::NONE,
                span,
                block,
                prog_ctx,
                state,
            ),
            prog_ctx.fallback_val,
            state,
        );
        let zero_based = append_val(
            block,
            arith::subi(idx_val, one64, loc),
            prog_ctx.fallback_val,
        );
        let byte_delta = append_val(
            block,
            arith::muli(zero_based, dyn_stride, loc),
            prog_ctx.fallback_val,
        );
        let gep = llvm::get_element_ptr_dynamic(raw, cur_ptr, &[byte_delta], i8_ty, ptr_ty, loc);
        cur_ptr = append_val(block, gep, prog_ctx.fallback_val);
    }
    finish_ok(Some(cur_ptr), state)
}

/// Collects the ordered [`HirDataItem`] owners for each dimension inherited by `item` (outermost to innermost).
///
/// # Arguments
///
/// * `item` - Subscripted [`HirDataItem`].
/// * `all_items` - Program data item table.
fn collect_dimension_owner_items<'a>(
    item: &'a HirDataItem,
    all_items: &'a [HirDataItem],
) -> Vec<&'a HirDataItem> {
    let mut chain = Vec::new();
    let mut cur_opt = Some(item);
    for _ in 0..all_items.len() {
        let Some(cur) = cur_opt else {
            break;
        };
        chain.push(cur);
        cur_opt = cur
            .parent
            .and_then(|pid| all_items.get(pid.as_u32() as usize));
    }
    chain.reverse();
    let mut owners = Vec::with_capacity(item.dimensions.len());
    let mut prev_depth = 0_usize;
    for anc in chain {
        if anc.dimensions.len() > prev_depth {
            for _ in prev_depth..anc.dimensions.len() {
                owners.push(anc);
            }
            prev_depth = anc.dimensions.len();
        }
    }
    owners
}

/// Collects direct primary (non-`REDEFINES`, non-`66`/`78`/`88`) children of `group_id`.
///
/// # Arguments
///
/// * `group_id` - Parent group [`DataItemId`].
/// * `all_items` - Program data item table.
fn direct_primary_children(group_id: DataItemId, all_items: &[HirDataItem]) -> Vec<&HirDataItem> {
    let start_idx = (group_id.as_u32() as usize).saturating_add(1);
    let mut out = Vec::new();
    for cand in all_items.get(start_idx..).unwrap_or(&[]) {
        if matches!(
            cand.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) || (cand.level == LevelNumber::Independent77 && cand.ty == HirType::Index)
        {
            continue;
        }
        if cand.parent == Some(group_id) {
            if cand.redefines.is_none() {
                out.push(cand);
            }
        } else if matches!(
            cand.level,
            LevelNumber::Hierarchy(1) | LevelNumber::Independent77
        ) {
            break;
        }
    }
    out
}

/// Computes the active runtime byte length of a single occurrence of `item` (handling nested ODO and `odoslide`).
///
/// # Arguments
///
/// * `item` - Target [`HirDataItem`].
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if span resolution or subordinate ODO span evaluation fails.
fn compute_dynamic_elem_len<'ctx, 'b, 'e: 'b>(
    item: &HirDataItem,
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    if !matches!(
        item.ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) {
        return Ok(emit_i64(
            i64::from(
                item.ty
                    .static_byte_size_for_target(state.pointer_width)
                    .max(1),
            ),
            block,
            prog_ctx,
            state,
            loc,
        ));
    }
    let children = direct_primary_children(item.id, &prog_ctx.prog.data_items);
    let Some(last_child) = children.last().copied() else {
        return Ok(emit_i64(
            i64::from(
                item.ty
                    .static_byte_size_for_target(state.pointer_width)
                    .max(1),
            ),
            block,
            prog_ctx,
            state,
            loc,
        ));
    };

    if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets {
        let mut acc = emit_i64(0, block, prog_ctx, state, loc);
        let mut prev_static_end = item.byte_offset.as_u32();
        for child in children {
            let slack = child.byte_offset.as_u32().saturating_sub(prev_static_end);
            if slack > 0 {
                let sv = emit_i64(i64::from(slack), block, prog_ctx, state, loc);
                acc = append_val(block, arith::addi(acc, sv, loc), prog_ctx.fallback_val);
            }
            let c_bytes = keep_ok(
                compute_child_active_span(
                    child,
                    item.dimensions.len(),
                    check_mask,
                    span,
                    block,
                    prog_ctx,
                    state,
                ),
                prog_ctx.fallback_val,
                state,
            );
            acc = append_val(block, arith::addi(acc, c_bytes, loc), prog_ctx.fallback_val);
            prev_static_end = child
                .byte_offset
                .as_u32()
                .saturating_add(child.total_byte_size);
        }
        return Ok(acc);
    }

    let prefix = i64::from(
        last_child
            .byte_offset
            .as_u32()
            .saturating_sub(item.byte_offset.as_u32()),
    );
    let tail_bytes = keep_ok(
        compute_child_active_span(
            last_child,
            item.dimensions.len(),
            check_mask,
            span,
            block,
            prog_ctx,
            state,
        ),
        prog_ctx.fallback_val,
        state,
    );
    if prefix == 0 {
        Ok(tail_bytes)
    } else {
        let pv = emit_i64(prefix, block, prog_ctx, state, loc);
        finish_ok(
            append_val(
                block,
                arith::addi(pv, tail_bytes, loc),
                prog_ctx.fallback_val,
            ),
            state,
        )
    }
}

/// Computes the active byte span contributed by direct child `child` inside a parent of depth `parent_dim_depth`.
///
/// # Arguments
///
/// * `child` - Direct child [`HirDataItem`].
/// * `parent_dim_depth` - Dimension count inherited from parent.
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if child element length or ODO count evaluation fails.
fn compute_child_active_span<'ctx, 'b, 'e: 'b>(
    child: &HirDataItem,
    parent_dim_depth: usize,
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let elem_len = keep_ok(
        compute_dynamic_elem_len(child, check_mask, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    _ = check_mask;
    if let Some(own_dim) = child
        .dimensions
        .last()
        .filter(|_| child.dimensions.len() > parent_dim_depth)
    {
        let child_orig = child
            .name
            .and_then(|sym| state.interner.resolve_original(sym).ok())
            .unwrap_or("?");
        let cnt_val = keep_ok(
            eval_odo_dim_checked(
                (own_dim, child_orig),
                ExceptionCheckMask::NONE,
                span,
                block,
                prog_ctx,
                state,
            ),
            None,
            state,
        )
        .map_or_else(
            || emit_i64(i64::from(own_dim.max), block, prog_ctx, state, loc),
            |raw_odo| clamp_count_i64(raw_odo, own_dim.max, block, prog_ctx, state, loc),
        );
        if prog_ctx.prog.odo_slide == HirOdoSlideMode::FixedOffsets
            && matches!(
                child.ty,
                HirType::Group {
                    odo_presence: DynamicOdoPresence::HasDynamicOdo,
                    ..
                }
            )
        {
            let raw = state.ctx.raw();
            let z64 = emit_i64(0, block, prog_ctx, state, loc);
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let stride64 = emit_i64(
                i64::from(own_dim.element_byte_stride),
                block,
                prog_ctx,
                state,
                loc,
            );
            let is_zero = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Sle, cnt_val, z64, loc),
                prog_ctx.fallback_val,
            );
            let cnt_minus_one = append_val(
                block,
                arith::subi(cnt_val, one64, loc),
                prog_ctx.fallback_val,
            );
            let prev_bytes = append_val(
                block,
                arith::muli(cnt_minus_one, stride64, loc),
                prog_ctx.fallback_val,
            );
            let non_zero_span = append_val(
                block,
                arith::addi(prev_bytes, elem_len, loc),
                prog_ctx.fallback_val,
            );
            return Ok(append_val(
                block,
                arith::select(is_zero, z64, non_zero_span, loc),
                prog_ctx.fallback_val,
            ));
        }
        return Ok(append_val(
            block,
            arith::muli(cnt_val, elem_len, loc),
            prog_ctx.fallback_val,
        ));
    }
    finish_ok(elem_len, state)
}

/// Computes the signed byte delta (`<= 0`) caused by preceding `OCCURS DEPENDING ON` siblings under `ODOSLIDE`.
///
/// # Arguments
///
/// * `item_opt` - Target [`HirDataItem`], if resolved.
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if sibling active byte span evaluation fails.
fn compute_slide_offset_delta<'ctx, 'b, 'e: 'b>(
    item_opt: Option<&HirDataItem>,
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    let loc = state.loc_or_unknown(span);
    let mut delta_opt: Option<Value<'ctx, 'b>> = None;
    let mut cur_opt = item_opt;
    for _ in 0..prog_ctx.prog.data_items.len() {
        let Some((cur, parent_id, parent_item)) = cur_opt.and_then(|c| {
            c.parent.and_then(|pid| {
                prog_ctx
                    .prog
                    .data_items
                    .get(pid.as_u32() as usize)
                    .map(|p| (c, pid, p))
            })
        }) else {
            break;
        };
        for sib in direct_primary_children(parent_id, &prog_ctx.prog.data_items) {
            if sib.id.as_u32() >= cur.id.as_u32() {
                break;
            }
            let sib_has_odo = matches!(
                sib.ty,
                HirType::Group {
                    odo_presence: DynamicOdoPresence::HasDynamicOdo,
                    ..
                }
            ) || sib
                .dimensions
                .get(parent_item.dimensions.len()..)
                .unwrap_or(&[])
                .iter()
                .any(|d| d.depending_on.is_some());
            if sib_has_odo {
                let active_bytes = keep_ok(
                    compute_child_active_span(
                        sib,
                        parent_item.dimensions.len(),
                        check_mask,
                        span,
                        block,
                        prog_ctx,
                        state,
                    ),
                    prog_ctx.fallback_val,
                    state,
                );
                let max_bytes =
                    emit_i64(i64::from(sib.total_byte_size), block, prog_ctx, state, loc);
                let diff = append_val(
                    block,
                    arith::subi(active_bytes, max_bytes, loc),
                    prog_ctx.fallback_val,
                );
                delta_opt = Some(delta_opt.map_or(diff, |prev| {
                    append_val(block, arith::addi(prev, diff, loc), prog_ctx.fallback_val)
                }));
            }
        }
        cur_opt = Some(parent_item);
    }
    finish_ok(delta_opt, state)
}

/// Lowers a contiguous slice of [`HirStmt`]s within a single basic block, maintaining a
/// [`FastDecimalBlockCache`] (`LastStoredFastDecimal`) across adjacent fast decimal statements.
///
/// # Arguments
///
/// * `stmts` - Sequential statements inside `block`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering any statement in `stmts` fails.
pub(crate) fn lower_stmt_slice<'ctx, 'b, 'e: 'b>(
    stmts: &[HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mut bb_cache = FastDecimalBlockCache::new();
    for st in stmts {
        lower_stmt_with_cache(st, &mut bb_cache, block, prog_ctx, state)?;
    }
    finish_ok((), state)
}

/// Dispatches lowering for a single [`HirStmt`] without cross-statement SSA caching.
///
/// # Arguments
///
/// * `stmt` - Statement node to lower.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering `stmt` fails.
pub(crate) fn lower_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mut bb_cache = FastDecimalBlockCache::new();
    lower_stmt_with_cache(stmt, &mut bb_cache, block, prog_ctx, state)
}

/// Dispatches lowering for a single [`HirStmt`] using the active [`FastDecimalBlockCache`].
///
/// # Arguments
///
/// * `stmt` - Statement node to lower.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering `stmt` fails.
fn lower_stmt_with_cache<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    if !matches!(
        stmt,
        HirStmt::Move { .. } | HirStmt::AssignArith { .. } | HirStmt::If { .. }
    ) {
        bb_cache.clear();
    }
    match stmt {
        HirStmt::Move { src, dst, span } => {
            lower_move(src, dst, *span, bb_cache, block, prog_ctx, state)
        }
        HirStmt::AssignArith {
            targets: t,
            expr: e,
            on_size_error: se,
            not_on_size_error: nse,
            span: sp,
        } => lower_assign_arith((t, e, *sp), (se, nse), bb_cache, block, prog_ctx, state),
        HirStmt::DivideRemainder(spec) => lower_divide_remainder(spec, block, prog_ctx, state),
        HirStmt::Initialize {
            targets: t,
            filler: f,
            value_mode: vm,
            replacements: reps,
            span: sp,
        } => lower_initialize((t, *f, *vm, *sp), reps, block, prog_ctx, state),
        HirStmt::Display {
            operands: ops,
            device: dev,
            advancing: adv,
            span: sp,
        } => lower_display(ops, (*dev, *adv, *sp), (&[], &[]), block, prog_ctx, state),
        HirStmt::DisplayGuarded {
            operands: ops,
            device: dev,
            advancing: adv,
            on_exception: on_ex,
            not_on_exception: not_ex,
            span: sp,
        } => lower_display(
            ops,
            (*dev, *adv, *sp),
            (on_ex, not_ex),
            block,
            prog_ctx,
            state,
        ),
        HirStmt::If {
            cond,
            then_body,
            else_body,
            span,
        } => lower_if(
            &IfStmtSpec {
                cond,
                then_body,
                else_body,
                span: *span,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
        ),
        HirStmt::Sentence { body, span } => {
            lower_sentence_stmt(body, *span, block, prog_ctx, state)
        }
        HirStmt::PerformRange {
            start_proc: s,
            end_proc: e,
            span,
        } => lower_perform_range(s.as_u32(), e.as_u32(), *span, block, prog_ctx, state),
        HirStmt::Loop {
            kind: k,
            test_before: tb,
            until: u,
            body: b,
            cycle_step: cs,
            span: sp,
        } => lower_loop_stmt((*k, *tb, *sp), u, (b, cs), block, prog_ctx, state),
        HirStmt::FlowExit { kind, span } => {
            lower_flow_exit_stmt(*kind, *span, block, prog_ctx, state)
        }
        HirStmt::Alter { pairs, span } => lower_alter_stmt(pairs, *span, block, state),
        HirStmt::SetSwitch {
            switch_index: idx,
            state: sw,
            span,
        } => lower_set_switch_stmt(*idx, *sw, *span, block, prog_ctx, state),
        HirStmt::Return { mode, code, span } => {
            lower_return(*mode, code.as_ref(), *span, block, prog_ctx, state)
        }
        HirStmt::Jump {
            targets: t,
            depending_on: dep,
            span: sp,
        } => lower_jump_stmt((t, dep.as_ref(), *sp), block, prog_ctx, state),
        _ => lower_m10_or_m11_stmt(stmt, block, prog_ctx, state),
    }
}

/// Dispatches `CALL`/`CANCEL`, table `SORT`, Communications Module, M10 string/environment, and M11 pointer verbs.
///
/// # Arguments
///
/// * `stmt` - HIR statement variant.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns `CoblangError` if lowering the statement fails.
fn lower_m10_or_m11_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    use crate::lower_m10::{
        lower_accept_stmt, lower_display_env_stmt, lower_inspect_stmt, lower_string_stmt,
        lower_unstring_stmt,
    };
    match stmt {
        HirStmt::Call(spec) => crate::lower_m11::lower_m11_call_stmt(spec, block, prog_ctx, state),
        HirStmt::Cancel { targets, span } => {
            crate::lower_m11::lower_m11_cancel_stmt(targets, *span, block, prog_ctx, state)
        }
        HirStmt::SortTable(spec) => lower_sort_table_stmt(spec, block, prog_ctx, state),
        HirStmt::Comm(spec) => crate::lower_comm::lower_comm_stmt(spec, block, prog_ctx, state),
        HirStmt::DisplayEnv {
            operands: ops,
            target: tgt,
            span: sp,
        } => lower_display_env_stmt(ops, *tgt, *sp, block, prog_ctx, state),
        HirStmt::Accept(spec) => lower_accept_stmt(spec, block, prog_ctx, state),
        HirStmt::StringVerb(spec) => lower_string_stmt(spec, block, prog_ctx, state),
        HirStmt::Unstring(spec) => lower_unstring_stmt(spec, block, prog_ctx, state),
        HirStmt::Inspect(spec) => lower_inspect_stmt(spec, block, prog_ctx, state),
        HirStmt::SetPointer(spec) => {
            crate::lower_m11::lower_set_pointer_stmt(spec, block, prog_ctx, state)
        }
        HirStmt::Allocate(spec) => {
            crate::lower_m11::lower_allocate_stmt(spec, block, prog_ctx, state)
        }
        HirStmt::Free { targets, span } => {
            crate::lower_m11::lower_free_stmt(targets, *span, block, prog_ctx, state)
        }
        _ => lower_file_or_milestone_stmt(stmt, block, prog_ctx, state),
    }
}

/// Dispatches M13–M20 file I/O, sort/merge, report, screen, XML/JSON/OO, and exception statements.
///
/// # Arguments
///
/// * `stmt` - HIR statement variant.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if subsystem statement lowering fails or encounters an unimplemented verb.
fn lower_file_or_milestone_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match stmt {
        HirStmt::FileOpen(spec) => crate::lower_m14::lower_file_open(spec, block, prog_ctx, state),
        HirStmt::FileClose(spec) => {
            crate::lower_m14::lower_file_close(spec, block, prog_ctx, state)
        }
        HirStmt::FileRead(spec) => crate::lower_m14::lower_file_read(spec, block, prog_ctx, state),
        HirStmt::FileWrite(spec) => {
            crate::lower_m14::lower_file_write(spec, block, prog_ctx, state)
        }
        HirStmt::FileRewrite(spec) => {
            crate::lower_m14::lower_file_rewrite(spec, block, prog_ctx, state)
        }
        HirStmt::FileDelete(spec) => {
            crate::lower_m14::lower_file_delete(spec, block, prog_ctx, state)
        }
        HirStmt::FileDeletePhysical(spec) => {
            crate::lower_m14::lower_file_delete_physical(spec, block, prog_ctx, state)
        }
        HirStmt::FileStart(spec) => {
            crate::lower_m14::lower_file_start(spec, block, prog_ctx, state)
        }
        HirStmt::FileUnlock(spec) => {
            crate::lower_m14::lower_file_unlock(spec, block, prog_ctx, state)
        }
        HirStmt::SortFile(spec) => crate::lower_m16::lower_sort_file(spec, block, prog_ctx, state),
        HirStmt::MergeFile(spec) => {
            crate::lower_m16::lower_merge_file(spec, block, prog_ctx, state)
        }
        HirStmt::ReleaseRecord(spec) => {
            crate::lower_m16::lower_release_record(spec, block, prog_ctx, state)
        }
        HirStmt::ReturnRecord(spec) => {
            crate::lower_m16::lower_return_record(spec, block, prog_ctx, state)
        }
        HirStmt::M18(m18) => crate::lower_m18::lower_m18_stmt(m18, block, prog_ctx, state),
        HirStmt::M19(m19) => crate::lower_m19::lower_m19_stmt(m19, block, prog_ctx, state),
        HirStmt::M20(m20) => crate::lower_m20::lower_m20_stmt(m20, block, prog_ctx, state),
        HirStmt::SetTurn(spec) => {
            crate::lower_m13::lower_set_turn_stmt(spec, block, prog_ctx, state)
        }
        HirStmt::SetLastExceptionOff { span } => {
            crate::lower_m13::lower_set_last_exception_off(*span, block, prog_ctx, state)
        }
        HirStmt::CheckException(spec) => {
            let m13_unit = state.m13_units.get(&prog_ctx.prog.id).copied();
            crate::lower_m13::lower_check_exception_stmt(spec, m13_unit, block, prog_ctx, state)
        }
        HirStmt::DebugTrace(spec) => {
            let m13_unit = state.m13_units.get(&prog_ctx.prog.id).copied();
            crate::lower_m13::lower_debug_trace_stmt(spec, m13_unit, block, prog_ctx, state)
        }
        HirStmt::Raise(r) => crate::lower_m13::lower_raise_stmt(r, block, prog_ctx, state),
        HirStmt::Resume(r) => crate::lower_m13::lower_resume_stmt(r, block, prog_ctx, state),
        HirStmt::HighLevelOp { verb, span, .. } => lower_unimpl_high_op(*verb, *span, state),
        _ => finish_ok((), state),
    }
}

/// Lowers `HirStmt::SortTable` into `cobol.rt_dispatch` calling `@coblang_rt_sort_table`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirSortTableSpec`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if table view lowering, ODO checking, or `SortTable` dispatch fails.
fn lower_sort_table_stmt<'ctx, 'b, 'e: 'b>(
    spec: &HirSortTableSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let pv = lower_place_view_ok(&spec.table, block, prog_ctx, state);
    let hir_item = prog_ctx
        .prog
        .data_items
        .get(spec.table.item.as_u32() as usize);
    if let Some(own_dim) = hir_item.and_then(|it| it.dimensions.last()) {
        let tbl_orig = hir_item
            .and_then(|it| it.name)
            .and_then(|sym| state.interner.resolve_original(sym).ok())
            .unwrap_or("?");
        let _ignored = keep_ok(
            eval_odo_dim_checked(
                (own_dim, tbl_orig),
                spec.table.check_mask,
                spec.span,
                block,
                prog_ctx,
                state,
            ),
            None,
            state,
        );
    }
    let count_val = if let Some(odo_id) = spec.count_odo {
        let raw_odo = keep_ok(
            eval_scalar_item_as_i64(odo_id, spec.span, block, prog_ctx, state),
            prog_ctx.fallback_val,
            state,
        );
        clamp_count_i64(raw_odo, spec.max_count, block, prog_ctx, state, loc)
    } else {
        emit_i64(i64::from(spec.max_count), block, prog_ctx, state, loc)
    };
    let buf_cap = i64::from(spec.max_count).saturating_mul(i64::from(spec.stride.max(1)));
    let buf_cap_val = emit_i64(buf_cap, block, prog_ctx, state, loc);
    let plan_bytes = build_serialized_table_sort_plan(spec, prog_ctx.prog);
    let (plan_ptr, plan_len) = emit_const_slice(&plan_bytes, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::SortTable,
        &[pv.ptr, buf_cap_val, count_val, plan_ptr, plan_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Returns [`CoblangError::UnimplementedFeature`] for an unlowered [`HirStmt::HighLevelOp`].
///
/// # Arguments
///
/// * `verb` - Interned verb symbol.
/// * `span` - Statement source span.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Always returns [`CoblangError::UnimplementedFeature`] tagged for `verb`.
fn lower_unimpl_high_op(
    verb: coblang_common::SymbolId,
    span: SourceSpan,
    state: &ModuleLowerState<'_, '_>,
) -> Result<()> {
    let vname = state.interner.resolve_canonical(verb).unwrap_or("HIGH-OP");
    Err(unimpl(
        classify_high_op_tag(vname),
        format!("verb `{vname}`"),
        state.source_map,
        span,
    ))
}

/// Emits a `CobolPerformRangeOp` invoking paragraph indices `start_proc..=end_proc`.
///
/// # Arguments
///
/// * `start_proc` - First procedure index in range.
/// * `end_proc` - Inclusive last procedure index in range.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `cobol.perform_range` or debug/segment helper emission fails.
fn lower_perform_range<'ctx, 'b, 'e: 'b>(
    start_proc: u32,
    end_proc: u32,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    if state
        .m13_units
        .get(&prog_ctx.prog.id)
        .is_some_and(|u| u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode)
    {
        let one_32 = emit_i32(1, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[one_32],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc,
            end_proc,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    if has_independent_segment_alter(prog_ctx.prog, prog_ctx.alterable_procs) {
        let origin_seg = match prog_ctx.body_ctx {
            BodyExecContext::Paragraph { pid, .. } => prog_ctx
                .prog
                .procedures
                .get(pid as usize)
                .map_or(0, |p| p.segment_priority),
            BodyExecContext::ProgramEntry | BodyExecContext::EntryHelper => 0,
        };
        let target_seg = prog_ctx
            .prog
            .procedures
            .get(start_proc as usize)
            .map_or(0, |p| p.segment_priority);
        if origin_seg < 50 || target_seg < prog_ctx.prog.segment_limit {
            let seg_sym = format!("__cobol_active_seg_{}", prog_ctx.canon_sym);
            let seg_ptr = emit_storage_ptr(&seg_sym, 0, 4, block, prog_ctx, state, loc);
            let seg_val = emit_i32(i32::from(origin_seg), block, prog_ctx, state, loc);
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                seg_val,
                seg_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
    }
    finish_ok((), state)
}

/// Lowers structured `PERFORM` loops (`TIMES`, `UNTIL`, `VARYING ... AFTER ...`) into `CobolLoopOp`.
///
/// # Arguments
///
/// * `modes` - `(HirLoopKind, HirLoopTest, SourceSpan)` loop tier, test placement, and span.
/// * `until` - Termination condition.
/// * `slices` - `(body, cycle_step)` statement slices.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if condition, body, step, or `cobol.loop` construction fails.
fn lower_loop_stmt<'ctx, 'b, 'e: 'b>(
    modes: (HirLoopKind, HirLoopTest, SourceSpan),
    until: &HirCondition,
    slices: (&[HirStmt], &[HirStmt]),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (kind, test_before, span) = modes;
    let (body, cycle_step) = slices;
    let loc = state.loc_or_unknown(span);
    let hoisted_owner =
        setup_hoisted_loop_decimals(until, body, cycle_step, block, prog_ctx, state, loc);

    let cond_region = Region::new();
    let cond_blk = cond_region.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    let cond_val = keep_ok(
        lower_condition(until, span, &cond_blk, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let _ignored = cond_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp {
            value: Some(cond_val),
        }
        .build(state.ctx, loc),
        loc,
    ));

    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    lower_stmt_slice_ok(body, &body_blk, prog_ctx, state);
    let _ignored = body_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let step_region = Region::new();
    let step_blk = step_region.append_block(Block::new(&[]));
    state.last_emitted_stmt_trace = None;
    lower_stmt_slice_ok(cycle_step, &step_blk, prog_ctx, state);
    state.last_emitted_stmt_trace = None;
    let _ignored = step_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));

    let loop_kind = match kind {
        HirLoopKind::UserPerform => "user_perform",
        HirLoopKind::InternalAfterTier => "after_tier",
    };
    let test_pos = match test_before {
        HirLoopTest::Before => "before",
        HirLoopTest::After => "after",
    };
    let op = crate::ops::unwrap_built_op(
        CobolLoopOp {
            loop_kind,
            test_pos,
            cond_region,
            body_region,
            step_region,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    if let Some(hoisted_stores) = hoisted_owner.as_deref() {
        flush_hoisted_loop_decimals(hoisted_stores, block, prog_ctx, state, loc);
    }
    finish_ok((), state)
}

/// Captured write-back metadata for a loop-hoisted scalar `COMP-3` / `ZonedDecimal` item.
struct PendingLoopDecimalWriteback<'a, 'ctx, 'e> {
    /// Destination [`HirPlace`] packed on loop exit.
    dst_place: &'a HirPlace,
    /// Destination [`FastDecimalStoreKind`].
    dst_kind: FastDecimalStoreKind,
    /// Entry-block `alloca` holding the unpacked signed integer value.
    val_slot: Value<'ctx, 'e>,
    /// Entry-block `alloca` (`i1`) holding the physical negative sign bit (preserving `-0` on signed `ZonedDisplay`).
    neg_slot: Value<'ctx, 'e>,
    /// Entry-block `alloca` (`i1`) set to `1` whenever at least one write executed in the loop.
    dirty_slot: Value<'ctx, 'e>,
}

/// Unpacks eligible non-aliased scalar `COMP-3` / `ZonedDecimal` items into entry-block `alloca`s
/// before a pure `PERFORM` loop so LLVM `SROA` promotes loop accumulators into SSA registers.
///
/// # Arguments
///
/// * `until` - Loop termination condition.
/// * `body` - Loop body statement slice.
/// * `cycle_step` - Loop step statement slice.
/// * `block` - Enclosing pre-loop block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Loop source location.
fn setup_hoisted_loop_decimals<'a, 'ctx, 'b, 'e: 'b>(
    until: &'a HirCondition,
    body: &'a [HirStmt],
    cycle_step: &'a [HirStmt],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Option<Vec<PendingLoopDecimalWriteback<'a, 'ctx, 'e>>> {
    let eligible = prog_ctx.hoisted_loop_decimals.borrow().is_empty()
        && !prog_ctx.has_ec_tracking
        && !prog_has_arith_osvs(prog_ctx.prog, state.interner)
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC")
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_NO_FAST_COMPARE");
    if !eligible {
        return None;
    }
    let mut collector = LoopDecimalHoistCollector::default();
    let is_pure = collect_cond_fast_decimals(until, prog_ctx, state.interner, &mut collector)
        && collect_slice_fast_decimals(body, prog_ctx, state.interner, &mut collector)
        && collect_slice_fast_decimals(cycle_step, prog_ctx, state.interner, &mut collector);
    for (&id, &(pl, st_kind, sc)) in &collector.stores {
        let (lk, md) = st_kind.to_load_kind_and_digits();
        let _ignored = collector.loads.entry(id).or_insert((pl, lk, sc, md));
    }
    for pinned_id in &collector.subscript_items {
        let _ignored = collector.loads.remove(pinned_id);
        let _ignored = collector.stores.remove(pinned_id);
    }
    if !is_pure || collector.has_opaque_subscript || collector.loads.is_empty() {
        return None;
    }

    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let zero_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let mut writebacks = Vec::new();
    for (&id, &(place, lk, scale, max_digits)) in &collector.loads {
        let width = if max_digits <= 18 {
            FastNumericWidth::Bits64
        } else {
            FastNumericWidth::Bits128
        };
        let slot_ty: Type<'ctx> = IntegerType::new(raw, width.bit_width()).into();
        let val_slot = crate::lower_m11::emit_entry_seed_alloca(1, slot_ty, prog_ctx, state, loc);
        let neg_slot = crate::lower_m11::emit_entry_seed_alloca(1, i1_ty, prog_ctx, state, loc);
        let (init_val, init_neg) =
            eval_fast_decimal_load_with_sign(place, lk, width, block, prog_ctx, state, loc)
                .unwrap_or((prog_ctx.fallback_val, zero_i1));
        let _ignored = block.append_operation(llvm::store(
            raw,
            init_val,
            val_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let _ignored = block.append_operation(llvm::store(
            raw,
            init_neg,
            neg_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let d_slot = crate::lower_m11::emit_entry_seed_alloca(1, i1_ty, prog_ctx, state, loc);
        let _ignored = block.append_operation(llvm::store(
            raw,
            zero_i1,
            d_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        if let Some(&(dst_place, dst_kind, _)) = collector.stores.get(&id) {
            writebacks.push(PendingLoopDecimalWriteback {
                dst_place,
                dst_kind,
                val_slot,
                neg_slot,
                dirty_slot: d_slot,
            });
        }
        let _ignored = prog_ctx.hoisted_loop_decimals.borrow_mut().insert(
            id,
            HoistedLoopDecimalSlot {
                val_slot,
                neg_slot,
                dirty_slot: d_slot,
                width,
                scale,
            },
        );
    }
    Some(writebacks)
}

/// Clears active loop-hoisted decimal slots and packs dirty modified scalars back to storage on loop exit.
///
/// # Arguments
///
/// * `writebacks` - Dirty-tracked scalar writebacks prepared before the loop.
/// * `block` - Post-loop insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Loop source location.
fn flush_hoisted_loop_decimals<'ctx, 'b, 'e: 'b>(
    writebacks: &[PendingLoopDecimalWriteback<'_, 'ctx, 'e>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    prog_ctx.hoisted_loop_decimals.borrow_mut().clear();
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    for wb in writebacks {
        let is_dirty = append_val(
            block,
            llvm::load(
                raw,
                wb.dirty_slot,
                i1_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let store_ty: Type<'ctx> =
            IntegerType::new(raw, wb.dst_kind.stored_width().bit_width()).into();
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let final_val = append_val(
            &then_blk,
            llvm::load(
                raw,
                wb.val_slot,
                store_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let final_neg = append_val(
            &then_blk,
            llvm::load(raw, wb.neg_slot, i1_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        );
        let dst_ptr = lower_place_view(wb.dst_place, &then_blk, prog_ctx, state)
            .map_or(prog_ctx.fallback_val, |v| v.ptr);
        emit_pack_signed_fast_decimal_value(
            (final_val, final_neg),
            wb.dst_kind,
            dst_ptr,
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_dirty, &[], then_reg, else_reg, loc));
    }
}

/// Candidate loop scalar reads, writes, and memory-pinned subscript items collected before hoisting.
#[derive(Default)]
struct LoopDecimalHoistCollector<'a> {
    /// Candidate scalar decimal loads `(DataItemId -> (HirPlace, FastDecimalLoadKind, scale, max_digits))`.
    loads: BTreeMap<DataItemId, (&'a HirPlace, FastDecimalLoadKind, i16, u8)>,
    /// Candidate scalar decimal stores `(DataItemId -> (HirPlace, FastDecimalStoreKind, scale))`.
    stores: BTreeMap<DataItemId, (&'a HirPlace, FastDecimalStoreKind, i16)>,
    /// Items referenced inside any [`HirPlace::subscripts`] (read from memory by `lower_place_view`).
    subscript_items: BTreeSet<DataItemId>,
    /// Set to `true` when any subscript contains a function/intrinsic call (`M12Call` / `CallFunction`).
    has_opaque_subscript: bool,
}

impl LoopDecimalHoistCollector<'_> {
    /// Records every [`DataItemId`] read inside `place.subscripts`.
    ///
    /// # Arguments
    ///
    /// * `place` - Inspected [`HirPlace`].
    fn record_place(&mut self, place: &HirPlace) {
        for (sub, _) in &place.subscripts {
            self.record_expr(sub, true);
        }
    }

    /// Walks `expr`, pinning [`HirPlace`] items when `in_subscript` is `true` and flagging opaque calls.
    ///
    /// # Arguments
    ///
    /// * `expr` - Inspected [`HirExpr`].
    /// * `in_subscript` - `true` when `expr` occurs inside a `HirPlace::subscripts` expression.
    fn record_expr(&mut self, expr: &HirExpr, in_subscript: bool) {
        match expr {
            HirExpr::Place(pl) => {
                if in_subscript {
                    let _ignored = self.subscript_items.insert(pl.item);
                }
                self.record_place(pl);
            }
            HirExpr::Const { .. } => {}
            HirExpr::Neg(inner) => self.record_expr(inner, in_subscript),
            HirExpr::Binary { lhs, rhs, .. } => {
                self.record_expr(lhs, in_subscript);
                self.record_expr(rhs, in_subscript);
            }
            _ => {
                if in_subscript {
                    self.has_opaque_subscript = true;
                }
            }
        }
    }
}

/// Verifies `cond` lowers purely via inline `fast_int` or `fast_decimal` comparisons, collecting scalar decimal loads.
///
/// # Arguments
///
/// * `cond` - Candidate [`HirCondition`].
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
fn collect_cond_fast_decimals<'a>(
    cond: &'a HirCondition,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    match cond {
        HirCondition::BoolConst(_) => true,
        HirCondition::Compare { lhs, rhs, .. } => {
            if !is_numeric_cmp_pair(lhs, rhs) {
                return false;
            }
            collector.record_expr(lhs, false);
            collector.record_expr(rhs, false);
            if try_classify_fast_int_cmp_for_target(lhs, rhs, interner, prog_ctx.pointer_width)
                .is_some()
            {
                return true;
            }
            let Some(plan) = try_classify_fast_decimal_cmp(lhs, rhs, prog_ctx.prog, interner)
            else {
                return false;
            };
            collect_fast_decimal_expr_loads(
                &plan.lhs,
                &prog_ctx.non_aliased_fast_items,
                &mut collector.loads,
            );
            collect_fast_decimal_expr_loads(
                &plan.rhs,
                &prog_ctx.non_aliased_fast_items,
                &mut collector.loads,
            );
            true
        }
        HirCondition::Not(inner) => {
            collect_cond_fast_decimals(inner, prog_ctx, interner, collector)
        }
        HirCondition::And(a, b) | HirCondition::Or(a, b) => {
            collect_cond_fast_decimals(a, prog_ctx, interner, collector)
                && collect_cond_fast_decimals(b, prog_ctx, interner, collector)
        }
        _ => false,
    }
}

/// Verifies every statement in `stmts` lowers purely via inline `fast_int`/`fast_decimal` arithmetic or structured control flow.
///
/// # Arguments
///
/// * `stmts` - Statement slice to inspect.
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
fn collect_slice_fast_decimals<'a>(
    stmts: &'a [HirStmt],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    stmts
        .iter()
        .all(|st| collect_stmt_fast_decimals(st, prog_ctx, interner, collector))
}

/// Verifies a single [`HirStmt`] is pure for loop decimal hoisting, recording scalar decimal reads and writes.
///
/// # Arguments
///
/// * `stmt` - Candidate [`HirStmt`].
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
fn collect_stmt_fast_decimals<'a>(
    stmt: &'a HirStmt,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    match stmt {
        HirStmt::FlowExit {
            kind: HirFlowExitKind::ExitPerformBreak | HirFlowExitKind::ExitPerformCycle,
            ..
        } => true,
        HirStmt::If {
            cond,
            then_body,
            else_body,
            ..
        } => {
            collect_cond_fast_decimals(cond, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(then_body, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(else_body, prog_ctx, interner, collector)
        }
        HirStmt::Loop {
            until,
            body,
            cycle_step,
            ..
        } => {
            collect_cond_fast_decimals(until, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(body, prog_ctx, interner, collector)
                && collect_slice_fast_decimals(cycle_step, prog_ctx, interner, collector)
        }
        HirStmt::Move { src, dst, .. } => {
            if dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM) {
                return false;
            }
            collector.record_place(dst);
            collector.record_expr(src, false);
            if try_classify_fast_int_move_for_target(dst, src, interner, prog_ctx.pointer_width)
                .is_some()
            {
                return true;
            }
            let Some(plan) = try_classify_fast_decimal_arith(
                dst,
                HirRounding::Truncate,
                src,
                prog_ctx.prog,
                interner,
            ) else {
                return false;
            };
            collect_fast_decimal_plan_accesses(
                &plan,
                &prog_ctx.non_aliased_fast_items,
                &mut collector.loads,
                &mut collector.stores,
            );
            true
        }
        HirStmt::AssignArith {
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            ..
        } => collect_assign_arith_fast_decimals(
            targets,
            expr,
            on_size_error,
            not_on_size_error,
            prog_ctx,
            interner,
            collector,
        ),
        _ => false,
    }
}

/// Verifies a `HirStmt::AssignArith` node is pure for loop decimal hoisting and records accesses.
///
/// # Arguments
///
/// * `targets` - Target `(HirPlace, HirRounding)` pairs.
/// * `expr` - Right-hand arithmetic [`HirExpr`].
/// * `on_size_error` - `ON SIZE ERROR` handler statements.
/// * `not_on_size_error` - `NOT ON SIZE ERROR` handler statements.
/// * `prog_ctx` - Program lowering context.
/// * `interner` - Symbol interner.
/// * `collector` - Loop scalar and subscript access collector.
fn collect_assign_arith_fast_decimals<'a>(
    targets: &'a [(HirPlace, HirRounding)],
    expr: &'a HirExpr,
    on_size_error: &'a [HirStmt],
    not_on_size_error: &'a [HirStmt],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    interner: &SymbolInterner,
    collector: &mut LoopDecimalHoistCollector<'a>,
) -> bool {
    collector.record_expr(expr, false);
    for (pl, _) in targets {
        collector.record_place(pl);
    }
    if try_classify_fast_int_arith_for_target(targets, expr, interner, prog_ctx.pointer_width)
        .is_some()
    {
        return collect_slice_fast_decimals(on_size_error, prog_ctx, interner, collector)
            && collect_slice_fast_decimals(not_on_size_error, prog_ctx, interner, collector);
    }
    let has_se = !on_size_error.is_empty() || !not_on_size_error.is_empty();
    let [(dst_pl, rnd)] = targets else {
        return false;
    };
    if classify_inplace_add_sub_policy(dst_pl, *rnd, has_se, expr)
        == NegZeroPolicy::PackedIntByteCapacity
    {
        return false;
    }
    let Some(plan) = try_classify_fast_decimal_arith(dst_pl, *rnd, expr, prog_ctx.prog, interner)
    else {
        return false;
    };
    collect_fast_decimal_plan_accesses(
        &plan,
        &prog_ctx.non_aliased_fast_items,
        &mut collector.loads,
        &mut collector.stores,
    );
    collect_slice_fast_decimals(on_size_error, prog_ctx, interner, collector)
        && collect_slice_fast_decimals(not_on_size_error, prog_ctx, interner, collector)
}

/// Lowers `HirStmt::Sentence` into a `CobolSentenceOp` anchoring `NEXT SENTENCE` jumps.
///
/// # Arguments
///
/// * `body` - Statements inside the period-terminated sentence.
/// * `span` - Sentence span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if sentence body lowering or `cobol.sentence` construction fails.
fn lower_sentence_stmt<'ctx, 'b, 'e: 'b>(
    body: &[HirStmt],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let body_region = Region::new();
    let body_blk = body_region.append_block(Block::new(&[]));
    lower_stmt_slice_ok(body, &body_blk, prog_ctx, state);
    let _ignored = body_blk.append_operation(crate::ops::unwrap_built_op(
        CobolYieldOp { value: None }.build(state.ctx, loc),
        loc,
    ));
    let op =
        crate::ops::unwrap_built_op(CobolSentenceOp { body_region }.build(state.ctx, loc), loc);
    let _ignored = block.append_operation(op);
    finish_ok((), state)
}

/// Lowers `EXIT PARAGRAPH`, `EXIT SECTION`, `EXIT PERFORM [CYCLE]`, and `NEXT SENTENCE` into `CobolFlowExitOp`.
///
/// # Arguments
///
/// * `kind` - [`HirFlowExitKind`] variant.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `cobol.flow_exit` construction fails.
fn lower_flow_exit_stmt<'ctx>(
    kind: HirFlowExitKind,
    span: SourceSpan,
    block: &Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, '_>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let exit_kind = match kind {
        HirFlowExitKind::ExitParagraph => "paragraph",
        HirFlowExitKind::ExitSection => "section",
        HirFlowExitKind::ExitPerformBreak => "perform_break",
        HirFlowExitKind::ExitPerformCycle => "perform_cycle",
        HirFlowExitKind::NextSentence => "next_sentence",
    };
    let section_end = match prog_ctx.body_ctx {
        BodyExecContext::Paragraph { section_end, .. } => section_end,
        BodyExecContext::ProgramEntry | BodyExecContext::EntryHelper => 0,
    };
    let op = crate::ops::unwrap_built_op(
        CobolFlowExitOp {
            exit_kind,
            section_end,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    finish_ok((), state)
}

/// Lowers `ALTER` `(from_proc, to_proc)` pairs into `CobolAlterOp` operations.
///
/// # Arguments
///
/// * `pairs` - `(from_proc, to_proc)` pairs.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `cobol.alter` construction fails.
fn lower_alter_stmt<'ctx>(
    pairs: &[(coblang_common::ProcedureId, coblang_common::ProcedureId)],
    span: SourceSpan,
    block: &Block<'ctx>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    for (p1, p2) in pairs {
        let op = crate::ops::unwrap_built_op(
            CobolAlterOp {
                altered_para: p1.as_u32(),
                new_target: p2.as_u32(),
            }
            .build(state.ctx, loc),
            loc,
        );
        let _ignored = block.append_operation(op);
    }
    finish_ok((), state)
}

/// Lowers `SET switch-mnemonic TO {ON | OFF}` via `coblang_rt_set_switch`.
///
/// # Arguments
///
/// * `switch_index` - Zero-based switch index (`0..=36`).
/// * `sw_state` - Desired truth state.
/// * `span` - Statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if emitting the `SetSwitch` runtime dispatch fails.
fn lower_set_switch_stmt<'ctx, 'b, 'e: 'b>(
    switch_index: u8,
    sw_state: HirTruthValue,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let idx_v = emit_i32(i32::from(switch_index), block, prog_ctx, state, loc);
    let st_v = emit_i32(
        match sw_state {
            HirTruthValue::True => 1,
            HirTruthValue::False => 0,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::SetSwitch,
        &[idx_v, st_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers static `GO TO`, `GO TO ... DEPENDING ON`, and `ALTER`able `GO TO` into `CobolGotoOp`.
///
/// # Arguments
///
/// * `jump` - `(targets, depending_on, span)` tuple.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `DEPENDING ON` evaluation or `cobol.goto` construction fails.
fn lower_jump_stmt<'ctx, 'b, 'e: 'b>(
    jump: (&[coblang_common::ProcedureId], Option<&HirExpr>, SourceSpan),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (targets, depending_on, span) = jump;
    let loc = state.loc_or_unknown(span);
    let target_ids: Vec<i32> = targets
        .iter()
        .map(|t| i32::try_from(t.as_u32()).unwrap_or(0))
        .collect();
    let selector = if let Some(dep_expr) = depending_on {
        let sel_64 = eval_expr_as_i64_ok(dep_expr, block, prog_ctx, state);
        let i32_ty = IntegerType::new(state.ctx.raw(), 32).into();
        Some(append_val(
            block,
            arith::trunci(sel_64, i32_ty, loc),
            prog_ctx.fallback_val,
        ))
    } else {
        None
    };
    let alter_sym = if depending_on.is_none()
        && let BodyExecContext::Paragraph { pid, .. } = prog_ctx.body_ctx
        && prog_ctx.alterable_procs.contains_key(&pid)
    {
        format!("__cobol_alter_{}_{pid}", prog_ctx.canon_sym)
    } else {
        String::new()
    };
    if state
        .m13_units
        .get(&prog_ctx.prog.id)
        .is_some_and(|u| u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode)
    {
        let two_32 = emit_i32(2, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[two_32],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let op = crate::ops::unwrap_built_op(
        CobolGotoOp {
            targets: &target_ids,
            alter_slot_sym: &alter_sym,
            selector,
        }
        .build(state.ctx, loc),
        loc,
    );
    let _ignored = block.append_operation(op);
    finish_ok((), state)
}

/// Maps an unlowered `HighLevelOp` verb name to its primary [`FeatureTag`].
///
/// # Arguments
///
/// * `verb` - Canonical uppercase COBOL verb spelling.
fn classify_high_op_tag(verb: &str) -> FeatureTag {
    match verb {
        "ACCEPT-SCREEN" => FeatureTag::FeatureScreen,
        "SEARCH" => FeatureTag::FeatureSearchSortTable,
        "SORT" | "MERGE" | "RELEASE" | "RETURN" => FeatureTag::FeatureSortMerge,
        "OPEN" | "CLOSE" | "READ" | "WRITE" | "REWRITE" | "DELETE" | "START" | "UNLOCK"
        | "COMMIT" | "ROLLBACK" => FeatureTag::FeatureFileSeq,
        "INITIATE" | "GENERATE" | "TERMINATE" | "SUPPRESS" => FeatureTag::FeatureReportWriter,
        "ALLOCATE" | "FREE" => FeatureTag::FeatureAllocateBased,
        "INVOKE" => FeatureTag::FeatureOo,
        "XML" | "JSON" => FeatureTag::FeatureXmlJson,
        "RAISE" | "RESUME" => FeatureTag::FeatureDeclarativesExceptions,
        "CANCEL" | "ENTRY" => FeatureTag::FeatureCallSubprog,
        _ => FeatureTag::FeaturePerformEvalIf,
    }
}

/// Outcome of attempting inline `memset` / `memcpy` fast-path emission for `HirStmt::Move`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FastMoveOutcome {
    /// Fast-path MLIR ops (`cobol.init` or `cobol.move`) were emitted directly.
    Emitted,
    /// Move requires general runtime conversion (`@coblang_rt_move`).
    FallbackToRuntime,
}

/// Attempts inline `memset` / `memcpy` fast-path emission for `HirStmt::Move`.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst` - Destination place.
/// * `dst_view` - Resolved destination view.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if source view lowering or `cobol.init` / `cobol.move` construction fails.
fn try_lower_fast_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    dst_view: &LoweredPlaceView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<FastMoveOutcome> {
    let src_root = match src {
        HirExpr::Place(sp) => prog_ctx
            .storage
            .items
            .get(sp.item.as_u32() as usize)
            .and_then(|o| o.as_ref().map(|r| r.root_id)),
        _ => None,
    };
    let dst_has_pic_l = !dst
        .check_mask
        .contains(ExceptionCheckMask::STATIC_PIC_L_LEN)
        && prog_ctx.prog.pic_l_depending.contains_key(&dst.item);
    let src_has_pic_l = matches!(
        src,
        HirExpr::Place(sp)
            if !sp.check_mask.contains(ExceptionCheckMask::STATIC_PIC_L_LEN)
                && prog_ctx.prog.pic_l_depending.contains_key(&sp.item)
    );
    if dst_has_pic_l || src_has_pic_l {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    }
    let Some(dst_rid) = dst_view.root_id else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    let Some(fast) = try_classify_fast_move(src, dst, src_root, dst_rid, prog_ctx.prog.formatting)
    else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    match fast {
        FastMovePlan::FigurativeFill { dst_len, fill_byte } => {
            let op = crate::ops::unwrap_built_op(
                CobolInitOp {
                    dst_view: dst_view.ptr,
                    policy: InitPolicy::DefaultCategory,
                    byte_len: dst_len,
                    fill_byte,
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            Ok(FastMoveOutcome::Emitted)
        }
        FastMovePlan::DirectCopyPad {
            source,
            src_len,
            dst_len,
            ..
        } => {
            let src_ptr = match source {
                FastAlphaSource::Literal(bytes) => {
                    emit_const_slice(bytes, block, prog_ctx, state, loc).0
                }
                FastAlphaSource::Place(sp) => lower_place_view_ok(sp, block, prog_ctx, state).ptr,
            };
            let op = crate::ops::unwrap_built_op(
                CobolMoveOp {
                    src: src_ptr,
                    dst_view: dst_view.ptr,
                    encoding: MoveEncodingKind::RawBytesCopyPad,
                    src_byte_len: src_len,
                    dst_byte_len: dst_len,
                }
                .build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            finish_ok(FastMoveOutcome::Emitted, state)
        }
    }
}

/// Returns `true` if `candidate` is a strict subordinate descendant of `ancestor` in `all_items`.
///
/// # Arguments
///
/// * `candidate` - Candidate subordinate [`DataItemId`].
/// * `ancestor` - Enclosing group [`DataItemId`].
/// * `all_items` - Program data item table.
fn is_descendant_item(
    candidate: DataItemId,
    ancestor: DataItemId,
    all_items: &[HirDataItem],
) -> bool {
    let mut cur = all_items
        .get(candidate.as_u32() as usize)
        .and_then(|it| it.parent);
    while let Some(pid) = cur {
        if pid == ancestor {
            return true;
        }
        cur = all_items
            .get(pid.as_u32() as usize)
            .and_then(|it| it.parent);
    }
    false
}

/// Collects subordinate `DEPENDING ON` object [`DataItemId`]s inside `dst` in ascending declaration order.
///
/// # Arguments
///
/// * `dst` - Receiving [`HirPlace`].
/// * `all_items` - Program data item table.
fn find_internal_odo_items(dst: &HirPlace, all_items: &[HirDataItem]) -> Vec<DataItemId> {
    if !dst.subscripts.is_empty() || dst.refmod.as_ref().is_some_and(|rm| rm.length.is_some()) {
        return Vec::new();
    }
    let Some(dst_item) = all_items.get(dst.item.as_u32() as usize) else {
        return Vec::new();
    };
    if !matches!(
        dst_item.ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) {
        return Vec::new();
    }
    let dst_start = dst_item.byte_offset.as_u32();
    let mut odo_ids = BTreeSet::new();
    let start_idx = (dst.item.as_u32() as usize).saturating_add(1);
    for cand in all_items.get(start_idx..).unwrap_or(&[]) {
        if matches!(cand.level, LevelNumber::Hierarchy(1)) {
            break;
        }
        if !is_descendant_item(cand.id, dst.item, all_items) {
            continue;
        }
        for dim in &cand.dimensions {
            if let Some(odo_id) = dim.depending_on
                && is_descendant_item(odo_id, dst.item, all_items)
            {
                let idx = odo_id.as_u32() as usize;
                for odo_item in all_items.get(idx..=idx).unwrap_or(&[]) {
                    let end_rel = odo_item
                        .byte_offset
                        .as_u32()
                        .saturating_add(odo_item.total_byte_size)
                        .saturating_sub(dst_start);
                    if end_rel > 0 && end_rel < dst_item.total_byte_size {
                        let _ignored = odo_ids.insert(odo_id);
                    }
                }
            }
        }
    }
    odo_ids.into_iter().collect()
}

/// Returns `true` when `-fdebugging-line` / `GnuCOBOL` runtime numeric `MOVE` checking applies to `(src, dst)`.
///
/// # Arguments
///
/// * `src` - Source HIR expression.
/// * `dst` - Destination HIR place.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
#[must_use]
fn should_check_gnu_numeric_move(
    src: &HirExpr,
    dst: &HirPlace,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> bool {
    prog_has_marker_item(prog, interner, "__COBLANG_GNU_DEBUG_NUMERIC")
        && matches!(
            src,
            HirExpr::Place(sp)
                if matches!(
                    sp.effective_ty,
                    HirType::ZonedDecimal { .. } | HirType::PackedDecimal { .. }
                )
        )
        && matches!(
            dst.effective_ty.category(),
            DataCategory::Numeric | DataCategory::NumericEdited
        )
}

/// Lowers `HirStmt::Move` via `opt_fastpath`, `fast_decimal`, or `RtDispatchTarget::MoveDesc`.
///
/// Source, destination, span, and numeric-debug flag for `try_lower_fast_scalar_or_edited_move`.
struct FastScalarMoveProbe<'a> {
    /// Source expression.
    src: &'a HirExpr,
    /// Destination place.
    dst: &'a HirPlace,
    /// Statement source span.
    span: SourceSpan,
    /// Whether `GnuCOBOL` numeric move checking disables fast scalar lowering.
    check_gnu_num_move: bool,
}

/// Attempts inline fast-integer, fast-decimal, or fast numeric-edited `MOVE` lowering before falling back.
///
/// # Arguments
///
/// * `probe` - Source, destination, span, and `GnuCOBOL` numeric-move guard.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn try_lower_fast_scalar_or_edited_move<'ctx, 'b, 'e: 'b>(
    probe: &FastScalarMoveProbe<'_>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Option<Result<()>> {
    if !probe.check_gnu_num_move
        && !prog_ctx
            .cobol2014
            .dyn_table_owner
            .contains_key(&probe.dst.item)
        && let Some(int_plan) = try_classify_fast_int_move_for_target(
            probe.dst,
            probe.src,
            state.interner,
            state.pointer_width,
        )
    {
        bb_cache.remove(probe.dst.item);
        return Some(emit_fast_int_arith(
            &int_plan,
            (&[], &[]),
            probe.span,
            block,
            prog_ctx,
            state,
        ));
    }
    if !prog_ctx.has_ec_tracking
        && !probe.check_gnu_num_move
        && !probe.dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM)
        && !prog_ctx
            .cobol2014
            .dyn_table_owner
            .contains_key(&probe.dst.item)
    {
        if let Some(dec_plan) = try_classify_fast_decimal_arith(
            probe.dst,
            HirRounding::Truncate,
            probe.src,
            prog_ctx.prog,
            state.interner,
        ) {
            return Some(emit_fast_decimal_arith(
                &FastDecimalArithEmitSpec {
                    plan: &dec_plan,
                    se_handlers: (&[], &[]),
                    span: probe.span,
                    non_aliased: &prog_ctx.non_aliased_fast_items,
                },
                bb_cache,
                block,
                prog_ctx,
                state,
            ));
        }
        if keep_ok(
            try_lower_fast_numeric_edited_move(
                probe.src, probe.dst, probe.span, bb_cache, block, prog_ctx, state,
            ),
            FastMoveOutcome::FallbackToRuntime,
            state,
        ) == FastMoveOutcome::Emitted
        {
            return Some(Ok(()));
        }
    }
    None
}

/// Source, lowered destination view, span, and flags for `emit_runtime_move_tail`.
struct RuntimeMoveTailSpec<'a, 'ctx, 'b> {
    /// Source expression.
    src: &'a HirExpr,
    /// Lowered destination view.
    dst_view: &'a LoweredPlaceView<'ctx, 'b>,
    /// Statement source span.
    span: SourceSpan,
    /// Whether `ExceptionCheckMask::MOVE_IBM` is active on destination.
    is_move_ibm: bool,
    /// Whether `GnuCOBOL` numeric move checking is active.
    check_gnu_num_move: bool,
}

/// Lowers runtime decimal-expression, unsigned-int-to-alpha, or `MoveDesc` fallback `MOVE` operations.
///
/// # Arguments
///
/// * `spec` - Fallback `MOVE` source, destination view, span, and diagnostic flags.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if decimal expression or source descriptor lowering fails.
fn emit_runtime_move_tail<'ctx, 'b, 'e: 'b>(
    spec: &RuntimeMoveTailSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if matches!(
        spec.src,
        HirExpr::Neg(_) | HirExpr::Binary { .. } | HirExpr::LengthOf(_)
    ) {
        let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
        emit_decimal_expr(spec.src, block, prog_ctx, state)?;
        let (ds_ptr, ds_len) = emit_spec_slice(&spec.dst_view.spec, block, prog_ctx, state, loc);
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[
                spec.dst_view.ptr,
                spec.dst_view.len_i64,
                ds_ptr,
                ds_len,
                z0,
                z0,
                z0,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }

    if keep_ok(
        try_lower_unsigned_int_literal_to_alpha_move(
            spec.src,
            spec.dst_view,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastMoveOutcome::FallbackToRuntime,
        state,
    ) == FastMoveOutcome::Emitted
    {
        return Ok(());
    }

    if spec.check_gnu_num_move {
        crate::lower_m13::emit_arm_stmt_location("MOVE", spec.span, block, prog_ctx, state, loc);
    }

    let (mut kind_v, payload_ptr, payload_len, spec_ptr, spec_len) =
        lower_move_source_args(spec.src, block, prog_ctx, state, loc)?;
    if spec.is_move_ibm {
        let ibm_bit = emit_i32(0x100, block, prog_ctx, state, loc);
        kind_v = append_val(block, arith::ori(kind_v, ibm_bit, loc), kind_v);
    }
    let (dst_spec_ptr, dst_spec_len) =
        emit_spec_slice(&spec.dst_view.spec, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v,
            payload_ptr,
            payload_len,
            spec_ptr,
            spec_len,
            spec.dst_view.ptr,
            spec.dst_view.len_i64,
            dst_spec_ptr,
            dst_spec_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `HirStmt::Move` via fast-integer, fast-decimal, ODO two-phase, or runtime `MoveDesc` paths.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst` - Destination place.
/// * `span` - Statement source span.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if source/destination lowering or runtime `MOVE` dispatch fails.
fn lower_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    span: SourceSpan,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let check_gnu_num_move = should_check_gnu_numeric_move(src, dst, prog_ctx.prog, state.interner);
    if let Some(res) = try_lower_fast_scalar_or_edited_move(
        &FastScalarMoveProbe {
            src,
            dst,
            span,
            check_gnu_num_move,
        },
        bb_cache,
        block,
        prog_ctx,
        state,
    ) {
        return res;
    }
    bb_cache.clear();
    let loc = state.loc_or_unknown(span);
    let mut effective_dst = dst.clone();
    if matches!(
        src,
        HirExpr::Place(_)
            | HirExpr::Const {
                value: HirConstValue::Bytes(_),
                ..
            }
    ) {
        let odo_items = find_internal_odo_items(dst, &prog_ctx.prog.data_items);
        if !odo_items.is_empty() {
            if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets {
                return emit_two_phase_odo_move(src, dst, &odo_items, loc, block, prog_ctx, state);
            }
            let cap = prog_ctx
                .prog
                .data_items
                .get(dst.item.as_u32() as usize)
                .map_or(1, |dst_item| dst_item.total_byte_size.max(1));
            effective_dst.effective_ty = HirType::Group {
                static_byte_len: cap,
                odo_presence: DynamicOdoPresence::StaticSize,
            };
        }
    }
    let dst = &effective_dst;
    if keep_ok(
        crate::lower_bit::try_lower_iso_bit_move(src, dst, block, prog_ctx, state, loc),
        false,
        state,
    ) {
        return Ok(());
    }
    if keep_ok(
        crate::lower_cobol2014::try_lower_dyntbl_whole_group_move(
            src, dst, block, prog_ctx, state, loc,
        ),
        false,
        state,
    ) {
        return Ok(());
    }
    let is_move_ibm = dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM);
    let dst_view = lower_place_view(dst, block, prog_ctx, state)?;
    if !is_move_ibm
        && !check_gnu_num_move
        && keep_ok(
            try_lower_fast_move(src, dst, &dst_view, block, prog_ctx, state, loc),
            FastMoveOutcome::FallbackToRuntime,
            state,
        ) == FastMoveOutcome::Emitted
    {
        return Ok(());
    }
    emit_runtime_move_tail(
        &RuntimeMoveTailSpec {
            src,
            dst_view: &dst_view,
            span,
            is_move_ibm,
            check_gnu_num_move,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Pre-lowered runtime `MoveDesc` operand bundle shared across two-phase ODO `MOVE` steps.
struct PreparedOdoMoveArgs<'ctx, 'b> {
    /// Encoded source kind value.
    kind_v: Value<'ctx, 'b>,
    /// Source payload pointer.
    payload_ptr: Value<'ctx, 'b>,
    /// Source payload byte length.
    payload_len: Value<'ctx, 'b>,
    /// Source `RuntimeFieldSpec` pointer.
    spec_ptr: Value<'ctx, 'b>,
    /// Source `RuntimeFieldSpec` byte length.
    spec_len: Value<'ctx, 'b>,
    /// Destination static base pointer.
    base_ptr: Value<'ctx, 'b>,
    /// Destination `RuntimeFieldSpec` pointer.
    dst_spec_ptr: Value<'ctx, 'b>,
    /// Destination `RuntimeFieldSpec` byte length.
    dst_spec_len: Value<'ctx, 'b>,
}

/// Emits incremental prefix `MoveDesc` calls for sliding-offset ODO items inside a destination group.
///
/// # Arguments
///
/// * `args` - Pre-lowered [`PreparedOdoMoveArgs`].
/// * `odo_items` - Subordinate `DEPENDING ON` object [`DataItemId`]s in declaration order.
/// * `dst_span` - Destination group span.
/// * `loc` - MLIR location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if subordinate ODO place view or `MoveDesc` emission fails.
fn emit_sliding_odo_prefix_moves<'ctx, 'b, 'e: 'b>(
    args: &PreparedOdoMoveArgs<'ctx, 'b>,
    odo_items: &[DataItemId],
    dst_span: SourceSpan,
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let base_addr = crate::lower_m11::emit_ptr_to_i64(args.base_ptr, block, prog_ctx, state, loc);
    for odo_item in odo_items
        .iter()
        .filter_map(|&odo_id| prog_ctx.prog.data_items.get(odo_id.as_u32() as usize))
    {
        let odo_place = HirPlace {
            item: odo_item.id,
            static_offset: odo_item.byte_offset,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: odo_item.ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span: dst_span,
        };
        let odo_view = lower_place_view_ok(&odo_place, block, prog_ctx, state);
        let odo_addr = crate::lower_m11::emit_ptr_to_i64(odo_view.ptr, block, prog_ctx, state, loc);
        let rel_off = append_val(
            block,
            arith::subi(odo_addr, base_addr, loc),
            prog_ctx.fallback_val,
        );
        let odo_sz = emit_i64(
            i64::from(odo_item.total_byte_size.max(1)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let pref_len_v = append_val(
            block,
            arith::addi(rel_off, odo_sz, loc),
            prog_ctx.fallback_val,
        );
        let z0 = emit_i64(0, block, prog_ctx, state, loc);
        let in_range = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Sgt, pref_len_v, z0, loc),
            prog_ctx.fallback_val,
        );
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[
                args.kind_v,
                args.payload_ptr,
                args.payload_len,
                args.spec_ptr,
                args.spec_len,
                args.base_ptr,
                pref_len_v,
                args.dst_spec_ptr,
                args.dst_spec_len,
            ],
            &then_blk,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(in_range, &[], then_reg, else_reg, loc));
    }
    finish_ok((), state)
}

/// Emits a two-phase group `MOVE` when `dst` contains subordinate `DEPENDING ON` objects so newly moved ODO counts govern the final dynamic length.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst` - Destination group place.
/// * `odo_items` - Subordinate `DEPENDING ON` object [`DataItemId`]s in declaration order.
/// * `loc` - MLIR location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if prefix or full group `MoveDesc` lowering fails.
fn emit_two_phase_odo_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    odo_items: &[DataItemId],
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let mut static_dst = dst.clone();
    static_dst.effective_ty = HirType::Group {
        static_byte_len: 1,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let pre_dst = lower_place_view_ok(&static_dst, block, prog_ctx, state);
    let dst_full_spec = make_runtime_field_spec(dst.effective_ty.clone(), prog_ctx.prog.formatting);
    let (mut kind_v, payload_ptr, payload_len, spec_ptr, spec_len) =
        lower_move_source_args_ok(src, block, prog_ctx, state, loc);
    let is_move_ibm = dst.check_mask.contains(ExceptionCheckMask::MOVE_IBM);
    if is_move_ibm {
        let ibm_bit = emit_i32(0x100, block, prog_ctx, state, loc);
        kind_v = append_val(block, arith::ori(kind_v, ibm_bit, loc), kind_v);
    }
    let (dst_spec_ptr, dst_spec_len) = emit_spec_slice(&dst_full_spec, block, prog_ctx, state, loc);
    let args = PreparedOdoMoveArgs {
        kind_v,
        payload_ptr,
        payload_len,
        spec_ptr,
        spec_len,
        base_ptr: pre_dst.ptr,
        dst_spec_ptr,
        dst_spec_len,
    };

    keep_unit(
        emit_sliding_odo_prefix_moves(&args, odo_items, dst.span, loc, block, prog_ctx, state),
        state,
    );

    let dst_view = lower_place_view_ok(dst, block, prog_ctx, state);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            args.kind_v,
            args.payload_ptr,
            args.payload_len,
            args.spec_ptr,
            args.spec_len,
            dst_view.ptr,
            dst_view.len_i64,
            args.dst_spec_ptr,
            args.dst_spec_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Lowers `MOVE <unsigned-integer-literal> TO <alpha/edited/group>` preserving leading zeros per ISO COBOL.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `dst_view` - Resolved destination view.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if constant interning or `MoveDesc` dispatch fails.
fn try_lower_unsigned_int_literal_to_alpha_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst_view: &LoweredPlaceView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<FastMoveOutcome> {
    if let HirExpr::Const {
        value:
            HirConstValue::Decimal {
                text,
                scale,
                sign: coblang_hir::HirDecimalSign::UnsignedOrEmbedded,
            },
        ..
    } = src
        && scale.get() == 0
        && matches!(
            dst_view.spec.desc.category(),
            DataCategory::Alphabetic
                | DataCategory::Alphanumeric
                | DataCategory::AlphanumericEdited
                | DataCategory::Group
        )
    {
        let trimmed = state.interner.resolve_original(*text).unwrap_or("").trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            let (payload_ptr, payload_len) =
                emit_const_slice(trimmed.as_bytes(), block, prog_ctx, state, loc);
            let (empty_ptr, zero_i64) = emit_const_slice(&[], block, prog_ctx, state, loc);
            let kind_v = emit_i32(
                RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            let (dst_spec_ptr, dst_spec_len) =
                emit_spec_slice(&dst_view.spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::MoveDesc,
                &[
                    kind_v,
                    payload_ptr,
                    payload_len,
                    empty_ptr,
                    zero_i64,
                    dst_view.ptr,
                    dst_view.len_i64,
                    dst_spec_ptr,
                    dst_spec_len,
                ],
                block,
                prog_ctx,
                state,
                loc,
            );
            return Ok(FastMoveOutcome::Emitted);
        }
    }
    finish_ok(FastMoveOutcome::FallbackToRuntime, state)
}

/// Encodes any non-arithmetic `HirExpr` into `(kind_i32, ptr, len_i64, spec_ptr, spec_len_i64)` for `MoveDesc` / `InitPushRep`.
///
/// # Arguments
///
/// * `src` - Source expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering `src` as a runtime `MOVE` source fails.
pub(crate) fn lower_move_source_args<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let (empty_ptr, zero_i64) = emit_const_slice(&[], block, prog_ctx, state, loc);
    match src {
        HirExpr::Place(pl) => {
            let v = lower_place_view(pl, block, prog_ctx, state)?;
            let (sp_ptr, sp_len) = emit_spec_slice(&v.spec, block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok((k, v.ptr, v.len_i64, sp_ptr, sp_len))
        }
        HirExpr::Const { value, .. } => {
            lower_const_move_source_args(value, (empty_ptr, zero_i64), block, prog_ctx, state, loc)
        }
        HirExpr::CallFunction { name, args, span } => {
            lower_intrinsic_as_move_source(*name, args, *span, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => {
            if let Some(res) = keep_ok(
                crate::lower_m20::try_lower_m12_call_move_source(c, block, prog_ctx, state, loc),
                None,
                state,
            ) {
                return Ok(res);
            }
            crate::lower_m12::lower_m12_call_move_source(c, block, prog_ctx, state, loc)
        }
        HirExpr::M20(m) => crate::lower_m20::lower_m20_move_source(m, block, prog_ctx, state, loc),
        HirExpr::AddressOf(pl) => {
            let addr_ptr = crate::lower_m11::eval_address_of_place(pl, block, prog_ctx, state)?;
            let raw = state.ctx.raw();
            let ptr_ty = llvm_ptr_type(state.ctx);
            let one64 = emit_i64(1, block, prog_ctx, state, loc);
            let ptr_bytes = emit_i64(
                i64::from(state.pointer_width.as_u32()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let slot = append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    raw,
                    one64,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(ptr_ty))),
                ),
                prog_ctx.fallback_val,
            );
            let _ignored = block.append_operation(llvm::store(
                raw,
                addr_ptr,
                slot,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let ptr_spec = make_runtime_field_spec(HirType::Pointer, prog_ctx.prog.formatting);
            let (sp_ptr, sp_len) = emit_spec_slice(&ptr_spec, block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((k, slot, ptr_bytes, sp_ptr, sp_len), state)
        }
        HirExpr::LengthOf(_) | HirExpr::Neg(_) | HirExpr::Binary { .. } => {
            lower_decimal_expr_move_source(src, block, prog_ctx, state, loc)
        }
    }
}

/// Evaluates an inline numeric expression (`LENGTH OF`, unary `-`, or binary arithmetic) into a temporary `i64` `MOVE` source slot.
///
/// # Arguments
///
/// * `src` - Numeric expression node.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if decimal expression evaluation or descriptor interning fails.
fn lower_decimal_expr_move_source<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let eight64 = emit_i64(8, block, prog_ctx, state, loc);
    let slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    keep_unit(emit_decimal_expr(src, block, prog_ctx, state), state);
    let tmp_spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
    let (sp_ptr, sp_len) = emit_spec_slice(&tmp_spec, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[slot, eight64, sp_ptr, sp_len, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    let k = emit_i32(
        RuntimeMoveSourceKind::Field.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((k, slot, eight64, sp_ptr, sp_len), state)
}

/// Lowers supported string intrinsics (`TRIM`) when used as `MOVE` / `COMPARE` operands.
///
/// # Arguments
///
/// * `name` - Interned intrinsic function name.
/// * `args` - Call arguments.
/// * `span` - Call source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError::UnimplementedFeature`] for unsupported intrinsics.
pub(crate) fn lower_intrinsic_as_move_source<'ctx, 'b, 'e: 'b>(
    name: coblang_common::SymbolId,
    args: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let fname = state.interner.resolve_canonical(name).unwrap_or("");
    if fname == "TRIM"
        && let Some(first) = args.first()
    {
        let dir = parse_trim_dir(args.get(1), state.interner);
        let (_, s_ptr, s_len, _, _) = lower_move_source_args_ok(first, block, prog_ctx, state, loc);
        let trim_op = crate::ops::unwrap_built_op(
            CobolTrimOp {
                src_ptr: s_ptr,
                src_len: s_len,
                direction: dir,
            }
            .build(state.ctx, loc),
            loc,
        );
        let (t_ptr, t_len) = append_val_pair(block, trim_op, prog_ctx.fallback_val);
        let (empty_ptr, zero_i64) = emit_const_slice(&[], block, prog_ctx, state, loc);
        let k = emit_i32(
            RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        return finish_ok((k, t_ptr, t_len, empty_ptr, zero_i64), state);
    }
    Err(unimpl(
        FeatureTag::FeatureIntrinsics,
        format!("FUNCTION {fname}"),
        state.source_map,
        span,
    ))
}

/// Extracts [`TrimDirection`] from an optional second `FUNCTION TRIM` argument.
///
/// # Arguments
///
/// * `arg` - Optional second argument (`LEADING` / `TRAILING`).
/// * `interner` - Symbol interner.
fn parse_trim_dir(arg: Option<&HirExpr>, interner: &SymbolInterner) -> TrimDirection {
    let Some(HirExpr::Const {
        value: HirConstValue::Bytes(b),
        ..
    }) = arg
    else {
        _ = interner;
        return TrimDirection::Both;
    };
    if b.eq_ignore_ascii_case(b"LEADING") {
        TrimDirection::Leading
    } else if b.eq_ignore_ascii_case(b"TRAILING") {
        TrimDirection::Trailing
    } else {
        TrimDirection::Both
    }
}

/// Builds a [`crate::fast_decimal::FastDecimalArithPlan`] with [`ZonedZeroSignPolicy`] for a single-target `AssignArith`.
///
/// # Arguments
///
/// * `targets` - Destination `(place, rounding)` slice.
/// * `has_se` - `true` when `ON SIZE ERROR` or `NOT ON SIZE ERROR` is attached.
/// * `expr` - Right-hand arithmetic expression.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
fn try_build_assign_fast_decimal_plan<'a>(
    targets: &'a [(HirPlace, HirRounding)],
    has_se: bool,
    expr: &'a HirExpr,
    prog: &'a HirProgram,
    interner: &SymbolInterner,
) -> Option<crate::fast_decimal::FastDecimalArithPlan<'a>> {
    let [(dst_pl, rnd)] = targets else {
        return None;
    };
    let neg_pol = classify_inplace_add_sub_policy(dst_pl, *rnd, has_se, expr);
    if neg_pol == NegZeroPolicy::PackedIntByteCapacity {
        return None;
    }
    let dec_plan = try_classify_fast_decimal_arith(dst_pl, *rnd, expr, prog, interner)?;
    let zero_pol = if neg_pol == NegZeroPolicy::PreserveExistingNegZero {
        ZonedZeroSignPolicy::ArithPreserveExistingNegZero
    } else {
        ZonedZeroSignPolicy::ArithModuloNegZero
    };
    Some(dec_plan.with_zero_sign_policy(zero_pol))
}

/// Lowers `HirStmt::AssignArith` via `opt_fastpath` (inline `i128`) or `DecimalEvalStack` (38/76-digit exact).
///
/// # Arguments
///
/// * `arith_op` - `(targets, expr, span)` tuple.
/// * `se_handlers` - `(on_size_error, not_on_size_error)` statement slices.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if expression evaluation, destination store, or `SIZE ERROR` handler lowering fails.
fn lower_assign_arith<'ctx, 'b, 'e: 'b>(
    arith_op: (&[(HirPlace, HirRounding)], &HirExpr, SourceSpan),
    se_handlers: (&[HirStmt], &[HirStmt]),
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (targets, expr, span) = arith_op;
    let is_iso_arith = prog_ctx.prog.arithmetic_mode != coblang_hir::HirArithmeticMode::Native;
    let is_osvs_div = prog_has_arith_osvs(prog_ctx.prog, state.interner) && expr_contains_div(expr);
    if !prog_ctx.has_ec_tracking
        && !is_osvs_div
        && !is_iso_arith
        && let Some(fast_plan) = try_classify_fast_int_arith_for_target(
            targets,
            expr,
            state.interner,
            state.pointer_width,
        )
    {
        if !se_handlers.0.is_empty() || !se_handlers.1.is_empty() {
            bb_cache.clear();
        } else {
            bb_cache.remove(fast_plan.dst_place.item);
        }
        return emit_fast_int_arith(&fast_plan, se_handlers, span, block, prog_ctx, state);
    }

    let (on_se, not_se) = se_handlers;
    let has_se = !on_se.is_empty() || !not_se.is_empty();
    let check_gnu_num =
        prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC");
    if !prog_ctx.has_ec_tracking
        && !is_osvs_div
        && !is_iso_arith
        && !check_gnu_num
        && let Some(dec_plan) =
            try_build_assign_fast_decimal_plan(targets, has_se, expr, prog_ctx.prog, state.interner)
    {
        return emit_fast_decimal_arith(
            &FastDecimalArithEmitSpec {
                plan: &dec_plan,
                se_handlers,
                span,
                non_aliased: &prog_ctx.non_aliased_fast_items,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
        );
    }
    bb_cache.clear();
    let loc = state.loc_or_unknown(span);
    if has_se || prog_ctx.has_ec_tracking {
        crate::lower_m13::emit_arm_stmt_location("COMPUTE", span, block, prog_ctx, state, loc);
    }

    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    if is_osvs_div {
        let dmax = osvs_max_leaf_scale(expr)
            .max(osvs_targets_hint(targets))
            .clamp(0, 20);
        let _ignored = keep_ok(
            emit_decimal_expr_osvs(expr, dmax, block, prog_ctx, state),
            0,
            state,
        );
    } else {
        emit_decimal_expr(expr, block, prog_ctx, state)?;
    }

    let any_se = emit_decimal_assign_targets((targets, expr, has_se), loc, block, prog_ctx, state)?;

    if has_se {
        keep_unit(
            emit_size_error_branch(any_se, on_se, not_se, loc, block, prog_ctx, state),
            state,
        );
    }
    Ok(())
}

/// Emits `DecStore` calls across `targets` for a decimal expression assignment and returns the accumulated `i1` `SIZE ERROR` flag.
///
/// # Arguments
///
/// * `assign_spec` - `(targets, expr, has_se)` tuple describing target places/roundings, source expression, and `SIZE ERROR` presence.
/// * `loc` - Active MLIR source [`Location`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `lower_place_view` fails for any destination place.
fn emit_decimal_assign_targets<'ctx, 'b, 'e: 'b>(
    assign_spec: (&[(HirPlace, HirRounding)], &HirExpr, bool),
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (targets, expr, has_se) = assign_spec;
    let i1_ty = IntegerType::new(state.ctx.raw(), 1).into();
    let mut any_se = append_val(
        block,
        arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let zero_i32 = emit_i32(0, block, prog_ctx, state, loc);
    let flag_ov = emit_i32(i32::from(has_se), block, prog_ctx, state, loc);

    for (dst_pl, rnd) in targets {
        let dv = lower_place_view(dst_pl, block, prog_ctx, state)?;
        let (ds_ptr, ds_len) = emit_spec_slice(&dv.spec, block, prog_ctx, state, loc);
        let rnd_v = emit_i32(
            rounding_to_abi_code(map_hir_rounding(*rnd)),
            block,
            prog_ctx,
            state,
            loc,
        );
        let nz_v = emit_i32(
            classify_inplace_add_sub_policy(dst_pl, *rnd, has_se, expr).to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        let st = emit_rt_call(
            RtDispatchTarget::DecStore,
            &[dv.ptr, dv.len_i64, ds_ptr, ds_len, rnd_v, flag_ov, nz_v],
            block,
            prog_ctx,
            state,
            loc,
        );
        let is_err = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, st, zero_i32, loc),
            prog_ctx.fallback_val,
        );
        any_se = append_val(
            block,
            arith::ori(any_se, is_err, loc),
            prog_ctx.fallback_val,
        );
    }
    Ok(any_se)
}

/// Emits inline `i64` / `i128` fast-path arithmetic + optional `ON SIZE ERROR` guard for [`FastIntArithPlan`].
///
/// # Arguments
///
/// * `plan` - Classified inline `i64` / `i128` arithmetic plan.
/// * `se_handlers` - `(on_size_error, not_on_size_error)` statement slices.
/// * `span` - Statement source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if operand evaluation, destination view lowering, or `SIZE ERROR` handler lowering fails.
fn emit_fast_int_arith<'ctx, 'b, 'e: 'b>(
    plan: &FastIntArithPlan<'_>,
    se_handlers: (&[HirStmt], &[HirStmt]),
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let int_bits = match plan.width {
        FastIntWidth::I64 => 64,
        FastIntWidth::I128 => 128,
    };
    let int_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), int_bits).into();
    let (raw_val, div_zero) = keep_ok(
        eval_fast_int(&plan.expr, plan.width, int_ty, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let zero_val = emit_fast_int_const(0, plan.width, int_ty, block, prog_ctx, state, loc);
    let signed_adjusted = if plan.dst_sign == Signedness::Unsigned {
        let is_neg = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, raw_val, zero_val, loc),
            prog_ctx.fallback_val,
        );
        let neg_val = append_val(
            block,
            arith::subi(zero_val, raw_val, loc),
            prog_ctx.fallback_val,
        );
        append_val(
            block,
            arith::select(is_neg, neg_val, raw_val, loc),
            prog_ctx.fallback_val,
        )
    } else {
        raw_val
    };

    let (stored_val, bound_err) = check_fast_int_bounds(
        &FastIntBoundCheckSpec {
            val: signed_adjusted,
            rule: plan.bound_rule,
            width: plan.width,
            int_ty,
        },
        block,
        prog_ctx,
        state,
        loc,
    );

    let dst_view = lower_place_view_ok(plan.dst_place, block, prog_ctx, state);
    emit_fast_int_store_or_guard(
        &FastIntStoreGuardSpec {
            plan,
            eval_res: (stored_val, div_zero, bound_err),
            dst_ptr: dst_view.ptr,
            se_handlers,
            span,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Arithmetic plan, evaluated SSA triple, destination pointer, and `SIZE ERROR` handlers for `emit_fast_int_store_or_guard`.
struct FastIntStoreGuardSpec<'a, 'p, 'ctx, 'b> {
    /// Classified inline `i64` / `i128` arithmetic plan.
    plan: &'a FastIntArithPlan<'p>,
    /// `(stored_val, div_zero, bound_err)` SSA values.
    eval_res: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Destination memory pointer.
    dst_ptr: Value<'ctx, 'b>,
    /// `(on_size_error, not_on_size_error)` statement slices.
    se_handlers: (&'a [HirStmt], &'a [HirStmt]),
    /// Statement source span.
    span: SourceSpan,
}

/// Emits either an `ON SIZE ERROR` `scf.if` diamond, a division-by-zero `scf.if` guard, or a direct store for `FastIntArithPlan`.
///
/// # Arguments
///
/// * `spec` - Plan, evaluated SSA triple, destination pointer, `SIZE ERROR` slices, and span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Lowered MLIR location.
///
/// # Errors
///
/// Propagates `CoblangError` if `EC-SIZE` notification or `SIZE ERROR` handler lowering fails.
fn emit_fast_int_store_or_guard<'ctx, 'b, 'e: 'b>(
    spec: &FastIntStoreGuardSpec<'_, '_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (stored_val, div_zero, bound_err) = spec.eval_res;
    let (on_se, not_se) = spec.se_handlers;
    let store_spec = FastIntTruncStoreSpec {
        stored_val,
        width: spec.plan.width,
        dst_byte_width: spec.plan.dst_byte_width,
        dst_ptr: spec.dst_ptr,
    };
    if !on_se.is_empty() || !not_se.is_empty() {
        let i1_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 1).into();
        let false_i1 = append_val(
            block,
            arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
            prog_ctx.fallback_val,
        );
        let se_cond = append_val(
            block,
            arith::ori(div_zero, bound_err, loc),
            prog_ctx.fallback_val,
        );
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        keep_unit(
            crate::lower_m13::emit_note_ec_size_error(
                (div_zero, false_i1),
                spec.span,
                &then_blk,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        lower_stmt_slice_ok(on_se, &then_blk, prog_ctx, state);
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        emit_trunc_and_store_int(&store_spec, &else_blk, prog_ctx, state, loc);
        lower_stmt_slice_ok(not_se, &else_blk, prog_ctx, state);
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(se_cond, &[], then_reg, else_reg, loc));
    } else if spec.plan.expr.has_div() {
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        emit_trunc_and_store_int(&store_spec, &else_blk, prog_ctx, state, loc);
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(div_zero, &[], then_reg, else_reg, loc));
    } else {
        emit_trunc_and_store_int(&store_spec, block, prog_ctx, state, loc);
    }
    finish_ok((), state)
}

/// Bounded SSA value, evaluation width, and destination target for `emit_trunc_and_store_int`.
struct FastIntTruncStoreSpec<'ctx, 'b> {
    /// Bounded integer SSA value (`i64` or `i128`).
    stored_val: Value<'ctx, 'b>,
    /// SSA evaluation width of `stored_val`.
    width: FastIntWidth,
    /// Destination storage byte width (`1`, `2`, `4`, or `8`).
    dst_byte_width: u8,
    /// Destination memory pointer.
    dst_ptr: Value<'ctx, 'b>,
}

/// Truncates `spec.stored_val` (when narrower than `spec.width`) and stores it into `spec.dst_ptr`.
///
/// # Arguments
///
/// * `spec` - Bounded value, width, destination byte width, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_trunc_and_store_int<'ctx, 'b, 'e: 'b>(
    spec: &FastIntTruncStoreSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let src_bits: u32 = match spec.width {
        FastIntWidth::I64 => 64,
        FastIntWidth::I128 => 128,
    };
    let dst_bits = u32::from(spec.dst_byte_width) * 8;
    let out_v = if dst_bits == src_bits {
        spec.stored_val
    } else {
        let dst_int_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), dst_bits).into();
        append_val(
            block,
            arith::trunci(spec.stored_val, dst_int_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        out_v,
        spec.dst_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Unbounded value, bound rule, and evaluation width/type for `check_fast_int_bounds`.
struct FastIntBoundCheckSpec<'ctx, 'b> {
    /// Unbounded `i64` or `i128` arithmetic result.
    val: Value<'ctx, 'b>,
    /// Target overflow/truncation bound rule.
    rule: FastIntBoundRule,
    /// SSA evaluation width of `val`.
    width: FastIntWidth,
    /// MLIR `i64` or `i128` integer type.
    int_ty: Type<'ctx>,
}

/// Computes `(wrapped_value, overflow_i1)` for `FastIntBoundRule` at `spec.width` (`i64` or `i128`).
///
/// # Arguments
///
/// * `spec` - Unbounded value, bound rule, and integer width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn check_fast_int_bounds<'ctx, 'b, 'e: 'b>(
    spec: &FastIntBoundCheckSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    match spec.rule {
        FastIntBoundRule::FullBinary { min_val, max_val } => {
            let min_c = emit_fast_int_const(
                min_val,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let max_c = emit_fast_int_const(
                max_val,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let lt = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, spec.val, min_c, loc),
                prog_ctx.fallback_val,
            );
            let gt = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Sgt, spec.val, max_c, loc),
                prog_ctx.fallback_val,
            );
            (
                spec.val,
                append_val(block, arith::ori(lt, gt, loc), prog_ctx.fallback_val),
            )
        }
        FastIntBoundRule::PicModulo { modulus } => {
            let mod_c = emit_fast_int_const(
                modulus,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let neg_mod_c = emit_fast_int_const(
                -modulus,
                spec.width,
                spec.int_ty,
                block,
                prog_ctx,
                state,
                loc,
            );
            let ge_hi = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Sge, spec.val, mod_c, loc),
                prog_ctx.fallback_val,
            );
            let le_lo = append_val(
                block,
                arith::cmpi(
                    state.ctx.raw(),
                    CmpiPredicate::Sle,
                    spec.val,
                    neg_mod_c,
                    loc,
                ),
                prog_ctx.fallback_val,
            );
            let ov = append_val(block, arith::ori(ge_hi, le_lo, loc), prog_ctx.fallback_val);
            let wrapped = append_val(
                block,
                arith::remsi(spec.val, mod_c, loc),
                prog_ctx.fallback_val,
            );
            (wrapped, ov)
        }
    }
}

/// Place, storage byte width, signedness, and target SSA width/type for `eval_fast_int_load_binary`.
struct FastIntBinaryLoadSpec<'a, 'ctx> {
    /// Source binary `HirPlace`.
    place: &'a HirPlace,
    /// Storage byte width (`1`, `2`, `4`, or `8`).
    byte_width: u8,
    /// Source signedness.
    sign: Signedness,
    /// Target SSA evaluation width (`I64` or `I128`).
    width: FastIntWidth,
    /// Target MLIR integer type (`i64` or `i128`).
    int_ty: Type<'ctx>,
}

/// Loads a native-endian binary integer place and extends it to `spec.int_ty`.
///
/// # Arguments
///
/// * `spec` - Source binary place, byte width, signedness, and target SSA width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn eval_fast_int_load_binary<'ctx, 'b, 'e: 'b>(
    spec: &FastIntBinaryLoadSpec<'_, 'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let pv = lower_place_view_ok(spec.place, block, prog_ctx, state);
    let bits = u32::from(spec.byte_width) * 8;
    let mem_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), bits).into();
    let loaded = append_val(
        block,
        llvm::load(
            state.ctx.raw(),
            pv.ptr,
            mem_ty,
            loc,
            llvm::LoadStoreOptions::new(),
        ),
        prog_ctx.fallback_val,
    );
    if spec.width == FastIntWidth::I64 && spec.byte_width == 8 {
        return loaded;
    }
    let ext = match spec.sign {
        Signedness::Signed => arith::extsi(loaded, spec.int_ty, loc),
        Signedness::Unsigned => arith::extui(loaded, spec.int_ty, loc),
    };
    append_val(block, ext, prog_ctx.fallback_val)
}

/// Evaluates a `FastIntExpr` into `(value, div_by_zero_i1)` at `width` (`i64` or `i128`).
///
/// # Arguments
///
/// * `expr` - Classified inline integer expression node.
/// * `width` - SSA evaluation width (`I64` or `I128`).
/// * `int_ty` - Corresponding MLIR integer type (`i64` or `i128`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand place or `EC-ARGUMENT-FUNCTION` hook lowering fails.
fn eval_fast_int<'ctx, 'b, 'e: 'b>(
    expr: &FastIntExpr<'_>,
    width: FastIntWidth,
    int_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let i1_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    match expr {
        FastIntExpr::Const(n) => Ok((
            emit_fast_int_const(*n, width, int_ty, block, prog_ctx, state, loc),
            false_i1,
        )),
        FastIntExpr::LoadBinary {
            place,
            byte_width,
            sign,
        } => Ok((
            eval_fast_int_load_binary(
                &FastIntBinaryLoadSpec {
                    place,
                    byte_width: *byte_width,
                    sign: *sign,
                    width,
                    int_ty,
                },
                block,
                prog_ctx,
                state,
                loc,
            ),
            false_i1,
        )),
        FastIntExpr::Neg(inner) => {
            let (v, dz) = eval_fast_int_ok(inner, width, int_ty, block, prog_ctx, state, loc);
            let z = emit_fast_int_const(0, width, int_ty, block, prog_ctx, state, loc);
            finish_ok(
                (
                    append_val(block, arith::subi(z, v, loc), prog_ctx.fallback_val),
                    dz,
                ),
                state,
            )
        }
        FastIntExpr::Binary { op, lhs, rhs } => {
            let (lv, l_dz) = eval_fast_int_ok(lhs, width, int_ty, block, prog_ctx, state, loc);
            let (rv, r_dz) = eval_fast_int_ok(rhs, width, int_ty, block, prog_ctx, state, loc);
            let dz = append_val(block, arith::ori(l_dz, r_dz, loc), prog_ctx.fallback_val);
            finish_ok(
                emit_fast_int_binop(
                    &FastIntBinOpSpec {
                        op: *op,
                        operands: (lv, rv),
                        dz,
                        width,
                        int_ty,
                    },
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                state,
            )
        }
        FastIntExpr::IntModRem {
            semantics,
            dividend,
            divisor,
            location_sym,
            span,
        } => {
            let (lv, l_dz) = eval_fast_int_ok(dividend, width, int_ty, block, prog_ctx, state, loc);
            let (rv, r_dz) = eval_fast_int_ok(divisor, width, int_ty, block, prog_ctx, state, loc);
            let dz = append_val(block, arith::ori(l_dz, r_dz, loc), prog_ctx.fallback_val);
            let ec_opt = prog_ctx.has_ec_tracking.then_some((*location_sym, *span));
            let m_loc = state.loc_or_unknown(*span);
            let rem_val = keep_ok(
                emit_fast_int_mod_rem(
                    &FastIntModRemSpec {
                        operands: (lv, rv),
                        semantics: *semantics,
                        ec_opt,
                        width,
                        int_ty,
                    },
                    block,
                    prog_ctx,
                    state,
                    m_loc,
                ),
                prog_ctx.fallback_val,
                state,
            );
            finish_ok((rem_val, dz), state)
        }
    }
}

/// Evaluates [`eval_fast_int`] while recording any [`CoblangError`] into `state.deferred_error`.
///
/// # Arguments
///
/// * `expr` - Classified inline integer expression node.
/// * `width` - SSA evaluation width (`I64` or `I128`).
/// * `int_ty` - Corresponding MLIR integer type (`i64` or `i128`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn eval_fast_int_ok<'ctx, 'b, 'e: 'b>(
    expr: &FastIntExpr<'_>,
    width: FastIntWidth,
    int_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let res = eval_fast_int(expr, width, int_ty, block, prog_ctx, state, loc);
    keep_ok(res, (prog_ctx.fallback_val, prog_ctx.fallback_val), state)
}

/// Operator, operand SSA pair, upstream divide-by-zero flag, and width for `emit_fast_int_binop`.
struct FastIntBinOpSpec<'ctx, 'b> {
    /// Binary integer operator.
    op: FastIntBinOp,
    /// `(lhs, rhs)` evaluated SSA values.
    operands: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Accumulated upstream divide-by-zero `i1` flag.
    dz: Value<'ctx, 'b>,
    /// SSA integer width (`I64` or `I128`).
    width: FastIntWidth,
    /// MLIR integer type matching `width`.
    int_ty: Type<'ctx>,
}

/// Emits a binary `FastIntBinOp` (`Add`, `Sub`, `Mul`, or zero-guarded `Div`) at `spec.width`.
///
/// # Arguments
///
/// * `spec` - Operator, operand SSA pair, divide-by-zero flag, and integer width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fast_int_binop<'ctx, 'b, 'e: 'b>(
    spec: &FastIntBinOpSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (lv, rv) = spec.operands;
    match spec.op {
        FastIntBinOp::Add => (
            append_val(block, arith::addi(lv, rv, loc), prog_ctx.fallback_val),
            spec.dz,
        ),
        FastIntBinOp::Sub => (
            append_val(block, arith::subi(lv, rv, loc), prog_ctx.fallback_val),
            spec.dz,
        ),
        FastIntBinOp::Mul => (
            append_val(block, arith::muli(lv, rv, loc), prog_ctx.fallback_val),
            spec.dz,
        ),
        FastIntBinOp::Div => {
            let z = emit_fast_int_const(0, spec.width, spec.int_ty, block, prog_ctx, state, loc);
            let one = emit_fast_int_const(1, spec.width, spec.int_ty, block, prog_ctx, state, loc);
            let is_zero = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rv, z, loc),
                prog_ctx.fallback_val,
            );
            let safe_den = append_val(
                block,
                arith::select(is_zero, one, rv, loc),
                prog_ctx.fallback_val,
            );
            let q = append_val(
                block,
                arith::divsi(lv, safe_den, loc),
                prog_ctx.fallback_val,
            );
            let all_dz = append_val(
                block,
                arith::ori(spec.dz, is_zero, loc),
                prog_ctx.fallback_val,
            );
            (q, all_dz)
        }
    }
}

/// Operands, sign rule, optional `EC-ARGUMENT-FUNCTION` metadata, and integer width for `emit_fast_int_mod_rem`.
pub(crate) struct FastIntModRemSpec<'ctx, 'b> {
    /// `(dividend, divisor)` integer SSA values (`i64` or `i128`).
    pub(crate) operands: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    /// Floored (`MOD`) vs truncating (`REM`) sign rule.
    pub(crate) semantics: ModuloSemantics,
    /// Optional `(location_sym, span)` emitted when `prog_ctx.has_ec_tracking` is active.
    pub(crate) ec_opt: Option<(coblang_common::SymbolId, SourceSpan)>,
    /// SSA integer width (`I64` or `I128`).
    pub(crate) width: FastIntWidth,
    /// MLIR integer type matching `width`.
    pub(crate) int_ty: Type<'ctx>,
}

/// Emits inline `FUNCTION MOD(lv, rv)` (`FlooredIsoMod`) or `FUNCTION REM(lv, rv)` (`TruncatedIsoRem`),
///
/// guarding `rv == 0` (yielding `0`, plus `EC-ARGUMENT-FUNCTION` when `spec.ec_opt` is `Some`) and `rv == -1` (avoiding `INT_MIN % -1` UB).
///
/// # Arguments
///
/// * `spec` - Dividend/divisor SSA pair, modulo sign rule, optional EC metadata, and width/type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if emitting the `EC-ARGUMENT-FUNCTION` notification fails.
pub(crate) fn emit_fast_int_mod_rem<'ctx, 'b, 'e: 'b>(
    spec: &FastIntModRemSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lv, rv) = spec.operands;
    let zero = emit_fast_int_const(0, spec.width, spec.int_ty, block, prog_ctx, state, loc);
    let one = emit_fast_int_const(1, spec.width, spec.int_ty, block, prog_ctx, state, loc);
    let neg_one = emit_fast_int_const(-1, spec.width, spec.int_ty, block, prog_ctx, state, loc);
    let is_zero = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rv, zero, loc),
        prog_ctx.fallback_val,
    );
    if let Some((loc_sym, span)) = spec.ec_opt {
        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        keep_unit(
            crate::lower_m13::emit_note_ec_argument_function(
                loc_sym, span, &then_blk, prog_ctx, state, loc,
            ),
            state,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
        let _ignored = block.append_operation(scf::r#if(is_zero, &[], then_reg, else_reg, loc));
    }
    let is_neg_one = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rv, neg_one, loc),
        prog_ctx.fallback_val,
    );
    let trivial_den = append_val(
        block,
        arith::ori(is_zero, is_neg_one, loc),
        prog_ctx.fallback_val,
    );
    let safe_den = append_val(
        block,
        arith::select(trivial_den, one, rv, loc),
        prog_ctx.fallback_val,
    );
    let r = append_val(
        block,
        arith::remsi(lv, safe_den, loc),
        prog_ctx.fallback_val,
    );
    match spec.semantics {
        ModuloSemantics::TruncatedIsoRem => Ok(r),
        ModuloSemantics::FlooredIsoMod => {
            let non_zero = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, r, zero, loc),
                prog_ctx.fallback_val,
            );
            let xor_rb = append_val(block, arith::xori(r, rv, loc), prog_ctx.fallback_val);
            let opp_sign = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, xor_rb, zero, loc),
                prog_ctx.fallback_val,
            );
            let needs_adj = append_val(
                block,
                arith::andi(non_zero, opp_sign, loc),
                prog_ctx.fallback_val,
            );
            let adj_r = append_val(block, arith::addi(r, rv, loc), prog_ctx.fallback_val);
            finish_ok(
                append_val(
                    block,
                    arith::select(needs_adj, adj_r, r, loc),
                    prog_ctx.fallback_val,
                ),
                state,
            )
        }
    }
}

/// Emits an `i64` or `i128` constant matching `width`.
///
/// # Arguments
///
/// * `val` - Constant value in `i128`.
/// * `width` - Target [`FastIntWidth`].
/// * `int_ty` - MLIR integer type matching `width`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fast_int_const<'ctx, 'b, 'e: 'b>(
    val: i128,
    width: FastIntWidth,
    int_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    match width {
        FastIntWidth::I64 => emit_i64(i64::try_from(val).unwrap_or(0), block, prog_ctx, state, loc),
        FastIntWidth::I128 => emit_i128_const(val, int_ty, block, prog_ctx, state, loc),
    }
}

/// Emits an exact `i128` constant in `block` from two `i64` halves (`lo`, `hi`).
///
/// # Arguments
///
/// * `val` - Constant `i128` value.
/// * `i128_ty` - MLIR `i128` integer type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_i128_const<'ctx, 'b, 'e: 'b>(
    val: i128,
    i128_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    if let Ok(fits_i64) = i64::try_from(val) {
        if fits_i64 >= 0 {
            let op = arith::constant(
                state.ctx.raw(),
                IntegerAttribute::new(i128_ty, fits_i64).into(),
                loc,
            );
            return append_val(block, op, prog_ctx.fallback_val);
        }
        let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
        let c64 = append_val(
            block,
            arith::constant(
                state.ctx.raw(),
                IntegerAttribute::new(i64_ty, fits_i64).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        );
        return append_val(
            block,
            arith::extsi(c64, i128_ty, loc),
            prog_ctx.fallback_val,
        );
    }
    let raw_bytes = val.to_le_bytes();
    let low_bits = raw_bytes
        .get(..8)
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map_or(0, i64::from_le_bytes);
    let high_bits = raw_bytes
        .get(8..)
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map_or(0, i64::from_le_bytes);
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let low_v64 = append_val(
        block,
        arith::constant(
            state.ctx.raw(),
            IntegerAttribute::new(i64_ty, low_bits).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let high_v64 = append_val(
        block,
        arith::constant(
            state.ctx.raw(),
            IntegerAttribute::new(i64_ty, high_bits).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let low_ext = append_val(
        block,
        arith::extui(low_v64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let high_ext = append_val(
        block,
        arith::extui(high_v64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let c64 = append_val(
        block,
        arith::constant(
            state.ctx.raw(),
            IntegerAttribute::new(i128_ty, 64).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let high_shifted = append_val(
        block,
        arith::shli(high_ext, c64, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::ori(high_shifted, low_ext, loc),
        prog_ctx.fallback_val,
    )
}

/// Classifies the [`NegZeroPolicy`] for an unrounded in-place `ADD rhs TO dst` or `SUBTRACT rhs FROM dst`.
///
/// # Arguments
///
/// * `dst` - Target receiving place.
/// * `rnd` - Target rounding mode.
/// * `has_se` - Whether `ON SIZE ERROR` / `NOT ON SIZE ERROR` is attached.
/// * `expr` - Assigned binary expression.
fn classify_inplace_add_sub_policy(
    dst: &HirPlace,
    rnd: HirRounding,
    has_se: bool,
    expr: &HirExpr,
) -> NegZeroPolicy {
    if rnd != HirRounding::Truncate {
        return NegZeroPolicy::NormalizePositiveZero;
    }
    let HirExpr::Binary { op, lhs, rhs, .. } = expr else {
        return NegZeroPolicy::NormalizePositiveZero;
    };
    if !matches!(op, HirBinOp::Add | HirBinOp::Sub) {
        return NegZeroPolicy::NormalizePositiveZero;
    }
    let same_place = |e: &HirExpr| {
        matches!(
            e,
            HirExpr::Place(p)
                if (p.item, &p.subscripts, &p.refmod) == (dst.item, &dst.subscripts, &dst.refmod)
        )
    };
    let other_op = if same_place(lhs) {
        rhs.as_ref()
    } else if *op == HirBinOp::Add && same_place(rhs) {
        lhs.as_ref()
    } else {
        return NegZeroPolicy::NormalizePositiveZero;
    };
    match &dst.effective_ty {
        HirType::ZonedDecimal { .. } => NegZeroPolicy::PreserveExistingNegZero,
        HirType::PackedDecimal {
            digits,
            scale,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
            ..
        } if !has_se
            && scale.get() == 0
            && (digits.get() & 1) == 0
            && is_small_int_addend(other_op) =>
        {
            NegZeroPolicy::PackedIntByteCapacity
        }
        _ => NegZeroPolicy::NormalizePositiveZero,
    }
}

/// Returns `true` when `rhs` is an unscaled 32-bit integer operand (`scale == 0`, `digits <= 9`) eligible for `cob_add_packed_int`.
///
/// # Arguments
///
/// * `rhs` - Right-hand side [`HirExpr`].
const fn is_small_int_addend(rhs: &HirExpr) -> bool {
    match rhs {
        HirExpr::Place(rp) => match &rp.effective_ty {
            HirType::ZonedDecimal { digits, scale, .. }
            | HirType::PackedDecimal { digits, scale, .. }
            | HirType::BinaryInt { digits, scale, .. } => scale.get() == 0 && digits.get() <= 9,
            _ => false,
        },
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } => scale.get() == 0,
        _ => false,
    }
}

/// Maps [`HirRounding`] to `coblang_decimal::RoundingMode`.
///
/// # Arguments
///
/// * `r` - HIR rounding mode.
const fn map_hir_rounding(r: HirRounding) -> coblang_decimal::RoundingMode {
    match r {
        HirRounding::Truncate => coblang_decimal::RoundingMode::Truncation,
        HirRounding::NearestAwayFromZero => coblang_decimal::RoundingMode::NearestAwayFromZero,
        HirRounding::NearestEven => coblang_decimal::RoundingMode::NearestEven,
        HirRounding::NearestTowardZero => coblang_decimal::RoundingMode::NearestTowardZero,
        HirRounding::Prohibited => coblang_decimal::RoundingMode::Prohibited,
        HirRounding::TowardGreater => coblang_decimal::RoundingMode::TowardGreater,
        HirRounding::TowardLesser => coblang_decimal::RoundingMode::TowardLesser,
        HirRounding::AwayFromZero => coblang_decimal::RoundingMode::AwayFromZero,
    }
}

/// Emits an `scf.if` branch for `ON SIZE ERROR` / `NOT ON SIZE ERROR` (or `OVERFLOW` / `EXCEPTION`).
///
/// # Arguments
///
/// * `cond_i1` - Boolean `i1` size-error condition.
/// * `on_se` - Statements executed when size error occurred.
/// * `not_se` - Statements executed when no size error occurred.
/// * `loc` - Source location.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering any nested handler statement fails.
pub(crate) fn emit_size_error_branch<'ctx, 'b, 'e: 'b>(
    cond_i1: Value<'ctx, 'b>,
    on_se: &[HirStmt],
    not_se: &[HirStmt],
    loc: Location<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    lower_stmt_slice_ok(on_se, &then_blk, prog_ctx, state);
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    lower_stmt_slice_ok(not_se, &else_blk, prog_ctx, state);
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

    let _ignored = block.append_operation(scf::r#if(cond_i1, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Pushes `LENGTH OF place` onto the runtime `DecimalEvalStack`.
///
/// # Arguments
///
/// * `pl` - Target place whose byte length is queried.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if place view lowering or decimal push dispatch fails.
fn emit_length_of_decimal<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let pv = lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
    let eff_len = keep_ok(
        crate::lower_m11::effective_place_call_len(pl, pv.len_i64, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        eff_len,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
    let (sp_ptr, sp_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[scratch_ptr, eight, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Evaluates an unsigned bitwise or shift/rotate operator (`B-AND`, `B-OR`, `B-XOR`, `B-LEFT`, `B-RIGHT`, `B-SHIFT-*`) onto the decimal stack.
///
/// # Arguments
///
/// * `op` - Bitwise or shift/rotate [`HirBinOp`].
/// * `lhs` - Left-hand operand expression.
/// * `rhs` - Right-hand operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if operand `i64` evaluation or decimal push dispatch fails.
fn emit_bitwise_decimal<'ctx, 'b, 'e: 'b>(
    op: HirBinOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let raw_l = eval_expr_as_i64_ok(lhs, block, prog_ctx, state);
    let raw_r = eval_expr_as_i64_ok(rhs, block, prog_ctx, state);
    let res_i64 = match op {
        HirBinOp::BitAnd | HirBinOp::BitOr | HirBinOp::BitXor => {
            let mask32 = emit_i64(0xFFFF_FFFF, block, prog_ctx, state, loc);
            let lv = append_val(block, arith::andi(raw_l, mask32, loc), raw_l);
            let rv = append_val(block, arith::andi(raw_r, mask32, loc), raw_r);
            let bit_op = if op == HirBinOp::BitAnd {
                arith::andi(lv, rv, loc)
            } else if op == HirBinOp::BitOr {
                arith::ori(lv, rv, loc)
            } else {
                arith::xori(lv, rv, loc)
            };
            append_val(block, bit_op, lv)
        }
        HirBinOp::BitShiftLeft | HirBinOp::BitShiftRight => {
            let c63 = emit_i64(63, block, prog_ctx, state, loc);
            let sh = append_val(block, arith::andi(raw_r, c63, loc), raw_r);
            let sh_op = if op == HirBinOp::BitShiftLeft {
                arith::shli(raw_l, sh, loc)
            } else {
                arith::shrui(raw_l, sh, loc)
            };
            append_val(block, sh_op, raw_l)
        }
        _ => {
            let byte_w = match lhs {
                HirExpr::Place(pl) => pl
                    .effective_ty
                    .static_byte_size_for_target(state.pointer_width)
                    .clamp(1, 8),
                _ => 8,
            };
            let w_bits = i64::from(byte_w) * 8;
            let w_mask_i64 = if w_bits >= 64 {
                -1_i64
            } else {
                (1_i64 << w_bits) - 1
            };
            let w_mask = emit_i64(w_mask_i64, block, prog_ctx, state, loc);
            let w_val = emit_i64(w_bits, block, prog_ctx, state, loc);
            let w_minus_1 = emit_i64(w_bits - 1, block, prog_ctx, state, loc);
            let lv = append_val(block, arith::andi(raw_l, w_mask, loc), raw_l);
            let r_mod = append_val(block, arith::remui(raw_r, w_val, loc), raw_r);
            let comp_raw = append_val(block, arith::subi(w_val, r_mod, loc), w_val);
            let comp = append_val(block, arith::andi(comp_raw, w_minus_1, loc), comp_raw);
            let (hi, lo) = if op == HirBinOp::BitRotateLeft {
                (
                    append_val(block, arith::shli(lv, r_mod, loc), lv),
                    append_val(block, arith::shrui(lv, comp, loc), lv),
                )
            } else {
                (
                    append_val(block, arith::shrui(lv, r_mod, loc), lv),
                    append_val(block, arith::shli(lv, comp, loc), lv),
                )
            };
            let combined = append_val(block, arith::ori(hi, lo, loc), hi);
            let masked = append_val(block, arith::andi(combined, w_mask, loc), combined);
            let z0 = emit_i64(0, block, prog_ctx, state, loc);
            let is_z = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, r_mod, z0, loc),
                prog_ctx.fallback_val,
            );
            append_val(block, arith::select(is_z, lv, masked, loc), lv)
        }
    };
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        res_i64,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
    let (sp_ptr, sp_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[scratch_ptr, eight, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Pushes a compile-time [`HirConstValue`] onto the runtime `DecimalEvalStack`.
///
/// # Arguments
///
/// * `value` - Constant literal value.
/// * `span` - Literal source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if literal conversion or `DecPushAscii` dispatch fails.
fn emit_decimal_const<'ctx, 'b, 'e: 'b>(
    value: &HirConstValue,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let ascii = crate::lower_m17::const_to_decimal_ascii_m17(
        value,
        prog_ctx.prog.formatting,
        span,
        state.source_map,
        state.interner,
    )?;
    let (p, l) = emit_const_slice(ascii.as_bytes(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushAscii,
        &<[_; 2]>::from((p, l)),
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Returns `true` when `prog` carries the synthetic `marker_name` item emitted by `coblang-sema`.
///
/// # Arguments
///
/// * `prog` - Active [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `marker_name` - Canonical `__COBLANG_*` marker identifier.
fn prog_has_marker_item(prog: &HirProgram, interner: &SymbolInterner, marker_name: &str) -> bool {
    prog.data_items.iter().any(|it| {
        it.name
            .and_then(|s| interner.resolve_canonical(s).ok())
            .is_some_and(|c| c == marker_name)
    })
}

/// Returns `true` when `prog` carries the `-farithmetic-osvs` marker synthesized by `coblang-sema`.
///
/// # Arguments
///
/// * `prog` - Active [`HirProgram`].
/// * `interner` - Symbol interner.
fn prog_has_arith_osvs(prog: &HirProgram, interner: &SymbolInterner) -> bool {
    prog_has_marker_item(prog, interner, "__COBLANG_ARITH_OSVS")
}

/// Returns `true` when `expr` contains at least one [`HirBinOp::Div`] subexpression.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
fn expr_contains_div(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Neg(inner) => expr_contains_div(inner),
        HirExpr::Binary { op, lhs, rhs, .. } => {
            *op == HirBinOp::Div || expr_contains_div(lhs) || expr_contains_div(rhs)
        }
        _ => false,
    }
}

/// Returns the non-negative decimal scale (`0..=38`) of `ty` for OSVS `dmax` computation.
///
/// # Arguments
///
/// * `ty` - Numeric or edited [`HirType`].
const fn osvs_ty_scale(ty: &HirType) -> i16 {
    let raw = match ty {
        HirType::ZonedDecimal { scale, .. }
        | HirType::PackedDecimal { scale, .. }
        | HirType::BinaryInt { scale, .. }
        | HirType::NumericEdited { scale, .. } => scale.get(),
        _ => 0,
    };
    if raw < 0 { 0 } else { raw }
}

/// Computes `max(target_scale + is_rounded)` across all receiving `AssignArith` targets.
///
/// # Arguments
///
/// * `targets` - `(HirPlace, HirRounding)` slice.
fn osvs_targets_hint(targets: &[(HirPlace, HirRounding)]) -> i16 {
    targets
        .iter()
        .map(|(pl, rnd)| {
            osvs_ty_scale(&pl.effective_ty).saturating_add(i16::from(*rnd != HirRounding::Truncate))
        })
        .max()
        .unwrap_or(0)
}

/// Truncates the top operand on `DecimalEvalStack` in-place to `dmax` fractional digits (`0..=20`)
/// while preserving any sticky `SIZE ERROR` / `DIVIDE BY ZERO` status.
///
/// # Arguments
///
/// * `dmax` - Target fractional digit precision (`0..=20`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if constant interning or decimal stack runtime calls fail.
fn emit_osvs_truncate_top_to_scale<'ctx, 'b, 'e: 'b>(
    dmax: i16,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    /// Pre-initialized 20-byte positive packed-decimal zero buffer (`0x0C` sign nibble).
    const ZERO_PACKED: [u8; 20] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0C,
    ];
    let clamped = dmax.clamp(0, 20);
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let twenty = emit_i64(20, block, prog_ctx, state, loc);
    let tmp_ptr = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            state.ctx.raw(),
            twenty,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let (zp_ptr, _) = emit_const_slice(&ZERO_PACKED, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[tmp_ptr, zp_ptr, twenty],
        block,
        prog_ctx,
        state,
        loc,
    );
    let tmp_spec = make_runtime_field_spec(
        HirType::PackedDecimal {
            digits: DigitCount::try_new(38).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::try_new(clamped).unwrap_or(ScaleFactor::ZERO),
            sign: Signedness::Signed,
            unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
        },
        prog_ctx.prog.formatting,
    );
    let (sp_ptr, sp_len) = emit_spec_slice(&tmp_spec, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[tmp_ptr, twenty, sp_ptr, sp_len, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    let (zero_asc_p, zero_asc_l) = emit_const_slice(b"0", block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushAscii,
        &<[_; 2]>::from((zero_asc_p, zero_asc_l)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let mul_op = emit_i32(
        DecimalArithOp::Mul.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecBinop,
        &[mul_op],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[tmp_ptr, twenty, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    let add_op = emit_i32(
        DecimalArithOp::Add.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecBinop,
        &[add_op],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Computes the maximum decimal scale across all leaf operands (`Place` and `Const`) of `expr`.
///
/// # Arguments
///
/// * `expr` - Root numeric [`HirExpr`].
#[must_use]
fn osvs_max_leaf_scale(expr: &HirExpr) -> i16 {
    match expr {
        HirExpr::Place(pl) => osvs_ty_scale(&pl.effective_ty),
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } => scale.get().max(0),
        HirExpr::Neg(inner) => osvs_max_leaf_scale(inner),
        HirExpr::Binary { lhs, rhs, .. } => osvs_max_leaf_scale(lhs).max(osvs_max_leaf_scale(rhs)),
        _ => 0,
    }
}

/// Evaluates an arithmetic expression under IBM/OSVS intermediate decimal truncation rules (`max(ls - rs, dmax)`).
///
/// # Arguments
///
/// * `expr` - Numeric expression node.
/// * `dmax` - Precomputed `max(target_hint, osvs_max_leaf_scale(expr))` floor (`0..=20`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if operand evaluation or OSVS truncation lowering fails.
fn emit_decimal_expr_osvs<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    dmax: i16,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<i16> {
    let loc = state.loc_or_unknown(expr_span(expr));
    match expr {
        HirExpr::Place(pl) => {
            keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
            Ok(osvs_ty_scale(&pl.effective_ty))
        }
        HirExpr::Const { value, .. } => {
            keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
            let sc = match value {
                HirConstValue::Decimal { scale, .. } => scale.get().max(0),
                _ => 0,
            };
            Ok(sc)
        }
        HirExpr::Neg(inner) => {
            let sc = keep_ok(
                emit_decimal_expr_osvs(inner, dmax, block, prog_ctx, state),
                0,
                state,
            );
            let _ignored = emit_rt_call(RtDispatchTarget::DecNeg, &[], block, prog_ctx, state, loc);
            Ok(sc)
        }
        HirExpr::Binary {
            op: op @ (HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul | HirBinOp::Div),
            lhs,
            rhs,
            ..
        } => {
            let ls = keep_ok(
                emit_decimal_expr_osvs(lhs, dmax, block, prog_ctx, state),
                0,
                state,
            );
            let rs = keep_ok(
                emit_decimal_expr_osvs(rhs, dmax, block, prog_ctx, state),
                0,
                state,
            );
            let dop = match op {
                HirBinOp::Add => DecimalArithOp::Add,
                HirBinOp::Sub => DecimalArithOp::Sub,
                HirBinOp::Mul => DecimalArithOp::Mul,
                _ => DecimalArithOp::Div,
            };
            let op_v = emit_i32(dop.to_abi_code(), block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecBinop,
                &[op_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            let res_sc = match op {
                HirBinOp::Add | HirBinOp::Sub => ls.max(rs),
                HirBinOp::Mul => ls.saturating_add(rs).min(38),
                _ => {
                    let div_sc = ls.saturating_sub(rs).max(dmax).clamp(0, 20);
                    keep_unit(
                        emit_osvs_truncate_top_to_scale(div_sc, block, prog_ctx, state, loc),
                        state,
                    );
                    div_sc
                }
            };
            Ok(res_sc)
        }
        _ => {
            keep_unit(emit_decimal_expr(expr, block, prog_ctx, state), state);
            finish_ok(0, state)
        }
    }
}

/// Pushes an arbitrary numeric [`HirExpr`] onto the runtime `DecimalEvalStack`.
///
/// # Arguments
///
/// * `expr` - Numeric expression node.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering `expr` onto the decimal evaluator stack fails.
pub(crate) fn emit_decimal_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(expr_span(expr));
    match expr {
        HirExpr::Place(pl) => {
            let pv = lower_place_view(pl, block, prog_ctx, state)?;
            let (sp_ptr, sp_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecPushField,
                &[pv.ptr, pv.len_i64, sp_ptr, sp_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(())
        }
        HirExpr::Const { value, span } => {
            emit_decimal_const(value, *span, block, prog_ctx, state, loc)
        }
        HirExpr::Neg(operand) => {
            emit_decimal_expr(operand, block, prog_ctx, state)?;
            let _ignored = emit_rt_call(RtDispatchTarget::DecNeg, &[], block, prog_ctx, state, loc);
            Ok(())
        }
        HirExpr::Binary { op, lhs, rhs, span } => {
            let dop = match op {
                HirBinOp::Add => DecimalArithOp::Add,
                HirBinOp::Sub => DecimalArithOp::Sub,
                HirBinOp::Mul => DecimalArithOp::Mul,
                HirBinOp::Div => DecimalArithOp::Div,
                HirBinOp::Pow => DecimalArithOp::Pow,
                HirBinOp::BitAnd
                | HirBinOp::BitOr
                | HirBinOp::BitXor
                | HirBinOp::BitShiftLeft
                | HirBinOp::BitShiftRight
                | HirBinOp::BitRotateLeft
                | HirBinOp::BitRotateRight => {
                    return emit_bitwise_decimal(*op, lhs, rhs, block, prog_ctx, state, loc);
                }
                HirBinOp::Concat => {
                    return Err(unimpl(
                        FeatureTag::FeatureStringInspect,
                        "string concatenation `&`",
                        state.source_map,
                        *span,
                    ));
                }
            };
            keep_unit(emit_decimal_expr(lhs, block, prog_ctx, state), state);
            keep_unit(emit_decimal_expr(rhs, block, prog_ctx, state), state);
            let op_v = emit_i32(
                encode_dec_binop_abi_code(prog_ctx.prog.arithmetic_mode, dop),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::DecBinop,
                &[op_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(())
        }
        HirExpr::CallFunction { name, args, span } => {
            emit_call_function_decimal(*name, args, *span, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => {
            if keep_ok(
                crate::lower_m20::try_emit_m12_call_decimal(c, block, prog_ctx, state, loc),
                false,
                state,
            ) {
                return finish_ok((), state);
            }
            crate::lower_m12::emit_m12_call_decimal(c, block, prog_ctx, state, loc)
        }
        HirExpr::M20(m) => crate::lower_m20::emit_m20_decimal_expr(m, block, prog_ctx, state, loc),
        HirExpr::LengthOf(pl) => emit_length_of_decimal(pl, block, prog_ctx, state, loc),
        HirExpr::AddressOf(pl) => emit_address_of_decimal(pl, block, prog_ctx, state, loc),
    }
}

/// Lowers `HirExpr::CallFunction` onto the runtime decimal stack or reports an unimplemented intrinsic.
///
/// # Arguments
///
/// * `name` - Interned intrinsic function name.
/// * `args` - Argument expression slice.
/// * `span` - Call [`SourceSpan`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if the intrinsic is unsupported or argument lowering fails.
fn emit_call_function_decimal<'ctx, 'b, 'e: 'b>(
    name: coblang_common::SymbolId,
    args: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let fname = state
        .interner
        .resolve_canonical(name)
        .unwrap_or("INTRINSIC");
    if keep_ok(
        crate::lower_m20::try_emit_m20_intrinsic_decimal(fname, args, block, prog_ctx, state, loc),
        false,
        state,
    ) {
        return finish_ok((), state);
    }
    Err(unimpl(
        FeatureTag::FeatureIntrinsics,
        format!("FUNCTION {fname}"),
        state.source_map,
        span,
    ))
}

/// Packs `(iso_arithmetic_mode << 8) | dop.to_abi_code()` for [`RtDispatchTarget::DecBinop`].
///
/// # Arguments
///
/// * `mode` - Program [`coblang_hir::HirArithmeticMode`].
/// * `dop` - [`DecimalArithOp`] operator code.
#[must_use]
const fn encode_dec_binop_abi_code(
    mode: coblang_hir::HirArithmeticMode,
    dop: DecimalArithOp,
) -> i32 {
    let iso_mode_code = match mode {
        coblang_hir::HirArithmeticMode::Native => 0,
        coblang_hir::HirArithmeticMode::Standard => 1,
        coblang_hir::HirArithmeticMode::StandardBinary => 2,
        coblang_hir::HirArithmeticMode::StandardDecimal => 3,
    };
    (iso_mode_code << 8) | dop.to_abi_code()
}

/// Pushes `ADDRESS OF place` as an unsigned 64-bit integer onto the decimal evaluator stack.
///
/// # Arguments
///
/// * `pl` - Target [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if address resolution or decimal push dispatch fails.
fn emit_address_of_decimal<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let addr_ptr = crate::lower_m11::eval_address_of_place(pl, block, prog_ctx, state)?;
    let addr_i64 = crate::lower_m11::emit_ptr_to_i64(addr_ptr, block, prog_ctx, state, loc);
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        addr_i64,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        prog_ctx.prog.formatting,
    );
    let (sp_ptr, sp_len) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[scratch_ptr, eight, sp_ptr, sp_len],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Loads an unscaled `HirType::Index` or native `HirType::BinaryInt` place directly as an `i64` SSA value when eligible.
///
/// # Arguments
///
/// * `pl` - Candidate [`HirPlace`].
/// * `i64_ty` - 64-bit integer MLIR type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if place view lowering fails.
fn try_eval_unscaled_place_as_i64<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    i64_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    if pl.refmod.is_some() {
        return Ok(None);
    }
    if pl.effective_ty == HirType::Index {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        let elem_bytes = prog_ctx
            .storage
            .items
            .get(pl.item.as_u32() as usize)
            .and_then(Option::as_ref)
            .map_or(state.pointer_width.as_u32(), |it| it.elem_byte_len);
        if elem_bytes == 4 {
            let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
            let loaded32 = append_val(
                block,
                llvm::load(
                    state.ctx.raw(),
                    pv.ptr,
                    i32_ty,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                prog_ctx.fallback_val,
            );
            return Ok(Some(append_val(
                block,
                arith::extsi(loaded32, i64_ty, loc),
                prog_ctx.fallback_val,
            )));
        }
        return Ok(Some(append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                pv.ptr,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        )));
    }
    if let HirType::BinaryInt {
        byte_width: bw @ (1 | 2 | 4 | 8),
        scale,
        sign,
        endian: BinaryEndianness::Native,
        ..
    } = &pl.effective_ty
        && scale.get() == 0
    {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        let mem_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), u32::from(*bw) * 8).into();
        let loaded = append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                pv.ptr,
                mem_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        if *bw == 8 {
            return Ok(Some(loaded));
        }
        let ext = match sign {
            Signedness::Signed => arith::extsi(loaded, i64_ty, loc),
            Signedness::Unsigned => arith::extui(loaded, i64_ty, loc),
        };
        return Ok(Some(append_val(block, ext, prog_ctx.fallback_val)));
    }
    finish_ok(None, state)
}

/// Evaluates `expr` as a signed `i64` SSA value (for subscripts, `RefMod` offsets/lengths, and exit codes).
///
/// # Arguments
///
/// * `expr` - Integer-valued expression node.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`CoblangError`] if operand lowering fails.
pub(crate) fn eval_expr_as_i64<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(expr_span(expr));
    if let HirExpr::LengthOf(pl) = expr {
        let pv = lower_place_view_allow_null_ok(pl, block, prog_ctx, state);
        return crate::lower_m11::effective_place_call_len(
            pl, pv.len_i64, block, prog_ctx, state, loc,
        );
    }
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    if let HirExpr::Const {
        value: HirConstValue::Decimal { text, scale, sign },
        ..
    } = expr
        && scale.get() == 0
    {
        let trimmed = state.interner.resolve_original(*text).unwrap_or("").trim();
        let is_neg = *sign == coblang_hir::HirDecimalSign::Negative || trimmed.starts_with('-');
        if let Ok(mag) = trimmed.trim_start_matches(['+', '-']).parse::<i64>() {
            let v = if is_neg { -mag } else { mag };
            return Ok(emit_i64(v, block, prog_ctx, state, loc));
        }
    }
    if let HirExpr::Place(pl) = expr
        && let Some(val) = keep_ok(
            try_eval_unscaled_place_as_i64(pl, i64_ty, block, prog_ctx, state, loc),
            None,
            state,
        )
    {
        return Ok(val);
    }
    if let HirExpr::Neg(inner) = expr
        && expr_is_unscaled_integer(inner)
    {
        let inner_v = eval_expr_as_i64_ok(inner, block, prog_ctx, state);
        let zero_v = emit_i64(0, block, prog_ctx, state, loc);
        return Ok(append_val(
            block,
            arith::subi(zero_v, inner_v, loc),
            prog_ctx.fallback_val,
        ));
    }
    if let HirExpr::Binary {
        op: op @ (HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul),
        lhs,
        rhs,
        ..
    } = expr
        && expr_is_unscaled_integer(lhs)
        && expr_is_unscaled_integer(rhs)
    {
        let lv = eval_expr_as_i64_ok(lhs, block, prog_ctx, state);
        let rv = eval_expr_as_i64_ok(rhs, block, prog_ctx, state);
        let bin = match op {
            HirBinOp::Add => arith::addi(lv, rv, loc),
            HirBinOp::Sub => arith::subi(lv, rv, loc),
            _ => arith::muli(lv, rv, loc),
        };
        return finish_ok(append_val(block, bin, prog_ctx.fallback_val), state);
    }
    if let HirExpr::M12Call(call) = expr
        && let Some((sem, lhs, rhs)) = match_unscaled_mod_rem_call(call)
        && expr_is_unscaled_integer(lhs)
        && expr_is_unscaled_integer(rhs)
    {
        let lv = eval_expr_as_i64_ok(lhs, block, prog_ctx, state);
        let rv = eval_expr_as_i64_ok(rhs, block, prog_ctx, state);
        let ec_opt = prog_ctx
            .has_ec_tracking
            .then_some((call.location_sym, call.span));
        let m_loc = state.loc_or_unknown(call.span);
        return emit_fast_int_mod_rem(
            &FastIntModRemSpec {
                operands: (lv, rv),
                semantics: sem,
                ec_opt,
                width: FastIntWidth::I64,
                int_ty: i64_ty,
            },
            block,
            prog_ctx,
            state,
            m_loc,
        );
    }

    eval_expr_as_i64_slow(expr, block, prog_ctx, state, loc)
}

/// Extracts `(ModuloSemantics, lhs, rhs)` if `call` is an un-refmodded `FUNCTION MOD(a, b)` or `FUNCTION REM(a, b)`.
///
/// # Arguments
///
/// * `call` - Candidate [`HirM12FunctionCall`].
#[must_use]
const fn match_unscaled_mod_rem_call(
    call: &HirM12FunctionCall,
) -> Option<(ModuloSemantics, &HirExpr, &HirExpr)> {
    if call.refmod.is_some() {
        return None;
    }
    let HirM12Callee::Intrinsic { abi_code } = call.callee else {
        return None;
    };
    let sem = if abi_code == IntrinsicId::Mod.to_abi_code() {
        ModuloSemantics::FlooredIsoMod
    } else if abi_code == IntrinsicId::Rem.to_abi_code() {
        ModuloSemantics::TruncatedIsoRem
    } else {
        return None;
    };
    let [HirM12Arg::Expr(lhs), HirM12Arg::Expr(rhs)] = call.args.as_slice() else {
        return None;
    };
    Some((sem, lhs, rhs))
}

/// Returns `true` when `expr` evaluates to an unscaled (`scale == 0`) integer or index value without fractional rounding.
///
/// # Arguments
///
/// * `expr` - Candidate HIR expression.
#[must_use]
fn expr_is_unscaled_integer(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Decimal { scale, .. },
            ..
        } => scale.get() == 0,
        HirExpr::LengthOf(_)
        | HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            ..
        } => true,
        HirExpr::Place(pl) if pl.refmod.is_none() => match &pl.effective_ty {
            HirType::Index => true,
            HirType::BinaryInt { scale, .. }
            | HirType::ZonedDecimal { scale, .. }
            | HirType::PackedDecimal { scale, .. } => scale.get() == 0,
            _ => false,
        },
        HirExpr::Neg(inner) => expr_is_unscaled_integer(inner),
        HirExpr::Binary {
            op: HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul,
            lhs,
            rhs,
            ..
        } => expr_is_unscaled_integer(lhs) && expr_is_unscaled_integer(rhs),
        HirExpr::M12Call(call) => match_unscaled_mod_rem_call(call)
            .is_some_and(|(_, a, b)| expr_is_unscaled_integer(a) && expr_is_unscaled_integer(b)),
        _ => false,
    }
}

/// Evaluates non-fast-path `HirExpr` operands into an `i64` stack slot via `MoveDesc` or `DecimalEvalStack`.
///
/// # Arguments
///
/// * `expr` - HIR expression to evaluate.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if scratch storage, `MoveDesc`, or `DecimalEvalStack` emission fails.
fn eval_expr_as_i64_slow<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let scratch_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let scratch_spec = make_runtime_field_spec(scratch_ty, prog_ctx.prog.formatting);
    let (sp_ptr, sp_len) = emit_spec_slice(&scratch_spec, block, prog_ctx, state, loc);
    let one_i64 = emit_i64(1, block, prog_ctx, state, loc);
    let ptr_ty = llvm_ptr_type(state.ctx);
    let scratch_ptr = append_val(
        block,
        llvm::alloca(
            state.ctx.raw(),
            one_i64,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        one_i64,
    );
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let z0 = emit_i32(0, block, prog_ctx, state, loc);

    if let HirExpr::Place(pl) = expr {
        let pv = lower_place_view(pl, block, prog_ctx, state)?;
        let (src_spec_ptr, src_spec_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
        let kind_v = emit_i32(
            RuntimeMoveSourceKind::Field.to_abi_code(),
            block,
            prog_ctx,
            state,
            loc,
        );
        let _ignored = emit_rt_call(
            RtDispatchTarget::MoveDesc,
            &[
                kind_v,
                pv.ptr,
                pv.len_i64,
                src_spec_ptr,
                src_spec_len,
                scratch_ptr,
                eight,
                sp_ptr,
                sp_len,
            ],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                scratch_ptr,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        ));
    }

    // General expression fallback: evaluate on `DecimalEvalStack` and store into `scratch_ptr` (`i64`).
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    emit_decimal_expr(expr, block, prog_ctx, state)?;
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[scratch_ptr, eight, sp_ptr, sp_len, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(
        append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                scratch_ptr,
                i64_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Lowers `HirStmt::DivideRemainder`.
///
/// # Arguments
///
/// * `spec` - `DIVIDE ... REMAINDER` specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if operand evaluation, `DecDivRem`, or `SIZE ERROR` handler lowering fails.
fn lower_divide_remainder<'ctx, 'b, 'e: 'b>(
    spec: &HirDivideRemainderSpec,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let has_se = !spec.on_size_error.is_empty() || !spec.not_on_size_error.is_empty();
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    keep_unit(
        emit_decimal_expr(&spec.dividend, block, prog_ctx, state),
        state,
    );
    keep_unit(
        emit_decimal_expr(&spec.divisor, block, prog_ctx, state),
        state,
    );

    let qv = lower_place_view_ok(&spec.quotient.0, block, prog_ctx, state);
    let (qs_ptr, qs_len) = emit_spec_slice(&qv.spec, block, prog_ctx, state, loc);
    let q_rnd = emit_i32(
        rounding_to_abi_code(map_hir_rounding(spec.quotient.1)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let flag_ov = emit_i32(i32::from(has_se), block, prog_ctx, state, loc);
    let defer_rem = !spec.remainder.subscripts.is_empty() || spec.remainder.refmod.is_some();

    let st = if defer_rem {
        keep_ok(
            emit_deferred_remainder_divrem(
                &DeferredRemainderDivRemSpec {
                    div_spec: spec,
                    qv: &qv,
                    qs_ptr,
                    qs_len,
                    q_rnd,
                    flag_ov,
                },
                block,
                prog_ctx,
                state,
                loc,
            ),
            prog_ctx.fallback_val,
            state,
        )
    } else {
        let rv = lower_place_view_ok(&spec.remainder, block, prog_ctx, state);
        let (rs_ptr, rs_len) = emit_spec_slice(&rv.spec, block, prog_ctx, state, loc);
        emit_rt_call(
            RtDispatchTarget::DecDivRem,
            &[
                qv.ptr, qv.len_i64, qs_ptr, qs_len, q_rnd, rv.ptr, rv.len_i64, rs_ptr, rs_len,
                flag_ov,
            ],
            block,
            prog_ctx,
            state,
            loc,
        )
    };
    if has_se {
        let z0 = emit_i32(0, block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, st, z0, loc),
            prog_ctx.fallback_val,
        );
        keep_unit(
            emit_size_error_branch(
                cond,
                &spec.on_size_error,
                &spec.not_on_size_error,
                loc,
                block,
                prog_ctx,
                state,
            ),
            state,
        );
    }
    finish_ok((), state)
}

/// Pre-lowered quotient operands and `DIVIDE ... REMAINDER` plan for `emit_deferred_remainder_divrem`.
struct DeferredRemainderDivRemSpec<'a, 'ctx, 'b> {
    /// `DIVIDE ... REMAINDER` specification.
    div_spec: &'a HirDivideRemainderSpec,
    /// Lowered quotient `LoweredPlaceView`.
    qv: &'a LoweredPlaceView<'ctx, 'b>,
    /// Quotient field-descriptor pointer.
    qs_ptr: Value<'ctx, 'b>,
    /// Quotient field-descriptor byte length.
    qs_len: Value<'ctx, 'b>,
    /// Quotient rounding mode ABI code.
    q_rnd: Value<'ctx, 'b>,
    /// `1` when `SIZE ERROR` handlers exist, else `0`.
    flag_ov: Value<'ctx, 'b>,
}

/// Evaluates `DecDivRem` into stack-allocated temporary remainder storage so subscripted/refmodded
/// `REMAINDER` operands observe updated `GIVING` quotient values and remain unchanged on `SIZE ERROR`.
///
/// # Arguments
///
/// * `req` - Pre-lowered quotient view/descriptor values and `DIVIDE ... REMAINDER` specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if `DecDivRem`, remainder place lowering, or `RawCopy` dispatch fails.
fn emit_deferred_remainder_divrem<'ctx, 'b, 'e: 'b>(
    req: &DeferredRemainderDivRemSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let r_cap_bytes = i64::from(
        req.div_spec
            .remainder
            .effective_ty
            .static_byte_size_for_target(state.pointer_width)
            .max(1),
    );
    let r_cap_v = emit_i64(r_cap_bytes, block, prog_ctx, state, loc);
    let tmp_r_ptr = append_val(
        block,
        llvm::alloca(
            state.ctx.raw(),
            r_cap_v,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
        ),
        r_cap_v,
    );
    let r_spec = make_runtime_field_spec(
        req.div_spec.remainder.effective_ty.clone(),
        prog_ctx.prog.formatting,
    );
    let (rs_ptr, rs_len) = emit_spec_slice(&r_spec, block, prog_ctx, state, loc);
    let st_v = emit_rt_call(
        RtDispatchTarget::DecDivRem,
        &[
            req.qv.ptr,
            req.qv.len_i64,
            req.qs_ptr,
            req.qs_len,
            req.q_rnd,
            tmp_r_ptr,
            r_cap_v,
            rs_ptr,
            rs_len,
            req.flag_ov,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let ok_cond = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, st_v, z0, loc),
        prog_ctx.fallback_val,
    );
    let ok_reg = Region::new();
    let ok_blk = ok_reg.append_block(Block::new(&[]));
    let rv = lower_place_view_ok(&req.div_spec.remainder, &ok_blk, prog_ctx, state);
    let _ignored = emit_rt_call(
        RtDispatchTarget::RawCopy,
        &[rv.ptr, tmp_r_ptr, rv.len_i64],
        &ok_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = ok_blk.append_operation(scf::r#yield(&[], loc));
    let skip_reg = Region::new();
    let skip_blk = skip_reg.append_block(Block::new(&[]));
    let _ignored = skip_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(ok_cond, &[], ok_reg, skip_reg, loc));
    finish_ok(st_v, state)
}

/// Lowers `HirStmt::Initialize` across all target places and `REPLACING` rules.
///
/// # Arguments
///
/// * `init_spec` - `(targets, filler, value_mode, span)` tuple.
/// * `replacements` - `(DataCategory, replacement_expr)` rules.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if target view lowering, plan serialization, or `INITIALIZE` dispatch fails.
fn lower_initialize<'ctx, 'b, 'e: 'b>(
    init_spec: (&[HirPlace], HirInitFiller, HirInitValueMode, SourceSpan),
    replacements: &[(DataCategory, HirExpr)],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (targets, filler, value_mode, span) = init_spec;
    let loc = state.loc_or_unknown(span);
    for target in targets {
        let tv = lower_place_view(target, block, prog_ctx, state)?;
        let has_unbounded = prog_ctx
            .prog
            .data_items
            .get((target.item.as_u32() as usize)..)
            .unwrap_or(&[])
            .iter()
            .take_while(|cand| {
                cand.id == target.item
                    || is_descendant_item(cand.id, target.item, &prog_ctx.prog.data_items)
            })
            .any(|cand| cand.dimensions.iter().any(|d| d.max == u32::MAX));
        let init_len = if value_mode != HirInitValueMode::DefaultCategory
            && target.refmod.is_none()
            && !has_unbounded
        {
            let elem_cap = target
                .effective_ty
                .static_byte_size_for_target(state.pointer_width);
            let cap = if target.subscripts.is_empty() {
                prog_ctx
                    .prog
                    .data_items
                    .get(target.item.as_u32() as usize)
                    .map_or(elem_cap, |it| it.total_byte_size)
            } else {
                elem_cap
            };
            emit_i64(i64::from(cap.max(1)), block, prog_ctx, state, loc)
        } else {
            tv.len_i64
        };
        if value_mode != HirInitValueMode::DefaultCategory
            && replacements.is_empty()
            && is_dynamic_group_init_target(target, has_unbounded)
            && let Some(dyn_val) =
                uniform_group_init_const(target.item, &prog_ctx.prog.data_items).cloned()
        {
            keep_unit(
                emit_dynamic_group_value_fill(
                    &DynamicGroupValueFillSpec {
                        val: &dyn_val,
                        dst_ptr: tv.ptr,
                        dst_len: init_len,
                        span,
                    },
                    block,
                    prog_ctx,
                    state,
                    loc,
                ),
                state,
            );
            continue;
        }
        let (plan_ptr, plan_len) = resolve_initialize_plan_slice(
            target,
            tv.ptr,
            (filler, value_mode),
            block,
            prog_ctx,
            state,
            loc,
        );

        let _ignored = emit_rt_call(
            RtDispatchTarget::InitBegin,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        for (cat, rep_expr) in replacements {
            let cat_v = emit_i8(encode_data_category(*cat), block, prog_ctx, state, loc);
            let (kind_v, p, l, sp_p, sp_l) =
                lower_move_source_args_ok(rep_expr, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::InitPushRep,
                &[cat_v, kind_v, p, l, sp_p, sp_l],
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        let _ignored = emit_rt_call(
            RtDispatchTarget::InitExec,
            &[tv.ptr, init_len, plan_ptr, plan_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Resolves the `(plan_ptr, plan_len)` serialized `INITIALIZE` plan slice for `target`.
///
/// # Arguments
///
/// * `target` - Initialized [`HirPlace`].
/// * `target_ptr` - Lowered base pointer of `target`.
/// * `modes` - `(filler, value_mode)` policy pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn resolve_initialize_plan_slice<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    target_ptr: Value<'ctx, 'b>,
    modes: (HirInitFiller, HirInitValueMode),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (filler, value_mode) = modes;
    if let Some(variants) = keep_ok(
        enumerate_subscripted_init_plans(target, filler, value_mode, prog_ctx.prog, state.interner),
        None,
        state,
    ) {
        keep_ok(
            select_subscripted_init_plan_slice(
                target, target_ptr, &variants, block, prog_ctx, state, loc,
            ),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        )
    } else {
        let plan_bytes = keep_ok(
            build_serialized_init_plan(target, filler, value_mode, prog_ctx.prog, state.interner),
            Vec::new(),
            state,
        );
        emit_const_slice(&plan_bytes, block, prog_ctx, state, loc)
    }
}

/// Returns `true` when `target` is reference-modified or has runtime-dependent ODO/unbounded bounds.
///
/// # Arguments
///
/// * `target` - Initialized [`HirPlace`].
/// * `has_unbounded` - Whether `target` or a descendant owns an `OCCURS UNBOUNDED` dimension.
const fn is_dynamic_group_init_target(target: &HirPlace, has_unbounded: bool) -> bool {
    target.refmod.is_some()
        || has_unbounded
        || matches!(
            target.effective_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
}

/// Returns `Some(&HirConstValue)` when `group_id` is a group carrying an `initial_value` and no descendant
/// overrides it with a distinct `initial_value` (`run_extensions/0020`).
///
/// # Arguments
///
/// * `group_id` - Target [`DataItemId`].
/// * `items` - Program [`HirDataItem`] slice.
fn uniform_group_init_const(group_id: DataItemId, items: &[HirDataItem]) -> Option<&HirConstValue> {
    items
        .get(group_id.as_u32() as usize)
        .filter(|base| matches!(base.ty, HirType::Group { .. }))
        .and_then(|base| base.initial_value.as_ref())
        .filter(|_| {
            !items
                .get((group_id.as_u32() as usize + 1)..)
                .unwrap_or(&[])
                .iter()
                .take_while(|cand| is_descendant_item(cand.id, group_id, items))
                .any(|cand| cand.initial_value.is_some())
        })
}

/// Group `VALUE` constant, destination slice, and source span for `emit_dynamic_group_value_fill`.
struct DynamicGroupValueFillSpec<'a, 'ctx, 'b> {
    /// Group `VALUE` constant (`Figurative` or `Bytes`).
    val: &'a HirConstValue,
    /// Target buffer pointer.
    dst_ptr: Value<'ctx, 'b>,
    /// Runtime byte count (`0` skips the write).
    dst_len: Value<'ctx, 'b>,
    /// Statement span.
    span: SourceSpan,
}

/// Fills `(spec.dst_ptr, spec.dst_len)` dynamically with `spec.val` via `MoveDesc` when `dst_len > 0` (`run_extensions/0020`).
///
/// # Arguments
///
/// * `spec` - Group `VALUE` constant, target pointer/length, and statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if source literal lowering or `MoveDesc` dispatch fails.
fn emit_dynamic_group_value_fill<'ctx, 'b, 'e: 'b>(
    spec: &DynamicGroupValueFillSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let gt_zero = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Sgt, spec.dst_len, z64, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let src_expr = HirExpr::Const {
        value: spec.val.clone(),
        span: spec.span,
    };
    let (kind_v, src_ptr, src_len, spec_ptr, spec_len) =
        lower_move_source_args_ok(&src_expr, &then_blk, prog_ctx, state, loc);
    let alpha_spec = make_runtime_field_spec(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        prog_ctx.prog.formatting,
    );
    let (alpha_ptr, alpha_len) = emit_spec_slice(&alpha_spec, &then_blk, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::MoveDesc,
        &[
            kind_v,
            src_ptr,
            src_len,
            spec_ptr,
            spec_len,
            spec.dst_ptr,
            spec.dst_len,
            alpha_ptr,
            alpha_len,
        ],
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(gt_zero, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Selects the `(plan_ptr, plan_len)` slice matching `sub_ptr`'s byte offset from the unsubscripted table base.
///
/// # Arguments
///
/// * `target` - Subscripted target [`HirPlace`].
/// * `sub_ptr` - Lowered element pointer for `target`.
/// * `variants` - Non-empty [`SubscriptedInitPlan`] entries.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if unsubscripted base lowering or plan constant interning fails.
fn select_subscripted_init_plan_slice<'ctx, 'b, 'e: 'b>(
    target: &HirPlace,
    sub_ptr: Value<'ctx, 'b>,
    variants: &[SubscriptedInitPlan],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let mut unsub = target.clone();
    unsub.subscripts.clear();
    unsub.refmod = None;
    unsub.check_mask = ExceptionCheckMask::NONE;
    let unsub_view = lower_place_view_ok(&unsub, block, prog_ctx, state);
    let sub_addr = crate::lower_m11::emit_ptr_to_i64(sub_ptr, block, prog_ctx, state, loc);
    let base_addr = crate::lower_m11::emit_ptr_to_i64(unsub_view.ptr, block, prog_ctx, state, loc);
    let rel_bytes = append_val(
        block,
        arith::subi(sub_addr, base_addr, loc),
        prog_ctx.fallback_val,
    );
    let first_bytes = variants
        .first()
        .map_or(&[][..], |v| v.plan_bytes.as_slice());
    let (mut cur_ptr, mut cur_len) = emit_const_slice(first_bytes, block, prog_ctx, state, loc);
    for variant in variants.iter().skip(1) {
        let (cand_ptr, cand_len) =
            emit_const_slice(&variant.plan_bytes, block, prog_ctx, state, loc);
        let expected = emit_i64(i64::from(variant.rel_offset), block, prog_ctx, state, loc);
        let cond = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, rel_bytes, expected, loc),
            prog_ctx.fallback_val,
        );
        cur_ptr = append_val(
            block,
            arith::select(cond, cand_ptr, cur_ptr, loc),
            prog_ctx.fallback_val,
        );
        cur_len = append_val(
            block,
            arith::select(cond, cand_len, cur_len, loc),
            prog_ctx.fallback_val,
        );
    }
    finish_ok((cur_ptr, cur_len), state)
}

/// Lowers `HirStmt::Display` and `HirStmt::DisplayGuarded` via staged `DispBegin` / `DispPush*` / `DispFlush` ops.
///
/// # Arguments
///
/// * `operands` - Expressions to display in left-to-right order.
/// * `disp_opts` - `(device, advancing, span)` tuple.
/// * `handlers` - `(on_exception, not_on_exception)` statement lists.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if operand evaluation or display staging dispatch fails.
fn lower_display<'ctx, 'b, 'e: 'b>(
    operands: &[HirExpr],
    disp_opts: (HirDisplayDevice, HirAdvancing, SourceSpan),
    handlers: (&[HirStmt], &[HirStmt]),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (device, advancing, span) = disp_opts;
    let (on_exception, not_on_exception) = handlers;
    let loc = state.loc_or_unknown(span);
    if prog_ctx.has_ec_tracking
        || matches!(
            device,
            HirDisplayDevice::Printer | HirDisplayDevice::Syspunch
        )
    {
        crate::lower_m13::emit_arm_stmt_location("DISPLAY", span, block, prog_ctx, state, loc);
    }
    let mut pre_m12 = Vec::new();
    keep_unit(
        collect_pre_eval_m12_display(operands, &mut pre_m12, block, prog_ctx, state, loc),
        state,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispBegin,
        &[],
        block,
        prog_ctx,
        state,
        loc,
    );
    let mut m12_idx = 0_usize;
    for op_expr in operands {
        emit_display_operand_with_m12(
            op_expr,
            &pre_m12,
            &mut m12_idx,
            block,
            prog_ctx,
            state,
            loc,
        )?;
    }
    let dev_code = match device {
        HirDisplayDevice::Stdout => OutputDevice::Stdout.to_abi_code(),
        HirDisplayDevice::Stderr => OutputDevice::Stderr.to_abi_code(),
        HirDisplayDevice::Printer => OutputDevice::Printer.to_abi_code(),
        HirDisplayDevice::Syspunch => OutputDevice::Syspunch.to_abi_code(),
    };
    let adv_code = match advancing {
        HirAdvancing::AdvanceLine => LineAdvancing::AdvanceLine.to_abi_code(),
        HirAdvancing::NoAdvancing => LineAdvancing::NoAdvancing.to_abi_code(),
    };
    let dv = emit_i32(dev_code, block, prog_ctx, state, loc);
    let av = emit_i32(adv_code, block, prog_ctx, state, loc);
    let rc = emit_rt_call(
        RtDispatchTarget::DispFlush,
        &[dv, av],
        block,
        prog_ctx,
        state,
        loc,
    );
    if !on_exception.is_empty() || !not_on_exception.is_empty() {
        let zero = emit_i32(0, block, prog_ctx, state, loc);
        let is_err = append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, rc, zero, loc),
            prog_ctx.fallback_val,
        );
        let then_region = Region::new();
        let then_blk = then_region.append_block(Block::new(&[]));
        lower_stmt_slice_ok(on_exception, &then_blk, prog_ctx, state);
        let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

        let else_region = Region::new();
        let else_blk = else_region.append_block(Block::new(&[]));
        lower_stmt_slice_ok(not_on_exception, &else_blk, prog_ctx, state);
        let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

        let _ignored =
            block.append_operation(scf::r#if(is_err, &[], then_region, else_region, loc));
    }
    finish_ok((), state)
}

/// Pre-evaluated `(ptr, len, optional (spec_ptr, spec_len))` tuple for an `M12Call` inside `DISPLAY`.
type PreEvalM12Display<'ctx, 'b> = (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Option<(Value<'ctx, 'b>, Value<'ctx, 'b>)>,
);

/// Pre-evaluates all non-M20 `HirExpr::M12Call` subexpressions in `operands` prior to `DispBegin`.
///
/// # Arguments
///
/// * `operands` - `DISPLAY` operand slice.
/// * `out` - Output vector of pre-evaluated tuples.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if pre-evaluating any `M12Call` subexpression fails.
fn collect_pre_eval_m12_display<'ctx, 'b, 'e: 'b>(
    operands: &[HirExpr],
    out: &mut Vec<Option<PreEvalM12Display<'ctx, 'b>>>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for expr in operands {
        keep_unit(
            collect_pre_eval_m12_expr(expr, out, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Recursively pre-evaluates `M12Call` nodes inside `expr` (`Concat` or top-level `M12Call`).
///
/// # Arguments
///
/// * `expr` - Operand expression.
/// * `out` - Output vector of pre-evaluated tuples.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering a non-deferred `M12Call` fails.
fn collect_pre_eval_m12_expr<'ctx, 'b, 'e: 'b>(
    expr: &HirExpr,
    out: &mut Vec<Option<PreEvalM12Display<'ctx, 'b>>>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match expr {
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs,
            rhs,
            ..
        } => {
            keep_unit(
                collect_pre_eval_m12_expr(lhs, out, block, prog_ctx, state, loc),
                state,
            );
            collect_pre_eval_m12_expr(rhs, out, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => {
            let skip_pre = matches!(
                c.callee,
                HirM12Callee::Intrinsic { abi_code }
                    if abi_code == IntrinsicId::HexOf.to_abi_code()
                        || abi_code == IntrinsicId::Trim.to_abi_code()
                        || abi_code == IntrinsicId::ContentOf.to_abi_code()
                        || abi_code == IntrinsicId::DisplayOf.to_abi_code()
                        || abi_code == IntrinsicId::NationalOf.to_abi_code()
            ) && c.refmod.is_none();
            if skip_pre {
                out.push(None);
            } else {
                let eval = keep_ok(
                    crate::lower_m12::pre_eval_m12_for_display(c, block, prog_ctx, state, loc),
                    (prog_ctx.fallback_val, prog_ctx.fallback_val, None),
                    state,
                );
                out.push(Some(eval));
            }
            Ok(())
        }
        _ => finish_ok((), state),
    }
}

/// Emits one `DISPLAY` operand consuming pre-evaluated `M12Call` slots in `pre_m12`.
///
/// # Arguments
///
/// * `op_expr` - Operand expression.
/// * `pre_m12` - Pre-evaluated `M12Call` buffer slice.
/// * `m12_idx` - Mutable cursor into `pre_m12`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if display operand push emission fails.
fn emit_display_operand_with_m12<'ctx, 'b, 'e: 'b>(
    op_expr: &HirExpr,
    pre_m12: &[Option<PreEvalM12Display<'ctx, 'b>>],
    m12_idx: &mut usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match op_expr {
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs,
            rhs,
            ..
        } => {
            keep_unit(
                emit_display_operand_with_m12(lhs, pre_m12, m12_idx, block, prog_ctx, state, loc),
                state,
            );
            emit_display_operand_with_m12(rhs, pre_m12, m12_idx, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(_) => {
            let slot = pre_m12.get(*m12_idx).copied().flatten();
            *m12_idx += 1;
            if let Some((ptr, len_i64, opt_spec)) = slot {
                if let Some((sp_ptr, sp_len)) = opt_spec {
                    let _ignored = emit_rt_call(
                        RtDispatchTarget::DispPushField,
                        &[ptr, len_i64, sp_ptr, sp_len],
                        block,
                        prog_ctx,
                        state,
                        loc,
                    );
                } else {
                    let _ignored = emit_rt_call(
                        RtDispatchTarget::DispPushRaw,
                        &[ptr, len_i64],
                        block,
                        prog_ctx,
                        state,
                        loc,
                    );
                }
                finish_ok((), state)
            } else {
                emit_display_operand(op_expr, block, prog_ctx, state, loc)
            }
        }
        _ => emit_display_operand(op_expr, block, prog_ctx, state, loc),
    }
}

/// Emits IBM `-std=ibm` (`pretty-display: no`) numeric `DISPLAY` formatting for `COMP-3` (`+000068094`)
/// and embedded-trailing signed `ZonedDecimal` (`00180+`), returning `true` when handled (`run_misc/0173, 0174`).
///
/// # Arguments
///
/// * `pl` - Displayed [`HirPlace`].
/// * `pv` - Lowered [`LoweredPlaceView`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if descriptor interning or runtime display push dispatch fails.
fn try_emit_ibm_display_place<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    pv: &LoweredPlaceView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<bool> {
    match &pl.effective_ty {
        HirType::PackedDecimal { .. } => {
            let mut hw_spec = pv.spec.clone();
            hw_spec.desc.display_style = coblang_hir::HirDisplayStyle::GnuHardwareWidth;
            let (sp_ptr, sp_len) = emit_spec_slice(&hw_spec, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DispPushField,
                &[pv.ptr, pv.len_i64, sp_ptr, sp_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(true)
        }
        HirType::ZonedDecimal {
            digits,
            scale,
            sign: coblang_hir::NumericSignSpec::EmbeddedTrailing,
            blank_zero,
        } => {
            let out_bytes = i64::from(digits.get()) + 1;
            let out_len = emit_i64(out_bytes, block, prog_ctx, state, loc);
            let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
            let ptr_ty = llvm_ptr_type(state.ctx);
            let tmp_ptr = append_val(
                prog_ctx.entry_block,
                llvm::alloca(
                    state.ctx.raw(),
                    out_len,
                    ptr_ty,
                    loc,
                    llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
                ),
                prog_ctx.fallback_val,
            );
            let (ss_ptr, ss_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
            let dst_spec = make_runtime_field_spec(
                HirType::ZonedDecimal {
                    digits: *digits,
                    scale: *scale,
                    sign: coblang_hir::NumericSignSpec::SeparateTrailing,
                    blank_zero: *blank_zero,
                },
                prog_ctx.prog.formatting,
            );
            let (ds_ptr, ds_len) = emit_spec_slice(&dst_spec, block, prog_ctx, state, loc);
            let kind_v = emit_i32(
                RuntimeMoveSourceKind::Field.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::MoveDesc,
                &[
                    kind_v, pv.ptr, pv.len_i64, ss_ptr, ss_len, tmp_ptr, out_len, ds_ptr, ds_len,
                ],
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::DispPushRaw,
                &[tmp_ptr, out_len],
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(true)
        }
        _ => finish_ok(false, state),
    }
}

/// Appends one `DISPLAY` operand (`Place`, `Const`, `Concat`, `FUNCTION TRIM`, `FUNCTION HEX-OF`, or expression).
///
/// # Arguments
///
/// * `op_expr` - Operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if operand lowering fails.
pub(crate) fn emit_display_operand<'ctx, 'b, 'e: 'b>(
    op_expr: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    match op_expr {
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs,
            rhs,
            ..
        } => {
            keep_unit(
                emit_display_operand(lhs, block, prog_ctx, state, loc),
                state,
            );
            emit_display_operand(rhs, block, prog_ctx, state, loc)
        }
        HirExpr::Place(pl) => {
            let pv = lower_place_view_ok(pl, block, prog_ctx, state);
            if prog_ctx.prog.formatting.sign_convention
                == coblang_hir::HirSignConvention::IbmMainframe
                && prog_ctx.prog.formatting.display_style
                    != coblang_hir::HirDisplayStyle::GnuPrettyWidth
                && keep_ok(
                    try_emit_ibm_display_place(pl, &pv, block, prog_ctx, state, loc),
                    false,
                    state,
                )
            {
                return Ok(());
            }
            if crate::lower_m17::requires_formatted_display_push(
                &pl.effective_ty,
                prog_ctx.prog.formatting,
            ) {
                let (sp_ptr, sp_len) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
                let _ignored = emit_rt_call(
                    RtDispatchTarget::DispPushField,
                    &[pv.ptr, pv.len_i64, sp_ptr, sp_len],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            } else {
                let _ignored = emit_rt_call(
                    RtDispatchTarget::DispPushRaw,
                    &[pv.ptr, pv.len_i64],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
            }
            Ok(())
        }
        HirExpr::Const { value, .. } => {
            let literal_bytes = if let HirConstValue::Figurative(fig) = value
                && matches!(fig, HirFigurative::LowValue | HirFigurative::HighValue)
            {
                vec![
                    crate::lower_m17::figurative_single_byte_for_program_m17(
                        fig,
                        prog_ctx.prog,
                        false,
                    )
                    .unwrap_or(0),
                ]
            } else {
                crate::lower_m17::const_to_display_bytes_m17(
                    value,
                    prog_ctx.prog.formatting,
                    state.interner,
                )
            };
            let (p, l) = emit_const_slice(&literal_bytes, block, prog_ctx, state, loc);
            let _ignored = emit_rt_call(
                RtDispatchTarget::DispPushRaw,
                &<[_; 2]>::from((p, l)),
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
        HirExpr::AddressOf(pl) => emit_display_address_of(pl, block, prog_ctx, state, loc),
        HirExpr::CallFunction { name, args, span } => {
            emit_display_call_fn(*name, args, *span, block, prog_ctx, state, loc)
        }
        HirExpr::M12Call(c) => emit_display_m12_call(c, block, prog_ctx, state, loc),
        HirExpr::M20(m) => {
            crate::lower_m20::emit_m20_display_operand(m, block, prog_ctx, state, loc)
        }
        other => emit_display_scalar_expr(other, block, prog_ctx, state, loc),
    }
}

/// Evaluates an `M12` intrinsic/UDF call for `DISPLAY` and pushes its formatted result.
///
/// # Arguments
///
/// * `c` - Lowered [`coblang_hir::HirM12FunctionCall`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `M12` call evaluation or display staging fails.
fn emit_display_m12_call<'ctx, 'b, 'e: 'b>(
    c: &HirM12FunctionCall,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if c.refmod.is_none()
        && keep_ok(
            crate::lower_m20::try_emit_m12_display_hex_or_trim(c, block, prog_ctx, state, loc),
            false,
            state,
        )
    {
        return Ok(());
    }
    let (ptr, len_i64, opt_spec) = keep_ok(
        crate::lower_m12::pre_eval_m12_for_display(c, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val, None),
        state,
    );
    if let Some((sp_ptr, sp_len)) = opt_spec {
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushField,
            &[ptr, len_i64, sp_ptr, sp_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushRaw,
            &[ptr, len_i64],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok((), state)
}

/// Evaluates an arithmetic/scalar `DISPLAY` operand via `idx_scratch_sym` and pushes it to display staging.
///
/// # Arguments
///
/// * `other` - Scalar HIR expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if scalar `i64` evaluation or `DispPushField` dispatch fails.
fn emit_display_scalar_expr<'ctx, 'b, 'e: 'b>(
    other: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let v64 = eval_expr_as_i64(other, block, prog_ctx, state)?;
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        v64,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let ty = if let HirExpr::LengthOf(pl) = other {
        if matches!(
            prog_ctx.prog.formatting.sign_convention,
            coblang_hir::HirSignConvention::IbmMainframe
                | coblang_hir::HirSignConvention::EbcdicNative
        ) {
            HirType::BinaryInt {
                byte_width: 8,
                digits: DigitCount::try_new(10).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            }
        } else if matches!(
            pl.effective_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        ) || prog_ctx.prog.pic_l_depending.contains_key(&pl.item)
            || prog_ctx.prog.using_params.iter().any(|p| {
                p.item == pl.item && p.length_mode == coblang_hir::HirParamLengthMode::AnyLength
            })
        {
            HirType::BinaryInt {
                byte_width: 8,
                digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            }
        } else {
            HirType::Index
        }
    } else {
        HirType::BinaryInt {
            byte_width: 8,
            digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::TruncateToPic,
        }
    };
    let mut spec = make_runtime_field_spec(ty, prog_ctx.prog.formatting);
    if spec.desc.display_style == coblang_hir::HirDisplayStyle::GnuHardwareWidth {
        spec.desc.display_style = coblang_hir::HirDisplayStyle::IsoPicWidth;
    }
    let (sp_p, sp_l) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispPushField,
        &[scratch_ptr, eight, sp_p, sp_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Emits `DISPLAY ADDRESS OF place` formatted as an 8-byte `USAGE POINTER`.
///
/// # Arguments
///
/// * `pl` - Target [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if address resolution or `DispPushField` dispatch fails.
fn emit_display_address_of<'ctx, 'b, 'e: 'b>(
    pl: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let p = crate::lower_m11::eval_address_of_place(pl, block, prog_ctx, state)?;
    let scratch_ptr =
        emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        p,
        scratch_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let spec = make_runtime_field_spec(HirType::Pointer, prog_ctx.prog.formatting);
    let (sp_p, sp_l) = emit_spec_slice(&spec, block, prog_ctx, state, loc);
    let ptr_bytes = emit_i64(
        i64::from(state.pointer_width.as_u32()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispPushField,
        &[scratch_ptr, ptr_bytes, sp_p, sp_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Emits `DISPLAY` staging ops for `FUNCTION HEX-OF` or `FUNCTION TRIM`.
///
/// # Arguments
///
/// * `name` - Interned function identifier.
/// * `args` - Call arguments.
/// * `span` - Call source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if intrinsic argument lowering or display staging fails.
fn emit_display_call_fn<'ctx, 'b, 'e: 'b>(
    name: coblang_common::SymbolId,
    args: &[HirExpr],
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let fname = state.interner.resolve_canonical(name).unwrap_or("");
    if fname == "HEX-OF"
        && let Some(first) = args.first()
    {
        let (_, p, l, _, _) = lower_move_source_args_ok(first, block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::DispPushHex,
            &[p, l],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(());
    }
    let (_, p, l, _, _) =
        lower_intrinsic_as_move_source(name, args, span, block, prog_ctx, state, loc)?;
    let _ignored = emit_rt_call(
        RtDispatchTarget::DispPushRaw,
        &[p, l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Formats a compile-time [`HirConstValue`] into raw `DISPLAY` bytes.
///
/// # Arguments
///
/// * `value` - Constant HIR literal value.
/// * `interner` - Symbol interner.
pub(crate) fn const_to_display_bytes(value: &HirConstValue, interner: &SymbolInterner) -> Vec<u8> {
    match value {
        HirConstValue::Bytes(b) | HirConstValue::NationalBytes(b) | HirConstValue::Utf8Bytes(b) => {
            b.clone()
        }
        HirConstValue::Figurative(fig) => match fig {
            HirFigurative::Zero => vec![b'0'],
            HirFigurative::Space => vec![b' '],
            HirFigurative::HighValue => vec![0xFF],
            HirFigurative::LowValue | HirFigurative::Null => vec![0x00],
            HirFigurative::Quote => vec![b'"'],
            HirFigurative::All(p) => p.clone(),
        },
        HirConstValue::Decimal { text, scale, sign } => {
            let raw = interner.resolve_original(*text).unwrap_or("0");
            format_hir_decimal_ascii(raw, *scale, *sign).into_bytes()
        }
        HirConstValue::Float(sym) => interner
            .resolve_original(*sym)
            .unwrap_or("0")
            .as_bytes()
            .to_vec(),
    }
}

/// Lowers an [`HirCondition`] into a boolean `i1` SSA value.
///
/// # Arguments
///
/// * `cond` - Condition AST/HIR node.
/// * `span` - Enclosing statement span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering `cond` or any nested operand fails.
pub(crate) fn lower_condition<'ctx, 'b, 'e: 'b>(
    cond: &HirCondition,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let i1_ty = IntegerType::new(state.ctx.raw(), 1).into();
    match cond {
        HirCondition::BoolConst(tv) => {
            let b = i64::from(*tv == HirTruthValue::True);
            Ok(append_val(
                block,
                arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, b).into(), loc),
                prog_ctx.fallback_val,
            ))
        }
        HirCondition::Not(inner) => {
            let v = keep_ok(
                lower_condition(inner, span, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let one = append_val(
                block,
                arith::constant(state.ctx.raw(), IntegerAttribute::new(i1_ty, 1).into(), loc),
                prog_ctx.fallback_val,
            );
            Ok(append_val(
                block,
                arith::xori(v, one, loc),
                prog_ctx.fallback_val,
            ))
        }
        HirCondition::And(a, b) => {
            lower_short_circuit_logic(ShortCircuitKind::And, a, b, span, block, prog_ctx, state)
        }
        HirCondition::Xor(a, b) => {
            let va = keep_ok(
                lower_condition(a, span, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let vb = keep_ok(
                lower_condition(b, span, block, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            Ok(append_val(
                block,
                arith::xori(va, vb, loc),
                prog_ctx.fallback_val,
            ))
        }
        HirCondition::Or(a, b) => {
            lower_short_circuit_logic(ShortCircuitKind::Or, a, b, span, block, prog_ctx, state)
        }
        HirCondition::ClassCheck { expr, class_name } => {
            lower_class_check(expr, *class_name, span, block, prog_ctx, state, loc)
        }
        HirCondition::Compare { op, lhs, rhs } => {
            lower_compare_cond(*op, lhs, rhs, block, prog_ctx, state, loc)
        }
        HirCondition::Switch {
            switch_index,
            expected,
        } => {
            let idx_v = emit_i32(i32::from(*switch_index), block, prog_ctx, state, loc);
            let cur_v = emit_rt_call(
                RtDispatchTarget::GetSwitch,
                &[idx_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            let want = emit_i32(
                match expected {
                    HirTruthValue::True => 1,
                    HirTruthValue::False => 0,
                },
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok(
                append_val(
                    block,
                    arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, cur_v, want, loc),
                    prog_ctx.fallback_val,
                ),
                state,
            )
        }
        HirCondition::Omitted { item } => {
            crate::lower_m11::lower_m11_omitted_condition(*item, span, block, prog_ctx, state)
        }
    }
}

/// Logical short-circuit connective (`AND` vs `OR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortCircuitKind {
    /// `lhs AND rhs`: evaluates `rhs` only when `lhs` is true.
    And,
    /// `lhs OR rhs`: evaluates `rhs` only when `lhs` is false.
    Or,
}

/// Allocates a 1-byte `i8` stack slot in `prog_ctx.entry_block` for short-circuit boolean merging.
///
/// # Arguments
///
/// * `raw` - Raw MLIR [`melior::Context`].
/// * `i8_ty` - MLIR `i8` integer type.
/// * `i64_ty` - MLIR `i64` integer type.
/// * `ptr_ty` - Opaque `!llvm.ptr` type.
/// * `loc` - Source location.
/// * `prog_ctx` - Program lowering context.
fn alloc_entry_u8_slot<'ctx, 'e>(
    raw: &'ctx melior::Context,
    i8_ty: Type<'ctx>,
    i64_ty: Type<'ctx>,
    ptr_ty: Type<'ctx>,
    loc: Location<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
) -> Value<'ctx, 'e> {
    let one_op = arith::constant(raw, IntegerAttribute::new(i64_ty, 1).into(), loc);
    let c_ref = prog_ctx
        .entry_block
        .insert_operation_after(prog_ctx.seed_anchor, one_op);
    let one_val: Value<'ctx, 'e> = c_ref.result(0).map_or(prog_ctx.fallback_val, Into::into);
    let slot_op = llvm::alloca(
        raw,
        one_val,
        ptr_ty,
        loc,
        llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i8_ty))),
    );
    prog_ctx
        .entry_block
        .insert_operation_after(c_ref, slot_op)
        .result(0)
        .map_or(prog_ctx.fallback_val, Into::into)
}

/// Lowers `AND` / `OR` with short-circuit control flow (`scf.if`) so guarded subscripts and
/// reference modifications on `rhs` are not evaluated when `lhs` determines the result.
///
/// # Arguments
///
/// * `kind` - [`ShortCircuitKind`] (`And` or `Or`).
/// * `lhs` - Left-hand [`HirCondition`].
/// * `rhs` - Right-hand [`HirCondition`].
/// * `span` - Enclosing condition span.
/// * `block` - Current insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if lowering `lhs` or `rhs` fails.
fn lower_short_circuit_logic<'ctx, 'b, 'e: 'b>(
    kind: ShortCircuitKind,
    lhs: &HirCondition,
    rhs: &HirCondition,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);

    let av = keep_ok(
        lower_condition(lhs, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let slot_ptr = alloc_entry_u8_slot(raw, i8_ty, i64_ty, ptr_ty, loc, prog_ctx);

    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));

    match kind {
        ShortCircuitKind::And => {
            let bv = keep_ok(
                lower_condition(rhs, span, &then_blk, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let b_u8 = append_val(
                &then_blk,
                arith::extui(bv, i8_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = then_blk.append_operation(llvm::store(
                raw,
                b_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let z_u8 = append_val(
                &else_blk,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
                prog_ctx.fallback_val,
            );
            let _ignored = else_blk.append_operation(llvm::store(
                raw,
                z_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        ShortCircuitKind::Or => {
            let one_u8 = append_val(
                &then_blk,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 1).into(), loc),
                prog_ctx.fallback_val,
            );
            let _ignored = then_blk.append_operation(llvm::store(
                raw,
                one_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
            let bv = keep_ok(
                lower_condition(rhs, span, &else_blk, prog_ctx, state),
                prog_ctx.fallback_val,
                state,
            );
            let b_u8 = append_val(
                &else_blk,
                arith::extui(bv, i8_ty, loc),
                prog_ctx.fallback_val,
            );
            let _ignored = else_blk.append_operation(llvm::store(
                raw,
                b_u8,
                slot_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
    }
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(av, &[], then_reg, else_reg, loc));

    let loaded_u8 = append_val(
        block,
        llvm::load(raw, slot_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let zero_u8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    finish_ok(
        append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, loaded_u8, zero_u8, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Lowers `IS NUMERIC` / `IS ALPHABETIC*` / custom `SPECIAL-NAMES. CLASS` into `i1`.
///
/// # Arguments
///
/// * `subject` - Tested subject expression.
/// * `class_name` - Interned class name symbol.
/// * `span` - Enclosing condition span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if subject lowering fails or `class_name` is unrecognized.
fn lower_class_check<'ctx, 'b, 'e: 'b>(
    subject: &HirExpr,
    class_name: coblang_common::SymbolId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (subj_ptr, subj_len, subj_spec) = if let HirExpr::Place(pl) = subject {
        let pv = lower_place_view_ok(pl, block, prog_ctx, state);
        (pv.ptr, pv.len_i64, pv.spec)
    } else {
        let (_, ptr, len, _, _) = lower_move_source_args(subject, block, prog_ctx, state, loc)?;
        let ty = match subject {
            HirExpr::M12Call(c) => c.return_ty.clone(),
            _ => HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            },
        };
        (
            ptr,
            len,
            make_runtime_field_spec(ty, prog_ctx.prog.formatting),
        )
    };
    let z0 = emit_i32(0, block, prog_ctx, state, loc);

    let cname = state.interner.resolve_canonical(class_name).unwrap_or("");
    let builtin_kind = match cname {
        "NUMERIC" => Some(ClassTestKind::Numeric),
        "ALPHABETIC" => Some(ClassTestKind::Alphabetic),
        "ALPHABETIC-LOWER" => Some(ClassTestKind::AlphabeticLower),
        "ALPHABETIC-UPPER" => Some(ClassTestKind::AlphabeticUpper),
        "ALPHABETIC-PRE85" => Some(ClassTestKind::AlphabeticPre85),
        _ => None,
    };
    if let Some(ckind) = builtin_kind {
        let (sp_ptr, sp_len) = emit_spec_slice(&subj_spec, block, prog_ctx, state, loc);
        let ck_v = emit_i32(ckind.to_abi_code(), block, prog_ctx, state, loc);
        let res = emit_rt_call(
            RtDispatchTarget::ClassCheck,
            &[subj_ptr, subj_len, sp_ptr, sp_len, ck_v],
            block,
            prog_ctx,
            state,
            loc,
        );
        return Ok(append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, res, z0, loc),
            prog_ctx.fallback_val,
        ));
    }

    if let Some(custom_cls) = prog_ctx
        .prog
        .custom_classes
        .iter()
        .find(|c| c.name == class_name)
    {
        let (bm_ptr, _) = emit_const_slice(&custom_cls.bitmap, block, prog_ctx, state, loc);
        let res = emit_rt_call(
            RtDispatchTarget::ClassCustom,
            &[subj_ptr, subj_len, bm_ptr],
            block,
            prog_ctx,
            state,
            loc,
        );
        return finish_ok(
            append_val(
                block,
                arith::cmpi(
                    state.ctx.raw(),
                    CmpiPredicate::Eq,
                    res,
                    emit_i32(1, block, prog_ctx, state, loc),
                    loc,
                ),
                prog_ctx.fallback_val,
            ),
            state,
        );
    }

    Err(unimpl(
        FeatureTag::FeaturePerformEvalIf,
        format!("custom CLASS `{cname}`"),
        state.source_map,
        span,
    ))
}

/// Evaluates a classified inline integer relational comparison `(fl, fr)` into `i1`.
///
/// # Arguments
///
/// * `op` - Relational comparison operator.
/// * `pair` - Classified `(lhs, rhs)` `FastIntExpr` pair.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fast_int_cmp_pair<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    pair: (&FastIntExpr<'_>, &FastIntExpr<'_>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (fl, fr) = pair;
    let cmp_width = select_fast_cmp_width(fl, fr);
    let cmp_bits = match cmp_width {
        FastIntWidth::I64 => 64,
        FastIntWidth::I128 => 128,
    };
    let cmp_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), cmp_bits).into();
    let (lv, _) = keep_ok(
        eval_fast_int(fl, cmp_width, cmp_ty, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let (rv, _) = keep_ok(
        eval_fast_int(fr, cmp_width, cmp_ty, block, prog_ctx, state, loc),
        (prog_ctx.fallback_val, prog_ctx.fallback_val),
        state,
    );
    let pred = match op {
        HirRelOp::Eq => CmpiPredicate::Eq,
        HirRelOp::Ne => CmpiPredicate::Ne,
        HirRelOp::Lt => CmpiPredicate::Slt,
        HirRelOp::Le => CmpiPredicate::Sle,
        HirRelOp::Gt => CmpiPredicate::Sgt,
        HirRelOp::Ge => CmpiPredicate::Sge,
    };
    append_val(
        block,
        arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
        prog_ctx.fallback_val,
    )
}

/// Lowers a numeric relational comparison `lhs <op> rhs` via fast-integer, fast-decimal, OS/VS, or RPN decimal paths.
///
/// # Arguments
///
/// * `op` - Relational comparison operator.
/// * `operands` - `(lhs, rhs)` numeric expressions.
/// * `rel_v` - Pre-emitted `RelCmpOp` ABI code (`i32`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if fast-decimal or runtime decimal comparison lowering fails.
fn lower_numeric_compare_cond<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    operands: (&HirExpr, &HirExpr),
    rel_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lhs, rhs) = operands;
    let is_iso_arith = prog_ctx.prog.arithmetic_mode != coblang_hir::HirArithmeticMode::Native;
    let is_osvs_div = prog_has_arith_osvs(prog_ctx.prog, state.interner)
        && (expr_contains_div(lhs) || expr_contains_div(rhs));
    let no_fast_cmp =
        prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_NO_FAST_COMPARE");
    if !no_fast_cmp
        && !is_osvs_div
        && !is_iso_arith
        && let Some((fl, fr)) =
            try_classify_fast_int_cmp_for_target(lhs, rhs, state.interner, state.pointer_width)
    {
        return Ok(emit_fast_int_cmp_pair(
            op,
            (&fl, &fr),
            block,
            prog_ctx,
            state,
            loc,
        ));
    }
    let check_gnu_num =
        prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC");
    if !no_fast_cmp
        && !is_osvs_div
        && !is_iso_arith
        && !prog_ctx.has_ec_tracking
        && !check_gnu_num
        && let Some(dec_cmp) =
            try_classify_fast_decimal_cmp(lhs, rhs, prog_ctx.prog, state.interner)
    {
        return emit_fast_decimal_cmp(
            op,
            &dec_cmp,
            &FastDecimalBlockCache::new(),
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    if is_osvs_div {
        let l_dmax = osvs_max_leaf_scale(lhs).clamp(0, 20);
        let _ignored = keep_ok(
            emit_decimal_expr_osvs(lhs, l_dmax, block, prog_ctx, state),
            0,
            state,
        );
        let r_dmax = osvs_max_leaf_scale(rhs).clamp(0, 20);
        let _ignored = keep_ok(
            emit_decimal_expr_osvs(rhs, r_dmax, block, prog_ctx, state),
            0,
            state,
        );
    } else {
        keep_unit(emit_decimal_expr(lhs, block, prog_ctx, state), state);
        keep_unit(emit_decimal_expr(rhs, block, prog_ctx, state), state);
    }
    let res = emit_rt_call(
        RtDispatchTarget::DecCmp,
        &[rel_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    Ok(append_val(
        block,
        arith::cmpi(
            state.ctx.raw(),
            CmpiPredicate::Eq,
            res,
            emit_i32(1, block, prog_ctx, state, loc),
            loc,
        ),
        prog_ctx.fallback_val,
    ))
}

/// Lowers numeric or alphanumeric relational comparison `lhs <op> rhs` into `i1`.
///
/// # Arguments
///
/// * `op` - Relational comparison operator.
/// * `lhs` - Left-hand expression.
/// * `rhs` - Right-hand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation or comparison dispatch fails.
fn lower_compare_cond<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if crate::lower_m11::is_pointer_compare_pair(lhs, rhs) {
        return crate::lower_m11::lower_pointer_compare_cond(
            op, lhs, rhs, block, prog_ctx, state, loc,
        );
    }
    if let Some(obj_cmp) = keep_ok(
        crate::lower_m20::try_lower_object_ref_compare(op, lhs, rhs, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Ok(obj_cmp);
    }
    if let Some(bit_cmp) = keep_ok(
        crate::lower_bit::try_lower_iso_bit_compare(op, lhs, rhs, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Ok(bit_cmp);
    }
    let rel_code = match op {
        HirRelOp::Eq => RelCmpOp::Eq,
        HirRelOp::Ne => RelCmpOp::Ne,
        HirRelOp::Lt => RelCmpOp::Lt,
        HirRelOp::Le => RelCmpOp::Le,
        HirRelOp::Gt => RelCmpOp::Gt,
        HirRelOp::Ge => RelCmpOp::Ge,
    }
    .to_abi_code();
    let rel_v = emit_i32(rel_code, block, prog_ctx, state, loc);

    if is_numeric_cmp_pair(lhs, rhs) {
        return lower_numeric_compare_cond(op, (lhs, rhs), rel_v, block, prog_ctx, state, loc);
    }

    if let Some(fast_alpha) = keep_ok(
        try_lower_fast_alpha_cmp(op, lhs, rhs, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return finish_ok(fast_alpha, state);
    }
    lower_alpha_compare_cond(lhs, rhs, rel_v, block, prog_ctx, state, loc)
}

/// Compiles `dst` into `(FastNumericEditTemplate, dst_scale_i32)` when eligible for fast ASCII numeric-edited `MOVE`.
///
/// # Arguments
///
/// * `dst` - Candidate destination `HirPlace`.
/// * `prog` - Enclosing `HirProgram`.
fn try_compile_dst_numeric_edit_template(
    dst: &HirPlace,
    prog: &HirProgram,
) -> Option<(coblang_pic::FastNumericEditTemplate, i32)> {
    if dst.refmod.is_some()
        || prog.formatting.internal_charset != coblang_hir::HirInternalCharset::Ascii
    {
        return None;
    }
    let HirType::NumericEdited {
        byte_len,
        digits,
        scale,
        sign_capability,
        edit_ops,
        blank_zero,
    } = &dst.effective_ty
    else {
        return None;
    };
    let dec_ch = prog.formatting.decimal_char;
    let grp_ch = if dec_ch == b',' { b'.' } else { b',' };
    let cfg = coblang_pic::NumericEditConfig {
        digits: *digits,
        scale: *scale,
        sign_capability: *sign_capability,
        blank_zero: *blank_zero,
        decimal_char: dec_ch,
        group_sep_char: grp_ch,
    };
    let tpl = coblang_pic::FastNumericEditTemplate::try_compile(edit_ops, cfg)?;
    (u32::from(tpl.expected_byte_len) == *byte_len).then_some((tpl, i32::from(scale.get())))
}

/// Source SSA value, evaluation width, scale delta, destination place, and template for `emit_rt_edit_i128_fast_call`.
struct RtEditI128FastCallSpec<'a, 'ctx, 'b> {
    /// Evaluated `i64` or `i128` signed source value.
    src_val: Value<'ctx, 'b>,
    /// Width of `src_val` (`Bits64` or `Bits128`).
    eval_w: FastNumericWidth,
    /// `dst_scale - src_scale`.
    scale_diff: i32,
    /// Destination `HirPlace`.
    dst: &'a HirPlace,
    /// Compiled `FastNumericEditTemplate`.
    tpl: &'a coblang_pic::FastNumericEditTemplate,
}

/// Splits `req.src_val` into `(lo_i64, hi_i64)` and emits `RtDispatchTarget::EditI128Fast`.
///
/// # Arguments
///
/// * `req` - Source SSA value, width, scale delta, destination place, and compiled template.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_rt_edit_i128_fast_call<'ctx, 'b, 'e: 'b>(
    req: &RtEditI128FastCallSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let (val_lo, val_hi) = if req.eval_w == FastNumericWidth::Bits64 {
        let z64 = emit_i64(0, block, prog_ctx, state, loc);
        let neg1_64 = emit_i64(-1, block, prog_ctx, state, loc);
        let is_neg = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Slt, req.src_val, z64, loc),
            prog_ctx.fallback_val,
        );
        let hi = append_val(block, arith::select(is_neg, neg1_64, z64, loc), z64);
        (req.src_val, hi)
    } else {
        let lo = append_val(
            block,
            arith::trunci(req.src_val, i64_ty, loc),
            prog_ctx.fallback_val,
        );
        let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
        let c64 = append_val(
            block,
            arith::extui(emit_i64(64, block, prog_ctx, state, loc), i128_ty, loc),
            prog_ctx.fallback_val,
        );
        let sh = append_val(
            block,
            arith::shrui(req.src_val, c64, loc),
            prog_ctx.fallback_val,
        );
        let hi = append_val(block, arith::trunci(sh, i64_ty, loc), prog_ctx.fallback_val);
        (lo, hi)
    };
    let scale_diff_v = emit_i32(req.scale_diff, block, prog_ctx, state, loc);
    let dst_view = lower_place_view_ok(req.dst, block, prog_ctx, state);
    let wire = req.tpl.encode_wire();
    let (tpl_ptr, tpl_len) = emit_const_slice(&wire, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::EditI128Fast,
        &[
            val_lo,
            val_hi,
            scale_diff_v,
            dst_view.ptr,
            dst_view.len_i64,
            tpl_ptr,
            tpl_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Attempts to lower `MOVE <fast_decimal_expr> TO <FastNumericEditTemplate>` directly to inline SIMD or `coblang_rt_edit_i128_fast`.
///
/// # Arguments
///
/// * `src` - Source numeric expression.
/// * `dst` - Destination `HirPlace`.
/// * `span` - Statement source span.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if source evaluation, constant interning, or `EditI128Fast` dispatch fails.
fn try_lower_fast_numeric_edited_move<'ctx, 'b, 'e: 'b>(
    src: &HirExpr,
    dst: &HirPlace,
    span: SourceSpan,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<FastMoveOutcome> {
    let Some((tpl, dst_scale)) = try_compile_dst_numeric_edit_template(dst, prog_ctx.prog) else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    let Some(fast_src) = classify_fast_decimal_expr(src, prog_ctx.prog, state.interner) else {
        return Ok(FastMoveOutcome::FallbackToRuntime);
    };
    let (src_scale, src_digits) = fast_src.scale_and_digits();
    let eval_w = if src_digits <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    let loc = state.loc_or_unknown(span);
    let src_val = keep_ok(
        eval_fast_decimal_expr(&fast_src, eval_w, bb_cache, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    if let FastDecimalExpr::Load {
        place: sp,
        scale: ss,
        ..
    } = &fast_src
        && sp.subscripts.is_empty()
        && prog_ctx.non_aliased_fast_items.contains(&sp.item)
        && bb_cache.get_matching(sp.item, *ss).is_none()
    {
        bb_cache.insert(
            sp.item,
            CachedFastDecimal {
                signed_val: src_val,
                width: eval_w,
                scale: *ss,
            },
        );
    }
    let scale_diff = dst_scale - i32::from(src_scale);
    if eval_w == FastNumericWidth::Bits64
        && (state.pointer_width == PointerByteWidth::Bytes4
            || matches!(
                state.decimal_policy.opt_level,
                coblang_common::OptimizationLevel::O3
            ))
        && crate::fast_decimal::is_inline_simd_scatter_eligible(&tpl)
    {
        let dst_view = lower_place_view_ok(dst, block, prog_ctx, state);
        crate::fast_decimal::emit_inline_fast_numeric_edited_move(
            &FastNumericEditedMoveReq {
                src_val,
                scale_diff,
                tpl: &tpl,
                dst_ptr: dst_view.ptr,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
    } else {
        emit_rt_edit_i128_fast_call(
            &RtEditI128FastCallSpec {
                src_val,
                eval_w,
                scale_diff,
                dst,
                tpl: &tpl,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    if prog_ctx.non_aliased_fast_items.contains(&dst.item) {
        bb_cache.remove(dst.item);
    } else {
        bb_cache.clear();
    }
    finish_ok(FastMoveOutcome::Emitted, state)
}

/// Maximum static ASCII byte length lowered inline via wide `i64`/`i32`/`i16`/`i8` loads (`64` bytes).
const MAX_FAST_ALPHA_EQ_BYTES: usize = 64;

/// Compile-time slice classification for [`try_lower_fast_alpha_cmp`].
enum FastAlphaCmpOperand<'a> {
    /// Compile-time literal or single-byte figurative (`1..=64` bytes, right-extended with `pad_byte`).
    ConstBytes {
        /// Literal prefix bytes (`1..=64`).
        bytes: Vec<u8>,
        /// Extension byte (`0x20` for string literals/`SPACE`, or repeated figurative byte).
        pad_byte: u8,
    },
    /// Addressable single-byte-character [`HirPlace`] with static byte length in `1..=64`.
    StaticPlace {
        /// Underlying [`HirPlace`].
        place: &'a HirPlace,
        /// Exact static byte length (`1..=64`).
        static_len: usize,
    },
}

impl FastAlphaCmpOperand<'_> {
    /// Returns the static byte length (`1..=64`) of this operand before extension.
    #[must_use]
    const fn byte_len(&self) -> usize {
        match self {
            Self::ConstBytes { bytes, .. } => bytes.len(),
            Self::StaticPlace { static_len, .. } => *static_len,
        }
    }
}

/// Classifies `expr` into a [`FastAlphaCmpOperand`] when its ASCII byte length is a compile-time constant in `1..=64`.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
fn classify_fast_alpha_cmp_operand<'a>(
    expr: &'a HirExpr,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<FastAlphaCmpOperand<'a>> {
    match expr {
        HirExpr::Const { value, .. } => match value {
            HirConstValue::Bytes(b) if (1..=MAX_FAST_ALPHA_EQ_BYTES).contains(&b.len()) => {
                Some(FastAlphaCmpOperand::ConstBytes {
                    bytes: b.clone(),
                    pad_byte: b' ',
                })
            }
            HirConstValue::Figurative(fig) => {
                let rep_b = match fig {
                    HirFigurative::Space => Some(b' '),
                    HirFigurative::LowValue | HirFigurative::Null => Some(0x00),
                    HirFigurative::HighValue => Some(0xFF),
                    HirFigurative::Quote => Some(b'"'),
                    HirFigurative::Zero => Some(b'0'),
                    HirFigurative::All(pat) => match pat.as_slice() {
                        [single] => Some(*single),
                        _ => None,
                    },
                }?;
                Some(FastAlphaCmpOperand::ConstBytes {
                    bytes: vec![rep_b],
                    pad_byte: rep_b,
                })
            }
            _ => None,
        },
        HirExpr::Place(pl) => {
            let check_rm = pl.check_mask.contains(ExceptionCheckMask::BOUND_REF_MOD);
            let hir_item = prog.data_items.get(pl.item.as_u32() as usize);
            let base_ty = hir_item.map_or(&pl.effective_ty, |it| &it.ty);
            if !is_static_sbcs_item(pl.item, base_ty, prog) {
                return None;
            }
            if let Some(rm) = &pl.refmod {
                if check_rm {
                    return None;
                }
                let (_, const_len) =
                    try_const_in_bounds_sbcs_refmod(pl, rm, base_ty, prog, interner)?;
                let len_usz = usize::try_from(const_len).unwrap_or(0);
                if !(1..=MAX_FAST_ALPHA_EQ_BYTES).contains(&len_usz) {
                    return None;
                }
                return Some(FastAlphaCmpOperand::StaticPlace {
                    place: pl,
                    static_len: len_usz,
                });
            }
            if !matches!(
                pl.effective_ty,
                HirType::Alphabetic { .. }
                    | HirType::Alphanumeric { .. }
                    | HirType::AlphanumericEdited { .. }
                    | HirType::NumericEdited { .. }
                    | HirType::Group {
                        odo_presence: DynamicOdoPresence::StaticSize,
                        ..
                    }
            ) {
                return None;
            }
            let len_usz = usize::try_from(pl.effective_ty.static_byte_size()).unwrap_or(0);
            if !(1..=MAX_FAST_ALPHA_EQ_BYTES).contains(&len_usz) {
                return None;
            }
            Some(FastAlphaCmpOperand::StaticPlace {
                place: pl,
                static_len: len_usz,
            })
        }
        _ => None,
    }
}

/// Lowered operand for [`try_lower_fast_alpha_cmp`] pairing static slices directly with their SSA pointer.
enum LoweredAlphaCmpOperand<'a, 'ctx, 'b> {
    /// Addressable non-national storage slice with pre-lowered pointer and compile-time byte length.
    StaticSlice {
        /// Base pointer (`!llvm.ptr`) of the slice.
        base_ptr: Value<'ctx, 'b>,
        /// Compile-time byte length (`1..=64`).
        static_len: usize,
    },
    /// Compile-time ASCII literal bytes (`1..=64`) with right-extension byte `pad_byte`.
    ConstBytes {
        /// Literal prefix slice.
        bytes: &'a [u8],
        /// Extension byte (`0x20` or figurative fill byte).
        pad_byte: u8,
    },
}

impl LoweredAlphaCmpOperand<'_, '_, '_> {
    /// Returns `true` when reading `chunk_sz` bytes at `offset` stays wholly in-bounds or wholly in trailing padding.
    ///
    /// # Arguments
    ///
    /// * `offset` - Zero-based byte offset into the comparison window.
    /// * `chunk_sz` - Power-of-two load size (`1`, `2`, `4`, or `8`).
    #[must_use]
    const fn chunk_fits(&self, offset: usize, chunk_sz: usize) -> bool {
        match self {
            Self::StaticSlice { static_len, .. } => {
                offset >= *static_len || offset + chunk_sz <= *static_len
            }
            Self::ConstBytes { .. } => true,
        }
    }
}

/// Lowers a classified [`FastAlphaCmpOperand`] into a [`LoweredAlphaCmpOperand`].
///
/// # Arguments
///
/// * `op` - Classified fast alphanumeric operand.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
fn lower_fast_alpha_operand<'a, 'ctx, 'b, 'e: 'b>(
    op: &'a FastAlphaCmpOperand<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> LoweredAlphaCmpOperand<'a, 'ctx, 'b> {
    match op {
        FastAlphaCmpOperand::StaticPlace { place, static_len } => {
            let base_ptr = lower_place_view_ok(place, block, prog_ctx, state).ptr;
            LoweredAlphaCmpOperand::StaticSlice {
                base_ptr,
                static_len: *static_len,
            }
        }
        FastAlphaCmpOperand::ConstBytes { bytes, pad_byte } => LoweredAlphaCmpOperand::ConstBytes {
            bytes: bytes.as_slice(),
            pad_byte: *pad_byte,
        },
    }
}

/// Emits an unaligned (`align 1`) load or compile-time space-padded integer constant for `chunk_sz` (`1`, `2`, `4`, or `8`)
/// starting at `offset` within `opnd`.
///
/// # Arguments
///
/// * `opnd` - Lowered fast alphanumeric comparison operand.
/// * `offset` - Byte offset from the start of the comparison (`offset + chunk_sz <= opnd.len()` or `offset >= opnd.len()`).
/// * `chunk_sz` - Power-of-two chunk byte count (`1`, `2`, `4`, or `8`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_alpha_eq_chunk_val<'ctx, 'b, 'e: 'b>(
    opnd: &LoweredAlphaCmpOperand<'_, 'ctx, 'b>,
    offset: usize,
    chunk_sz: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let bits = u32::try_from(chunk_sz * 8).unwrap_or(8);
    let int_ty: Type<'ctx> = IntegerType::new(raw, bits).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    if let LoweredAlphaCmpOperand::StaticSlice {
        base_ptr,
        static_len,
    } = opnd
        && offset < *static_len
    {
        let c_ptr = if offset == 0 {
            *base_ptr
        } else {
            let off_v = emit_i64(
                i64::try_from(offset).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, *base_ptr, &[off_v], i8_ty, ptr_ty, loc),
                *base_ptr,
            )
        };
        let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
        return append_val(
            block,
            llvm::load(raw, c_ptr, int_ty, loc, opts),
            prog_ctx.fallback_val,
        );
    }
    let mut word_bytes = [b' '; 8];
    if let LoweredAlphaCmpOperand::ConstBytes { bytes, pad_byte } = opnd {
        word_bytes.fill(*pad_byte);
        for (idx, dst_b) in word_bytes.iter_mut().take(chunk_sz).enumerate() {
            *dst_b = bytes.get(offset + idx).copied().unwrap_or(*pad_byte);
        }
    }
    let [b0, b1, b2, b3, _, _, _, _] = word_bytes;
    let packed_word = if state.target_endianness.is_big_endian() {
        match chunk_sz {
            1 => u64::from(b0),
            2 => u64::from(u16::from_be_bytes([b0, b1])),
            4 => u64::from(u32::from_be_bytes([b0, b1, b2, b3])),
            _ => u64::from_be_bytes(word_bytes),
        }
    } else {
        match chunk_sz {
            1 => u64::from(b0),
            2 => u64::from(u16::from_le_bytes([b0, b1])),
            4 => u64::from(u32::from_le_bytes([b0, b1, b2, b3])),
            _ => u64::from_le_bytes(word_bytes),
        }
    };
    let signed_word = i64::from_ne_bytes(packed_word.to_ne_bytes());
    if chunk_sz == 8 {
        emit_i64(signed_word, block, prog_ctx, state, loc)
    } else {
        append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(int_ty, signed_word).into(), loc),
            prog_ctx.fallback_val,
        )
    }
}

/// Partitions `0..max_len` into non-straddling `(offset, chunk_sz)` power-of-two windows (`8`, `4`, `2`, `1`)
/// for [`try_lower_fast_alpha_cmp`].
///
/// # Arguments
///
/// * `l_low` - Lowered left operand.
/// * `r_low` - Lowered right operand.
/// * `max_len` - Padded comparison byte length (`1..=64`).
fn collect_alpha_cmp_chunks(
    l_low: &LoweredAlphaCmpOperand<'_, '_, '_>,
    r_low: &LoweredAlphaCmpOperand<'_, '_, '_>,
    max_len: usize,
) -> Vec<(usize, usize)> {
    let mut chunks = Vec::with_capacity(max_len.div_ceil(8).max(1));
    let mut offset = 0_usize;
    while offset < max_len {
        let rem = max_len - offset;
        let chunk_sz = [8_usize, 4, 2, 1]
            .into_iter()
            .find(|&csz| {
                csz <= rem && l_low.chunk_fits(offset, csz) && r_low.chunk_fits(offset, csz)
            })
            .unwrap_or(1);
        chunks.push((offset, chunk_sz));
        offset += chunk_sz;
    }
    chunks
}

/// Emits a big-endian unsigned integer (`i8`, `i16`, `i32`, or `i64`) for the `(offset, chunk_sz)`
///
/// window of `opnd`, using unaligned `llvm.load` + `llvm.intr.bswap` for in-bounds memory slices and
/// compile-time big-endian constants for literals / trailing space padding.
///
/// # Arguments
///
/// * `opnd` - Lowered fast alphanumeric comparison operand.
/// * `offset` - Zero-based byte offset within the comparison window.
/// * `chunk_sz` - Power-of-two chunk byte count (`1`, `2`, `4`, or `8`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_alpha_be_chunk_val<'ctx, 'b, 'e: 'b>(
    opnd: &LoweredAlphaCmpOperand<'_, 'ctx, 'b>,
    offset: usize,
    chunk_sz: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let bits = u32::try_from(chunk_sz * 8).unwrap_or(8);
    let word_ty: Type<'ctx> = IntegerType::new(raw, bits).into();
    if let LoweredAlphaCmpOperand::StaticSlice { static_len, .. } = opnd
        && offset < *static_len
    {
        let loaded = emit_alpha_eq_chunk_val(opnd, offset, chunk_sz, block, prog_ctx, state, loc);
        if chunk_sz == 1 || state.target_endianness.is_big_endian() {
            return loaded;
        }
        return append_val(
            block,
            llvm::intr_bswap(loaded, word_ty, loc),
            prog_ctx.fallback_val,
        );
    }
    let mut be_val = 0_u64;
    for idx in 0..chunk_sz {
        let b = match opnd {
            LoweredAlphaCmpOperand::ConstBytes { bytes, pad_byte } => {
                bytes.get(offset + idx).copied().unwrap_or(*pad_byte)
            }
            LoweredAlphaCmpOperand::StaticSlice { .. } => b' ',
        };
        be_val = (be_val << 8) | u64::from(b);
    }
    let imm_i64 = i64::from_ne_bytes(be_val.to_ne_bytes());
    if chunk_sz == 8 {
        emit_i64(imm_i64, block, prog_ctx, state, loc)
    } else {
        append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(word_ty, imm_i64).into(), loc),
            prog_ctx.fallback_val,
        )
    }
}

/// Lowers fixed-length ASCII alphanumeric equality and relational comparisons (`1..=64` bytes,
/// including `8`, `16`, `32`, and `64` bytes) directly to inline unaligned integer loads (`i64.load`
/// + `llvm.intr.bswap` + branchless `arith.select` on WASM/x86-64/ARM64) with `0` FFI calls.
///
/// # Arguments
///
/// * `op` - Relational operator.
/// * `lhs` - Left operand expression.
/// * `rhs` - Right operand expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if place view lowering fails.
fn try_lower_fast_alpha_cmp<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    lhs: &HirExpr,
    rhs: &HirExpr,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    if prog_ctx.has_ec_tracking
        || prog_ctx.prog.collating_sequence.is_some()
        || prog_ctx.prog.formatting.internal_charset != coblang_hir::HirInternalCharset::Ascii
    {
        return Ok(None);
    }
    let Some(l_op) = classify_fast_alpha_cmp_operand(lhs, prog_ctx.prog, state.interner) else {
        return Ok(None);
    };
    let Some(r_op) = classify_fast_alpha_cmp_operand(rhs, prog_ctx.prog, state.interner) else {
        return Ok(None);
    };
    let max_len = l_op.byte_len().max(r_op.byte_len());
    let l_low = lower_fast_alpha_operand(&l_op, block, prog_ctx, state);
    let r_low = lower_fast_alpha_operand(&r_op, block, prog_ctx, state);
    let chunks = collect_alpha_cmp_chunks(&l_low, &r_low, max_len);
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let true_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );

    if matches!(op, HirRelOp::Eq | HirRelOp::Ne) {
        let mut all_eq_opt: Option<Value<'ctx, 'b>> = None;
        for &(offset, chunk_sz) in &chunks {
            let lv = emit_alpha_eq_chunk_val(&l_low, offset, chunk_sz, block, prog_ctx, state, loc);
            let rv = emit_alpha_eq_chunk_val(&r_low, offset, chunk_sz, block, prog_ctx, state, loc);
            let eq_i1 = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Eq, lv, rv, loc),
                prog_ctx.fallback_val,
            );
            all_eq_opt = Some(all_eq_opt.map_or(eq_i1, |prev| {
                append_val(block, arith::andi(prev, eq_i1, loc), prog_ctx.fallback_val)
            }));
        }
        let all_eq = all_eq_opt.unwrap_or(true_i1);
        let out = if op == HirRelOp::Ne {
            append_val(
                block,
                arith::xori(all_eq, true_i1, loc),
                prog_ctx.fallback_val,
            )
        } else {
            all_eq
        };
        return finish_ok(Some(out), state);
    }

    let (strict_pred, last_pred) = match op {
        HirRelOp::Lt => (CmpiPredicate::Ult, CmpiPredicate::Ult),
        HirRelOp::Le => (CmpiPredicate::Ult, CmpiPredicate::Ule),
        HirRelOp::Gt => (CmpiPredicate::Ugt, CmpiPredicate::Ugt),
        _ => (CmpiPredicate::Ugt, CmpiPredicate::Uge),
    };
    let mut rel_acc_opt: Option<Value<'ctx, 'b>> = None;
    for &(offset, chunk_sz) in chunks.iter().rev() {
        let lv = emit_alpha_be_chunk_val(&l_low, offset, chunk_sz, block, prog_ctx, state, loc);
        let rv = emit_alpha_be_chunk_val(&r_low, offset, chunk_sz, block, prog_ctx, state, loc);
        rel_acc_opt = Some(rel_acc_opt.map_or_else(
            || {
                append_val(
                    block,
                    arith::cmpi(raw, last_pred, lv, rv, loc),
                    prog_ctx.fallback_val,
                )
            },
            |tail_cmp| {
                let word_eq = append_val(
                    block,
                    arith::cmpi(raw, CmpiPredicate::Eq, lv, rv, loc),
                    prog_ctx.fallback_val,
                );
                let word_strict = append_val(
                    block,
                    arith::cmpi(raw, strict_pred, lv, rv, loc),
                    prog_ctx.fallback_val,
                );
                append_val(
                    block,
                    arith::select(word_eq, tail_cmp, word_strict, loc),
                    prog_ctx.fallback_val,
                )
            },
        ));
    }
    finish_ok(Some(rel_acc_opt.unwrap_or(true_i1)), state)
}

/// Lowers an alphanumeric/group relational comparison (`CmpAlphaEx`) to an `i1` `Value`.
///
/// # Arguments
///
/// * `lhs` - Left-hand expression.
/// * `rhs` - Right-hand expression.
/// * `rel_v` - Encoded `RelCmpOp` `i32` value.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if operand lowering, collation table interning, or `CmpAlphaEx` dispatch fails.
fn lower_alpha_compare_cond<'ctx, 'b, 'e: 'b>(
    lhs: &HirExpr,
    rhs: &HirExpr,
    rel_v: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lk, lp, ll, lsp, lsl) = lower_move_source_args_ok(lhs, block, prog_ctx, state, loc);
    let (rk, rp, rl, rsp, rsl) = lower_move_source_args_ok(rhs, block, prog_ctx, state, loc);
    let (coll_ptr, coll_len) = if let Some(alpha) = prog_ctx
        .prog
        .collating_sequence
        .and_then(|idx| prog_ctx.prog.alphabets.get(idx))
    {
        emit_const_slice(&alpha.ranks, block, prog_ctx, state, loc)
    } else {
        let null_p = append_val(
            block,
            llvm::zero(llvm_ptr_type(state.ctx), loc),
            prog_ctx.fallback_val,
        );
        (null_p, emit_i64(0, block, prog_ctx, state, loc))
    };
    let res = emit_rt_call(
        RtDispatchTarget::CmpAlphaEx,
        &[
            lk, lp, ll, lsp, lsl, rk, rp, rl, rsp, rsl, rel_v, coll_ptr, coll_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
    let one = emit_i32(1, block, prog_ctx, state, loc);
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, res, one, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Returns `true` when `lhs` and `rhs` form an ISO COBOL algebraic numeric comparison.
///
/// # Arguments
///
/// * `lhs` - Left-hand operand expression.
/// * `rhs` - Right-hand operand expression.
fn is_numeric_cmp_pair(lhs: &HirExpr, rhs: &HirExpr) -> bool {
    let lc = classify_cmp_operand(lhs);
    let rc = classify_cmp_operand(rhs);
    matches!(
        (lc, rc),
        (CmpClass::Numeric, CmpClass::Numeric | CmpClass::FigZero)
            | (CmpClass::FigZero, CmpClass::Numeric)
    )
}

/// Operand category for relational comparison dispatch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CmpClass {
    /// Strict numeric operand.
    Numeric,
    /// `ZERO` figurative constant (adapts to numeric or alphanumeric).
    FigZero,
    /// Non-numeric (`Alphanumeric`, `Group`, `Edited`, `Pointer`, etc.).
    NonNumeric,
}

/// Classifies `expr` for numeric vs alphanumeric relational comparison.
///
/// # Arguments
///
/// * `expr` - Operand expression.
fn classify_cmp_operand(expr: &HirExpr) -> CmpClass {
    match expr {
        HirExpr::Place(pl) => match pl.effective_ty.category() {
            DataCategory::Numeric | DataCategory::Index | DataCategory::BooleanBit => {
                CmpClass::Numeric
            }
            _ => CmpClass::NonNumeric,
        },
        HirExpr::Const { value, .. } => match value {
            HirConstValue::Decimal { .. } | HirConstValue::Float(_) => CmpClass::Numeric,
            HirConstValue::Figurative(HirFigurative::Zero) => CmpClass::FigZero,
            _ => CmpClass::NonNumeric,
        },
        HirExpr::LengthOf(_) | HirExpr::Neg(_) | HirExpr::Binary { .. } => CmpClass::Numeric,
        HirExpr::M12Call(c) => match c.return_ty.category() {
            DataCategory::Numeric | DataCategory::Index => CmpClass::Numeric,
            _ => CmpClass::NonNumeric,
        },
        HirExpr::M20(m) => match m.as_ref() {
            coblang_hir::HirM20Expr::OoInlineInvoke(inv)
                if matches!(
                    inv.return_ty.category(),
                    DataCategory::Numeric | DataCategory::Index
                ) =>
            {
                CmpClass::Numeric
            }
            _ => CmpClass::NonNumeric,
        },
        HirExpr::AddressOf(_) | HirExpr::CallFunction { .. } => CmpClass::NonNumeric,
    }
}

/// Branch condition, `TRUE`/`FALSE` statement bodies, and span for `lower_if`.
struct IfStmtSpec<'a> {
    /// Branch condition.
    cond: &'a HirCondition,
    /// Statements for `TRUE` branch.
    then_body: &'a [HirStmt],
    /// Statements for `FALSE` branch.
    else_body: &'a [HirStmt],
    /// Statement source span.
    span: SourceSpan,
}

/// Lowers `HirStmt::If` into a structured `scf.if` operation.
///
/// # Arguments
///
/// * `spec` - Condition, `TRUE`/`FALSE` statement slices, and statement span.
/// * `bb_cache` - Active basic-block SSA register cache (read for `spec.cond`, then cleared across control flow).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if condition or branch body lowering fails.
fn lower_if<'ctx, 'b, 'e: 'b>(
    spec: &IfStmtSpec<'_>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(spec.span);
    let prev_cond_span = prog_ctx.cond_stmt_span.replace(Some(spec.span));
    let cond_res = if let HirCondition::Compare { op, lhs, rhs } = spec.cond
        && is_numeric_cmp_pair(lhs, rhs)
        && prog_ctx.prog.arithmetic_mode == coblang_hir::HirArithmeticMode::Native
        && !prog_ctx.has_ec_tracking
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_NO_FAST_COMPARE")
        && !prog_has_marker_item(prog_ctx.prog, state.interner, "__COBLANG_GNU_DEBUG_NUMERIC")
        && try_classify_fast_int_cmp_for_target(lhs, rhs, state.interner, state.pointer_width)
            .is_none()
        && let Some(dec_cmp) =
            try_classify_fast_decimal_cmp(lhs, rhs, prog_ctx.prog, state.interner)
    {
        emit_fast_decimal_cmp(*op, &dec_cmp, bb_cache, block, prog_ctx, state, loc)
    } else {
        lower_condition(spec.cond, spec.span, block, prog_ctx, state)
    };
    prog_ctx.cond_stmt_span.set(prev_cond_span);
    bb_cache.clear();
    let cond_val = cond_res?;

    let then_region = Region::new();
    let then_blk = then_region.append_block(Block::new(&[]));
    lower_stmt_slice_ok(spec.then_body, &then_blk, prog_ctx, state);
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_region = Region::new();
    let else_blk = else_region.append_block(Block::new(&[]));
    lower_stmt_slice_ok(spec.else_body, &else_blk, prog_ctx, state);
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));

    let _ignored = block.append_operation(scf::r#if(cond_val, &[], then_region, else_region, loc));
    finish_ok((), state)
}

/// Lowers `STOP RUN`, `GOBACK`, and `EXIT PROGRAM`.
///
/// # Arguments
///
/// * `mode` - Return/termination flavor.
/// * `code` - Optional explicit return-code expression.
/// * `span` - Statement source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if return-code evaluation or `cobol.stop_run` / `cobol.goback` construction fails.
fn lower_return<'ctx, 'b, 'e: 'b>(
    mode: HirReturnMode,
    code: Option<&HirExpr>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(span);
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    let _ignored = TypeAttribute::new(i32_ty);
    match mode {
        HirReturnMode::StopRun => {
            let status_val = if let Some(expr) = code {
                let v64 = eval_expr_as_i64(expr, block, prog_ctx, state)?;
                append_val(
                    block,
                    arith::trunci(v64, i32_ty, loc),
                    prog_ctx.fallback_val,
                )
            } else {
                let get_op =
                    crate::ops::unwrap_built_op(CobolGetReturnCodeOp.build(state.ctx, loc), loc);
                append_val(block, get_op, prog_ctx.fallback_val)
            };
            let op = crate::ops::unwrap_built_op(
                CobolStopRunOp { status: status_val }.build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            Ok(())
        }
        HirReturnMode::Goback | HirReturnMode::ExitProgram => {
            if let Some(expr) = code {
                let v64 = eval_expr_as_i64_ok(expr, block, prog_ctx, state);
                let cval = append_val(
                    block,
                    arith::trunci(v64, i32_ty, loc),
                    prog_ctx.fallback_val,
                );
                let set_op = crate::ops::unwrap_built_op(
                    CobolSetReturnCodeOp { code: cval }.build(state.ctx, loc),
                    loc,
                );
                let _ignored = block.append_operation(set_op);
            } else if prog_ctx.is_udf_unit() {
                keep_unit(
                    crate::lower_m11::emit_udf_returning_len_sync(block, prog_ctx, state, loc),
                    state,
                );
            } else {
                keep_unit(
                    crate::lower_m11::emit_returning_item_sync(block, prog_ctx, state, loc),
                    state,
                );
            }
            let gb_mode = match mode {
                HirReturnMode::ExitProgram => GobackMode::ExitProgram,
                HirReturnMode::Goback | HirReturnMode::StopRun => GobackMode::Goback,
            };
            let op = crate::ops::unwrap_built_op(
                CobolGobackOp { mode: gb_mode }.build(state.ctx, loc),
                loc,
            );
            let _ignored = block.append_operation(op);
            finish_ok((), state)
        }
    }
}

/// Registers `FUNCTION-ID` User-Defined Function units into module symbol and parameter tables.
///
/// # Arguments
///
/// * `functions` - Lowered HIR `FUNCTION-ID` units.
/// * `interner` - Symbol interner for external name lookup.
/// * `sym_tables` - Mutable symbol deduplication tables.
/// * `emitted_rc_roots` - Root `RETURN-CODE` storage slot list.
/// * `udf_unit_ids` - Set of UDF `ProgramUnitId`s.
/// * `udf_param_types` - Output map of `__UDF_<EXT>` formal parameter types and formatting.
/// * `flattened` - Flattened `(program, rc_sym)` emission queue.
fn register_udf_units_m12<'a>(
    functions: &'a [coblang_hir::HirFunction],
    interner: &SymbolInterner,
    sym_tables: &mut ProgramSymbolTables,
    emitted_rc_roots: &mut Vec<(String, SourceSpan)>,
    udf_unit_ids: &mut BTreeSet<ProgramUnitId>,
    udf_param_types: &mut BTreeMap<
        String,
        (Vec<Option<HirType>>, coblang_hir::HirProgramFormatting),
    >,
    flattened: &mut Vec<(&'a HirProgram, String)>,
) {
    for (udf_idx, udf) in functions.iter().enumerate() {
        let rc_sym = format!("__coblang_rc_udf_{udf_idx}");
        emitted_rc_roots.push((rc_sym.clone(), udf.body.span));
        let ext_orig = interner
            .resolve_original(udf.external_name)
            .unwrap_or("UDF");
        let ext_upper = ext_orig.trim().to_ascii_uppercase();
        let udf_key = format!("__UDF_{ext_upper}");
        let param_tys: Vec<Option<HirType>> = udf
            .body
            .using_params
            .iter()
            .filter(|up| up.source == coblang_hir::HirParamSource::Using)
            .map(|up| {
                if up.length_mode == coblang_hir::HirParamLengthMode::AnyLength {
                    None
                } else {
                    udf.body
                        .data_items
                        .get(up.item.as_u32() as usize)
                        .map(|di| di.ty.clone())
                }
            })
            .collect();
        let _ignored = udf_param_types.insert(udf_key.clone(), (param_tys, udf.body.formatting));
        let base_canon = mangle_program_symbol(ext_orig, SymbolMangleStyle::CobolCanonical);
        let canon = if sym_tables.used_syms.insert(base_canon.clone()) {
            base_canon
        } else {
            let fallback_canon = mangle_program_symbol(&udf_key, SymbolMangleStyle::CobolCanonical);
            let _ignored = sym_tables.used_syms.insert(fallback_canon.clone());
            fallback_canon
        };
        let candidate_alias = compute_raw_c_alias(ext_orig);
        let raw_alias = if !candidate_alias.is_empty()
            && sym_tables.used_syms.insert(candidate_alias.clone())
        {
            candidate_alias
        } else {
            String::new()
        };
        sym_tables.in_module_programs.insert(udf_key, canon.clone());
        sym_tables
            .program_symbols
            .insert(udf.body.id, (canon, raw_alias));
        let _ignored = udf_unit_ids.insert(udf.body.id);
        flattened.push((&udf.body, rc_sym));
    }
}

/// Resolves the ISO `EXCEPTION-LOCATION` paragraph or `para OF section` label for `body_ctx`.
///
/// # Arguments
///
/// * `body_ctx` - Active body execution context.
/// * `prog` - Enclosing HIR program.
/// * `interner` - Symbol interner.
fn resolve_active_proc_label(
    body_ctx: BodyExecContext,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<String> {
    match body_ctx {
        BodyExecContext::Paragraph { pid, .. } => prog.procedures.get(pid as usize).and_then(|p| {
            interner.resolve_original(p.name).ok().map(|pname| {
                if p.kind == coblang_hir::HirProcKind::SectionHeader {
                    return pname.to_owned();
                }
                let enclosing_sec = prog
                    .procedures
                    .get(..pid as usize)
                    .and_then(|prefix| {
                        prefix.iter().rev().find(|cand| {
                            cand.kind == coblang_hir::HirProcKind::SectionHeader
                                && cand.section_end.as_u32() >= pid
                        })
                    })
                    .and_then(|sec| interner.resolve_original(sec.name).ok());
                enclosing_sec
                    .map_or_else(|| pname.to_owned(), |sname| format!("{pname} OF {sname}"))
            })
        }),
        BodyExecContext::ProgramEntry | BodyExecContext::EntryHelper => None,
    }
}

/// Computes `(base_item_len_val, effective_len_i64)` for a `HirPlace`, accounting for `ANY LENGTH` and dynamic `ODO`.
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `hir_item` - Optional underlying [`HirDataItem`].
/// * `static_elem_len` - Static element byte length from storage layout.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if dynamic ODO or `ANY LENGTH` size emission fails.
fn compute_place_item_lengths<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    hir_item: Option<&HirDataItem>,
    static_elem_len: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let any_len_slot = find_any_length_using_slot(place.item, prog_ctx);
    let pic_l_dep = (!place
        .check_mask
        .contains(ExceptionCheckMask::STATIC_PIC_L_LEN))
    .then(|| prog_ctx.prog.pic_l_depending.get(&place.item).copied())
    .flatten();

    let base_item_len_val = if let Some(slot_idx) = any_len_slot {
        keep_ok(
            load_any_length_param_size(slot_idx, block, prog_ctx, state, loc),
            prog_ctx.fallback_val,
            state,
        )
    } else if let Some(dep_pair) = pic_l_dep {
        eval_pic_l_depending_len(
            dep_pair,
            static_elem_len,
            place,
            block,
            prog_ctx,
            state,
            loc,
        )
    } else if !matches!(
        place.effective_ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::StaticSize,
            ..
        }
    ) && let Some(it) = hir_item.filter(|it| {
        matches!(
            it.ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
    }) {
        keep_ok(
            compute_dynamic_elem_len(it, place.check_mask, place.span, block, prog_ctx, state),
            prog_ctx.fallback_val,
            state,
        )
    } else if place.refmod.is_some()
        && let Some(it) = hir_item.filter(|it| it.parent.is_some())
        && (!place.check_mask.contains(ExceptionCheckMask::BOUND_REF_MOD)
            || place
                .check_mask
                .contains(ExceptionCheckMask::REF_MOD_GROUP_BOUNDS)
            || prog_has_marker_item(
                prog_ctx.prog,
                state.interner,
                "__COBLANG_REFMOD_GROUP_BOUNDS",
            ))
    {
        let group_rem = compute_root_group_remaining_extent(it, prog_ctx.prog, static_elem_len);
        emit_i64(i64::from(group_rem.max(1)), block, prog_ctx, state, loc)
    } else {
        emit_i64(
            i64::from(static_elem_len.max(1)),
            block,
            prog_ctx,
            state,
            loc,
        )
    };

    let len_i64 = if any_len_slot.is_some()
        || pic_l_dep.is_some()
        || matches!(
            place.effective_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        ) {
        base_item_len_val
    } else {
        emit_i64(
            i64::from(
                place
                    .effective_ty
                    .static_byte_size_for_target(state.pointer_width)
                    .max(1),
            ),
            block,
            prog_ctx,
            state,
            loc,
        )
    };
    finish_ok((base_item_len_val, len_i64), state)
}

/// Evaluates the clamped dynamic byte length of a `PIC L ... DEPENDING ON` item.
///
/// # Arguments
///
/// * `dep_pair` - `(dep_id, filler_ord)` metadata from `pic_l_depending`.
/// * `static_elem_len` - Maximum static byte capacity.
/// * `place` - Accessed [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn eval_pic_l_depending_len<'ctx, 'b, 'e: 'b>(
    dep_pair: (DataItemId, u32),
    static_elem_len: u32,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (dep_id, filler_ord) = dep_pair;
    let bound_max = static_elem_len.max(1);
    let synth_dim = HirOccursDim {
        min: 1,
        max: bound_max,
        element_byte_stride: 1,
        depending_on: Some(dep_id),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    };
    let filler_lbl = format!("FILLER {filler_ord}");
    let raw_odo = keep_ok(
        eval_odo_dim_checked(
            (&synth_dim, &filler_lbl),
            place.check_mask,
            place.span,
            block,
            prog_ctx,
            state,
        ),
        None,
        state,
    )
    .unwrap_or(prog_ctx.fallback_val);
    clamp_count_i64(raw_odo, bound_max, block, prog_ctx, state, loc)
}

/// Resolves the runtime `USING` parameter slot index for a `PIC X ANY LENGTH` formal item.
///
/// # Arguments
///
/// * `item_id` - Target [`DataItemId`] referenced by a place expression.
/// * `prog_ctx` - Active program lowering context.
#[must_use]
fn find_any_length_using_slot(
    item_id: DataItemId,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<usize> {
    prog_ctx
        .prog
        .using_params
        .iter()
        .filter(|p| p.source == coblang_hir::HirParamSource::Using)
        .enumerate()
        .find(|(_, p)| {
            p.item == item_id && p.length_mode == coblang_hir::HirParamLengthMode::AnyLength
        })
        .map(|(ord, _)| ord + usize::from(prog_ctx.is_udf_unit()))
}

/// Computes the remaining byte extent from `item`'s offset to the end of its enclosing root `01` group.
///
/// # Arguments
///
/// * `item` - Subordinate [`HirDataItem`] being reference-modified.
/// * `prog` - Enclosing [`HirProgram`].
/// * `static_elem_len` - Fallback static element byte size.
#[must_use]
fn compute_root_group_remaining_extent(
    item: &HirDataItem,
    prog: &HirProgram,
    static_elem_len: u32,
) -> u32 {
    let mut root = item;
    for _ in 0..prog.data_items.len() {
        let Some(p) = root
            .parent
            .and_then(|pid| prog.data_items.get(pid.as_u32() as usize))
        else {
            break;
        };
        root = p;
    }
    root.total_byte_size
        .saturating_sub(item.byte_offset.as_u32())
        .max(static_elem_len)
}

/// Emits program-entry startup prologues (M11, M12, M13, M20, deferred `.bss`) or paragraph debug reset.
///
/// # Arguments
///
/// * `spec` - Per-body [`ProgramBodySpec`].
/// * `env` - Shared [`ProgramBodySharedEnv`].
/// * `entry_block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Body source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if emitting any startup prologue call fails.
fn emit_body_startup_prologues<'ctx, 'b, 'e: 'b>(
    spec: &ProgramBodySpec<'_>,
    env: &ProgramBodySharedEnv<'_>,
    entry_block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if spec.body_ctx == BodyExecContext::ProgramEntry {
        if env.prog.initial_state == HirInitialState::ResetInitial
            || env.prog.recursivity == HirRecursivity::Recursive
        {
            let rc_ptr = emit_storage_ptr(
                &prog_ctx.rc_slot_sym,
                0,
                4,
                entry_block,
                prog_ctx,
                state,
                loc,
            );
            let z32 = emit_i32(0, entry_block, prog_ctx, state, loc);
            let _ignored = entry_block.append_operation(llvm::store(
                state.ctx.raw(),
                z32,
                rc_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        keep_unit(
            crate::lower_m12::emit_m12_module_enter(entry_block, prog_ctx, state, loc),
            state,
        );
        keep_unit(
            crate::lower_m13::emit_m13_recursive_prologue(
                env.canon_sym,
                entry_block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
        keep_unit(
            crate::lower_m11::emit_external_roots_startup(
                &env.storage.roots,
                entry_block,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    }
    if let Some((guard_sym, roots)) = spec.bss_startup {
        keep_unit(
            emit_deferred_bss_startup(guard_sym, roots, entry_block, prog_ctx, state, loc),
            state,
        );
    }
    if spec.body_ctx == BodyExecContext::ProgramEntry {
        keep_unit(
            crate::lower_m11::emit_m11_program_entry_prologue(entry_block, prog_ctx, state, loc),
            state,
        );
        if !prog_ctx.is_udf_unit() {
            keep_unit(
                emit_program_entry_mode_turns(env.prog, entry_block, prog_ctx, state, loc),
                state,
            );
        }
        let oo_regs = std::mem::take(&mut state.oo_regs);
        let res =
            crate::lower_m20::emit_m20_oo_startup(&oo_regs, entry_block, prog_ctx, state, loc);
        state.oo_regs = oo_regs;
        keep_unit(res, state);
    }
    if let BodyExecContext::Paragraph { pid, .. } = spec.body_ctx
        && state.m13_units.get(&env.prog.id).is_some_and(|u| {
            u.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode
        })
        && let Some(p) = env.prog.procedures.get(pid as usize)
        && !starts_with_user_debug_trace(&p.statements)
        && !(p.kind == coblang_hir::HirProcKind::SectionHeader && p.statements.is_empty())
    {
        let zero_32 = emit_i32(0, entry_block, prog_ctx, state, loc);
        let _ignored = emit_rt_call(
            RtDispatchTarget::M13DebugSetSuppress,
            &[zero_32],
            entry_block,
            prog_ctx,
            state,
            loc,
        );
    }
    if has_independent_segment_alter(env.prog, env.alterable_procs) {
        keep_unit(
            emit_segment_alter_prologue(spec.body_ctx, entry_block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Returns `true` when `stmts` starts with a user-visible NIST `DB` [`HirStmt::DebugTrace`]
/// rather than an internal `__M13_RT__:*` runtime hook or ordinary statement.
///
/// # Arguments
///
/// * `stmts` - Paragraph body statement slice.
fn starts_with_user_debug_trace(stmts: &[HirStmt]) -> bool {
    let Some(HirStmt::DebugTrace(dt)) = stmts.first() else {
        return false;
    };
    !dt.line_text.starts_with("__M13_RT__:")
}

/// Emits per-program `-98` (`NO_FAST_COMPARE`) and `-97` (`GNU_DEBUG_NUMERIC`) runtime turn flags on entry.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `entry_block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Entry source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if emitting `M13SetTurn` dispatches fails.
fn emit_program_entry_mode_turns<'ctx, 'b, 'e: 'b>(
    prog: &HirProgram,
    entry_block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let fast_cmp_mode = i32::from(!prog_has_marker_item(
        prog,
        state.interner,
        "__COBLANG_NO_FAST_COMPARE",
    ));
    let fc_id = emit_i32(-98, entry_block, prog_ctx, state, loc);
    let fc_val = emit_i32(fast_cmp_mode, entry_block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13SetTurn,
        &[fc_id, fc_val],
        entry_block,
        prog_ctx,
        state,
        loc,
    );
    let gnu_dbg_num = i32::from(prog_has_marker_item(
        prog,
        state.interner,
        "__COBLANG_GNU_DEBUG_NUMERIC",
    ));
    let gn_id = emit_i32(-97, entry_block, prog_ctx, state, loc);
    let gn_val = emit_i32(gnu_dbg_num, entry_block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::M13SetTurn,
        &[gn_id, gn_val],
        entry_block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Conditionally resets `ALTER`able `GO TO` slots in segment `seg` when `entered_fresh` is true.
///
/// # Arguments
///
/// * `seg` - Independent segment priority (`>= 50`).
/// * `entered_fresh` - Boolean `i1` value indicating segment transition.
/// * `i32_ty` - 32-bit integer MLIR type.
/// * `block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Body source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if emitting storage pointers for `ALTER` slots fails.
fn emit_independent_segment_reset<'ctx, 'b, 'e: 'b>(
    seg: u8,
    entered_fresh: Value<'ctx, 'b>,
    i32_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    for (&alt_pid, &init_tgt) in prog_ctx.alterable_procs {
        let in_same_seg = prog_ctx
            .prog
            .procedures
            .get(alt_pid as usize)
            .is_some_and(|p| p.segment_priority == seg);
        if !in_same_seg {
            continue;
        }
        let asym = format!("__cobol_alter_{}_{alt_pid}", prog_ctx.canon_sym);
        let a_ptr = emit_storage_ptr(&asym, 0, 4, block, prog_ctx, state, loc);
        let cur_tgt = append_val(
            block,
            llvm::load(
                state.ctx.raw(),
                a_ptr,
                i32_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let init_v = emit_i32(init_tgt, block, prog_ctx, state, loc);
        let next_tgt = append_val(
            block,
            arith::select(entered_fresh, init_v, cur_tgt, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            state.ctx.raw(),
            next_tgt,
            a_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
    finish_ok((), state)
}

/// Updates `@__cobol_active_seg_<sym>` and resets `ALTER`able `GO TO` slots when freshly entering an independent segment (`>= 50`).
///
/// # Arguments
///
/// * `body_ctx` - Active [`BodyExecContext`].
/// * `block` - Body entry block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Body source location.
///
/// # Errors
///
/// Propagates [`CoblangError`] if emitting segment state or `ALTER` reset pointers fails.
fn emit_segment_alter_prologue<'ctx, 'b, 'e: 'b>(
    body_ctx: BodyExecContext,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let i32_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 32).into();
    let seg_sym = format!("__cobol_active_seg_{}", prog_ctx.canon_sym);
    let seg_ptr = emit_storage_ptr(&seg_sym, 0, 4, block, prog_ctx, state, loc);
    match body_ctx {
        BodyExecContext::ProgramEntry => {
            let neg_one = emit_i32(-1, block, prog_ctx, state, loc);
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                neg_one,
                seg_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        BodyExecContext::EntryHelper => {
            let zero = emit_i32(0, block, prog_ctx, state, loc);
            let _ignored = block.append_operation(llvm::store(
                state.ctx.raw(),
                zero,
                seg_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        BodyExecContext::Paragraph { pid, .. } => {
            let seg = prog_ctx
                .prog
                .procedures
                .get(pid as usize)
                .map_or(0, |p| p.segment_priority);
            let seg_i32 = emit_i32(i32::from(seg), block, prog_ctx, state, loc);
            if seg >= 50 {
                let prev_seg = append_val(
                    block,
                    llvm::load(
                        state.ctx.raw(),
                        seg_ptr,
                        i32_ty,
                        loc,
                        llvm::LoadStoreOptions::new(),
                    ),
                    prog_ctx.fallback_val,
                );
                let _ignored = block.append_operation(llvm::store(
                    state.ctx.raw(),
                    seg_i32,
                    seg_ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
                let entered_fresh = append_val(
                    block,
                    arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, prev_seg, seg_i32, loc),
                    prog_ctx.fallback_val,
                );
                keep_unit(
                    emit_independent_segment_reset(
                        seg,
                        entered_fresh,
                        i32_ty,
                        block,
                        prog_ctx,
                        state,
                        loc,
                    ),
                    state,
                );
            } else {
                let _ignored = block.append_operation(llvm::store(
                    state.ctx.raw(),
                    seg_i32,
                    seg_ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
            }
        }
    }
    finish_ok((), state)
}

/// Queries the caller-supplied runtime byte size of an `ANY LENGTH` `LINKAGE` parameter slot.
///
/// # Arguments
///
/// * `slot_idx` - Zero-based parameter slot index in `GetCallParam`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if emitting the `GetCallParam` runtime call fails.
fn load_any_length_param_size<'ctx, 'b, 'e: 'b>(
    slot_idx: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let one_e = emit_i64(1, prog_ctx.entry_block, prog_ctx, state, loc);
    let sz_slot = append_val(
        prog_ctx.entry_block,
        llvm::alloca(
            raw,
            one_e,
            ptr_ty,
            loc,
            llvm::AllocaOptions::new().elem_type(Some(TypeAttribute::new(i64_ty))),
        ),
        prog_ctx.fallback_val,
    );
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        raw,
        z64,
        sz_slot,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let idx_v = emit_i64(
        i64::try_from(slot_idx).unwrap_or(0),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::GetCallParam,
        &[idx_v, sz_slot],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(
        append_val(
            block,
            llvm::load(raw, sz_slot, i64_ty, loc, llvm::LoadStoreOptions::new()),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

/// Emits `CheckSub` bounds validation and non-fatal `EC-BOUND-SUBSCRIPT` clamping for one dimension.
///
/// # Arguments
///
/// * `dim_bounds` - `(idx_val, static_max, odo_opt)` tuple for the subscript dimension.
/// * `diag_site` - `(is_fatal, loc_ptr, loc_len, span)` diagnostic metadata.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if emitting `CheckSub` or exception location arming fails.
fn emit_checked_subscript_dim<'ctx, 'b, 'e: 'b>(
    dim_bounds: (Value<'ctx, 'b>, u32, Option<Value<'ctx, 'b>>),
    diag_site: (
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        Value<'ctx, 'b>,
        SourceSpan,
    ),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (mut idx_val, static_max, odo_opt) = dim_bounds;
    let (is_fatal, loc_ptr, loc_len, span) = diag_site;
    let active_max_opt = odo_opt.map_or_else(
        || {
            if static_max == u32::MAX {
                None
            } else {
                Some(emit_i64(i64::from(static_max), block, prog_ctx, state, loc))
            }
        },
        Some,
    );
    if let Some(max_val) = active_max_opt {
        if prog_ctx.has_ec_tracking {
            crate::lower_m13::emit_arm_stmt_location("", span, block, prog_ctx, state, loc);
        }
        let sub_rc = emit_rt_call(
            RtDispatchTarget::CheckSub,
            &[idx_val, max_val, is_fatal, loc_ptr, loc_len],
            block,
            prog_ctx,
            state,
            loc,
        );
        if prog_ctx.has_ec_tracking {
            let two_32 = emit_i32(2, block, prog_ctx, state, loc);
            let is_clamped = append_val(
                block,
                arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, sub_rc, two_32, loc),
                prog_ctx.fallback_val,
            );
            let one_64 = emit_i64(1, block, prog_ctx, state, loc);
            idx_val = append_val(
                block,
                arith::select(is_clamped, one_64, idx_val, loc),
                prog_ctx.fallback_val,
            );
        }
    }
    finish_ok(idx_val, state)
}

/// Lowers a [`HirConstValue`] literal or figurative constant into `MoveDesc` source SSA arguments.
///
/// # Arguments
///
/// * `value` - HIR constant literal or figurative constant.
/// * `empty_spec` - `(empty_ptr, zero_i64)` sentinel slice for literal sources without field specs.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns [`CoblangError`] if interning constant literal bytes or parsing floating literals fails.
fn lower_const_move_source_args<'ctx, 'b, 'e: 'b>(
    value: &HirConstValue,
    empty_spec: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let (empty_ptr, zero_i64) = empty_spec;
    match value {
        HirConstValue::Bytes(bytes) => {
            let (p, l) = emit_const_slice(bytes, block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::AlphanumericLiteral.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok((k, p, l, empty_ptr, zero_i64))
        }
        HirConstValue::NationalBytes(be_bytes) => crate::lower_m17::emit_m17_const_move_args(
            be_bytes,
            RuntimeMoveSourceKind::NationalLiteral,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirConstValue::Utf8Bytes(u8_bytes) => crate::lower_m17::emit_m17_const_move_args(
            u8_bytes,
            RuntimeMoveSourceKind::Utf8Literal,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirConstValue::Figurative(fig) => {
            let (rk, pat): (RuntimeMoveSourceKind, &[u8]) = match fig {
                HirFigurative::Zero => (RuntimeMoveSourceKind::FigZero, &[]),
                HirFigurative::Space => (RuntimeMoveSourceKind::FigSpace, &[]),
                HirFigurative::HighValue => (RuntimeMoveSourceKind::FigHigh, &[]),
                HirFigurative::LowValue => (RuntimeMoveSourceKind::FigLow, &[]),
                HirFigurative::Quote => (RuntimeMoveSourceKind::FigQuote, &[]),
                HirFigurative::Null => (RuntimeMoveSourceKind::FigNull, &[]),
                HirFigurative::All(p) => (RuntimeMoveSourceKind::FigAll, p.as_slice()),
            };
            let (p, l) = emit_const_slice(pat, block, prog_ctx, state, loc);
            let k = emit_i32(rk.to_abi_code(), block, prog_ctx, state, loc);
            Ok((k, p, l, empty_ptr, zero_i64))
        }
        HirConstValue::Decimal { text, scale, sign } => {
            let raw = state.interner.resolve_original(*text).unwrap_or("0");
            let ascii = format_hir_decimal_ascii(raw, *scale, *sign);
            let (p, l) = emit_const_slice(ascii.as_bytes(), block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::DecimalAscii.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok((k, p, l, empty_ptr, zero_i64))
        }
        HirConstValue::Float(sym) => {
            let raw = state.interner.resolve_original(*sym).unwrap_or("0");
            let ascii = raw.trim().replace(',', ".");
            let (p, l) = emit_const_slice(ascii.as_bytes(), block, prog_ctx, state, loc);
            let k = emit_i32(
                RuntimeMoveSourceKind::DecimalAscii.to_abi_code(),
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((k, p, l, empty_ptr, zero_i64), state)
        }
    }
}
