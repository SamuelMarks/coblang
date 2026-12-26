//! HIR-to-`cobol` MLIR 20 dialect lowering pass.

/// Submodule `control_flow` of `lower_from_hir`.
pub mod control_flow;
/// Submodule `decimal_and_divrem` of `lower_from_hir`.
pub mod decimal_and_divrem;
/// Submodule `driver_ext` of `lower_from_hir`.
mod driver_ext;
/// Submodule `driver_ext_part2` of `lower_from_hir`.
mod driver_ext_part2;
/// Submodule `fast_edit_display` of `lower_from_hir`.
pub mod fast_edit_display;
/// Submodule `fast_int_arith` of `lower_from_hir`.
mod fast_int_arith;
/// Submodule `fast_moves` of `lower_from_hir`.
pub mod fast_moves;
/// Submodule `place_views` of `lower_from_hir`.
pub mod place_views;
/// Submodule `program_entry` of `lower_from_hir`.
pub mod program_entry;
/// Submodule `state` of `lower_from_hir`.
pub mod state;
/// Submodule `storage_globals` of `lower_from_hir`.
pub mod storage_globals;

use crate::context::CobolMlirContext;
use crate::fast_decimal::{
    FastDecimalLoadKind, FastDecimalLoweringPolicy, FastDecimalStoreKind, FastNumericWidth,
    HoistedLoopDecimalSlot,
};
use crate::opt_fastpath::{
    FastIntArithPlan, FastIntBinOp, FastIntBoundRule, FastIntWidth, ModuloSemantics,
};
use crate::storage_init::ProgramStoragePlan;
use coblang_common::{CoblangError, DataItemId, PointerByteWidth, ProgramUnitId, SourceSpan};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    HirCondition, HirConstValue, HirDataItem, HirDivideRemainderSpec, HirExpr, HirPlace,
    HirProgram, HirStmt, HirType, Signedness,
};
use melior::ir::{Block, Module, OperationRef, Type, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) use self::control_flow::eval_expr_as_i64;
pub(crate) use self::decimal_and_divrem::{
    emit_fast_int_mod_rem, lower_intrinsic_as_move_source, lower_move_source_args,
};
pub(crate) use self::fast_edit_display::{emit_decimal_expr, emit_size_error_branch};
pub(crate) use self::fast_moves::{lower_stmt, lower_stmt_slice};
pub(crate) use self::place_views::{is_static_sbcs_item, lower_place_refmod};
pub(crate) use self::program_entry::{
    const_to_display_bytes, emit_display_operand, lower_condition,
};
pub(crate) use self::state::{
    append_val, append_val_pair, dummy_place_view, finish_ok, keep_ok, keep_unit,
    resolve_span_or_unknown, unimpl,
};
pub use self::state::{lower_hir_to_cobol_mlir, lower_hir_to_cobol_mlir_with_policy};
pub(crate) use self::storage_globals::{
    emit_const_slice, emit_i32, emit_i64, emit_rt_call, emit_spec_slice, emit_storage_ptr,
    eval_expr_as_i64_ok, expr_span, lower_move_source_args_ok,
    lower_place_static_dump_registration, lower_place_view, lower_place_view_allow_null,
    lower_place_view_allow_null_ok, lower_place_view_ok, lower_stmt_ok, lower_stmt_slice_ok,
};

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

/// Per-body specification passed to `emit_program_or_para_body`.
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

/// Shared program-level references passed to `emit_program_or_para_body`.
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

/// Outcome of attempting inline `memset` / `memcpy` fast-path emission for `HirStmt::Move`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FastMoveOutcome {
    /// Fast-path MLIR ops (`cobol.init` or `cobol.move`) were emitted directly.
    Emitted,
    /// Move requires general runtime conversion (`@coblang_rt_move`).
    FallbackToRuntime,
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

/// Pre-evaluated `(ptr, len, optional (spec_ptr, spec_len))` tuple for an `M12Call` inside `DISPLAY`.
type PreEvalM12Display<'ctx, 'b> = (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Option<(Value<'ctx, 'b>, Value<'ctx, 'b>)>,
);

/// Logical short-circuit connective (`AND` vs `OR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortCircuitKind {
    /// `lhs AND rhs`: evaluates `rhs` only when `lhs` is true.
    And,
    /// `lhs OR rhs`: evaluates `rhs` only when `lhs` is false.
    Or,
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

/// Maximum static ASCII byte length lowered inline via wide `i64`/`i32`/`i16`/`i8` loads (`64` bytes).
const MAX_FAST_ALPHA_EQ_BYTES: usize = 64;

/// Compile-time slice classification for `try_lower_fast_alpha_cmp`.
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

/// Lowered operand for `try_lower_fast_alpha_cmp` pairing static slices directly with their SSA pointer.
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
