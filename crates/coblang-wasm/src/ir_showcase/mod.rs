//! Pure-Rust COBOL HIR -> `cobol.*` MLIR -> opaque-pointer LLVM IR (`.ll`) -> multi-target
//! assembly (`.wat` + validated `.wasm`, `x86_64` Intel/AT&T SysV, and `AArch64` AAPCS64) showcase
//! compiler with `-O0`..`-O3` optimization passes and exact 1-based line-correlation provenance.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `hir_to_ir_plan` of `ir_showcase`.
mod hir_to_ir_plan;
/// Submodule `llvm_ir_printer` of `ir_showcase`.
mod llvm_ir_printer;
/// Submodule `mlir_printer` of `ir_showcase`.
mod mlir_printer;
/// Submodule `native_asm_printer` of `ir_showcase`.
mod native_asm_printer;
/// Submodule `wat_and_wasm_emitter` of `ir_showcase`.
mod wat_and_wasm_emitter;

use crate::playground_sdk::StructuredDiagnostic;
use crate::wasm_binary::ValidatedWasmArtifactSummary;
use coblang_common::{
    ColumnNumber, DataItemId, Dialect, LineNumber, OptimizationLevel, ProcedureId,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{HirProgram, HirReturnMode, HirRounding};
use coblang_pic::MoveFieldDesc;
use std::collections::{BTreeMap, BTreeSet};

pub use self::hir_to_ir_plan::{
    compile_hir_showcase, compute_split64_pow10_magic, encode_base64, make_move_desc,
    select_primary_program, split_data_and_bss_tail,
};
pub use self::native_asm_printer::{
    apply_const_initializer, describe_hir_type, encode_const_into_slice, format_hex_preview,
    parse_hir_const_decimal, sanitize_ir_symbol,
};

/// Instruction syntax flavor for `x86_64` System V AMD64 assembly output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum X86AsmSyntax {
    /// Intel syntax (`.intel_syntax noprefix`, `mov rax, rdi`).
    Intel,
    /// AT&T syntax (`.att_syntax prefix`, `movq %rdi, %rax`).
    Att,
}

/// Target assembly architecture selected for showcase code generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShowcaseAsmTarget {
    /// WebAssembly Text Format (`.wat`) paired with a validated Core WebAssembly `.wasm` binary.
    Wasm32Wat,
    /// 64-bit `x86_64` System V ABI assembly (`Intel` or `AT&T` syntax).
    X86_64(X86AsmSyntax),
    /// 64-bit `AArch64` AAPCS64 assembly.
    Aarch64,
}

/// Inclusive 1-based `[start_line, end_line]` range inside an emitted MLIR, LLVM IR, or ASM text buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IrLineRange {
    /// Validated 1-based first line of the emitted construct.
    pub start_line: LineNumber,
    /// Validated 1-based inclusive last line of the emitted construct (`>= start_line`).
    pub end_line: LineNumber,
}

/// Cross-stage 1-based line correlation linking one COBOL source line to its MLIR, LLVM IR, and ASM line spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineCorrelation {
    /// Validated 1-based COBOL source line number.
    pub source_line: LineNumber,
    /// Inclusive 1-based line range inside `mlir_text`, if lowered.
    pub mlir_range: Option<IrLineRange>,
    /// Inclusive 1-based line range inside `llvm_ir_text`, if lowered.
    pub llvm_range: Option<IrLineRange>,
    /// Inclusive 1-based line range inside `asm_text`, if lowered.
    pub asm_range: Option<IrLineRange>,
}

/// Backing Data Division storage slab category shared by [`compile_hir_showcase`] and the HIR step-debugger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlabSectionKind {
    /// Resident `WORKING-STORAGE` (including `EXTERNAL`, `GLOBAL`, `FILE` record areas, and special registers).
    WorkingStorage,
    /// Per-invocation `LOCAL-STORAGE SECTION`.
    LocalStorage,
    /// Caller-bound `LINKAGE SECTION`.
    Linkage,
}

/// Resolved 1-based source coordinates (`file`, `line`, `column`) attached to an IR declaration or statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrSourceLoc {
    /// Source file display path.
    pub file: String,
    /// Validated 1-based source line.
    pub line: LineNumber,
    /// Validated 1-based source column.
    pub column: ColumnNumber,
    /// Whether this location originated from a real user source span (`true` -> recorded in [`LineCorrelation`]).
    pub track_correlation: bool,
}

/// Resolved Data Division item layout entry inside a [`ProgramSlabPlan`].
#[derive(Debug, Clone)]
pub struct FieldSlabEntry {
    /// Owning HIR [`DataItemId`].
    pub id: DataItemId,
    /// Canonical COBOL data-item name (`"FILLER"` when unnamed).
    pub name: String,
    /// COBOL level number (`1..=49`, `66`, `77`).
    pub level: u8,
    /// Optional parent group [`DataItemId`].
    pub parent: Option<DataItemId>,
    /// Ordered direct child [`DataItemId`]s.
    pub children: Vec<DataItemId>,
    /// Backing storage slab kind.
    pub slab: SlabSectionKind,
    /// Base byte offset of occurrence `(1, ...)` within the slab `Vec<u8>`.
    pub slab_offset: usize,
    /// Single-occurrence byte size (`>= 1`).
    pub single_byte_size: usize,
    /// Total static byte size across all `OCCURS` multipliers (`>= 1`).
    pub total_byte_size: usize,
    /// Human-readable COBOL `USAGE` / storage representation label (`"COMP-3"`, `"COMP-5"`, `"PIC U(n)"`, etc.).
    pub usage_label: &'static str,
    /// Synthesized `PICTURE` / layout summary string (e.g. `"S9(7)V99"`, `"X(16)"`, `"U(8)"`).
    pub pic_summary: String,
    /// Runtime [`MoveFieldDesc`] driving `coblang-pic` `MOVE`, numeric decoding, and `DISPLAY` formatting.
    pub desc: MoveFieldDesc,
    /// Whether this item is an internal compiler-synthesized special register (`RETURN-CODE`, `TALLY`, etc.).
    pub is_special_register: bool,
    /// Resolved source location of the declaration.
    pub loc: IrSourceLoc,
}

/// Flat `Vec<u8>` initial storage slabs and per-item layout directory for one [`HirProgram`].
#[derive(Debug, Clone)]
pub struct ProgramSlabPlan {
    /// Canonical `PROGRAM-ID` name.
    pub program_name: String,
    /// Sanitized lowercase symbol stem (`[a-z0-9_]+`) for IR identifiers.
    pub symbol_stem: String,
    /// Initial `WORKING-STORAGE` byte image (`VALUE` clauses pre-encoded).
    pub working_init: Vec<u8>,
    /// Initial `LOCAL-STORAGE` byte image (`VALUE` clauses pre-encoded).
    pub local_init: Vec<u8>,
    /// Initial `LINKAGE` default byte image (used when running standalone in debugger/showcase).
    pub linkage_init: Vec<u8>,
    /// Ordered user & special-register field layout entries.
    pub fields: Vec<FieldSlabEntry>,
    /// Fast lookup mapping `DataItemId::as_u32() as usize` -> index into `fields`.
    pub field_index_by_id: BTreeMap<DataItemId, usize>,
    /// Declaration location of the owning `PROGRAM-ID`.
    pub program_loc: IrSourceLoc,
}

/// Complete multi-stage IR showcase compilation output for one COBOL unit.
#[derive(Debug, Clone)]
pub struct ShowcaseCompileOutput {
    /// Active COBOL dialect used during compilation.
    pub dialect: Dialect,
    /// Active optimization level (`-O0`..`-O3`, `-Os`, `-Oz`).
    pub opt_level: OptimizationLevel,
    /// Selected target assembly backend (`.wat`, `x86_64` Intel/AT&T, or `AArch64`).
    pub asm_target: ShowcaseAsmTarget,
    /// Textual `cobol.*` / `scf.*` / `arith.*` / `func.*` MLIR listing with `loc(...)` annotations.
    pub mlir_text: String,
    /// Textual target-configured opaque-pointer LLVM IR (`.ll`) listing with `!dbg` annotations.
    pub llvm_ir_text: String,
    /// Textual target assembly listing (`.wat`, `x86_64`, or `AArch64`).
    pub asm_text: String,
    /// Validated standalone Core WebAssembly binary (`.wasm`).
    pub executable_wasm_bytes: Vec<u8>,
    /// RFC 4648 Base64 encoding of `executable_wasm_bytes` (`executableWasmBase64`).
    pub executable_wasm_base64: String,
    /// Structural validation & section telemetry summary of `executable_wasm_bytes`.
    pub wasm_summary: ValidatedWasmArtifactSummary,
    /// Sorted 1-based `sourceLine -> (mlirRange, llvmRange, asmRange)` provenance table.
    pub line_correlations: Vec<LineCorrelation>,
    /// Structured frontend warning/note diagnostics with 1-based span coordinates.
    pub diagnostics: Vec<StructuredDiagnostic>,
}

/// Fast-path integer width selected by the `-O1`..`-O3` `FastDecimal` promotion pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FastArithWidth {
    /// Unpromoted 38/76-digit runtime decimal call (`-O0` or `> 37` digits).
    RuntimeDecimal,
    /// Promoted 64-bit hardware integer SSA (`<= 18` digits).
    I64,
    /// Promoted 128-bit integer SSA (`19..=37` digits).
    I128,
}

/// Split-64 magic-multiply reciprocal annotation for `10^k` scaled division (`-O2`..`-O3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Split64DivInfo {
    /// Decimal power-of-ten exponent `k` (`1..=18`).
    pow10_exp: u8,
    /// 64-bit reciprocal multiplier.
    magic_mul: u64,
    /// Post-multiply right-shift count.
    post_shift: u8,
}

/// Lowered target reference on an arithmetic operation.
#[derive(Debug, Clone)]
struct IrArithTarget {
    /// Target field [`DataItemId`].
    item_id: DataItemId,
    /// Canonical target field name.
    name: String,
    /// Byte offset inside the target's slab.
    offset: usize,
    /// Declared decimal digit capacity (`0` when non-decimal).
    digits: u8,
    /// Declared decimal scale factor (`0` when unscaled).
    scale: i16,
    /// Rounding mode (`TRUNCATE`, `NEAREST-AWAY-FROM-ZERO`, etc.).
    rounding: HirRounding,
}

/// String manipulation verb discriminator in [`IrOp::StringManip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IrStringVerbKind {
    /// `STRING ... INTO ...`.
    StringConcat,
    /// `UNSTRING ... INTO ...`.
    UnstringSplit,
    /// `INSPECT ... TALLYING / REPLACING / CONVERTING`.
    InspectScan,
}

/// Payload of an [`IrOp::Arith`] operation (`COMPUTE` / `ADD` / `SUBTRACT` / `MULTIPLY` / `DIVIDE`).
#[derive(Debug, Clone)]
struct IrArithOp {
    /// Arithmetic verb/operator summary (`"add"`, `"sub"`, `"mul"`, `"div"`, `"div_rem"`, `"compute"`).
    op_kind: &'static str,
    /// Receiving target descriptors.
    targets: Vec<IrArithTarget>,
    /// Formatted arithmetic expression text.
    expr_label: String,
    /// Maximum decimal digits across targets and operands (`1..=38`).
    max_digits: u8,
    /// Positive power-of-ten divisor or scale shift (`> 0` on `DIVIDE` / fractional rescaling).
    pow10_divisor: Option<u8>,
    /// Promoted `FastDecimal` integer width (`RuntimeDecimal`, `I64`, `I128`).
    fast_width: FastArithWidth,
    /// Split-64 `10^k` magic-multiply reciprocal (`-O2`+).
    split64: Option<Split64DivInfo>,
    /// Lowered `ON SIZE ERROR` handler operations.
    on_size_error: Vec<IrOp>,
    /// Lowered `NOT ON SIZE ERROR` handler operations.
    not_on_size_error: Vec<IrOp>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Payload of an [`IrOp::Move`] operation.
#[derive(Debug, Clone)]
struct IrMoveOp {
    /// Formatted destination symbol/place text.
    dst_label: String,
    /// Destination byte offset in slab.
    dst_offset: usize,
    /// Destination byte width.
    dst_len: usize,
    /// Source expression summary.
    src_label: String,
    /// Compile-time constant source value (when literal/figurative into simple destination).
    const_src: Option<ConstInitBytes>,
    /// Pre-encoded bytes populated by the `-O1`..`-O3` constant `MOVE` folding pass.
    folded_bytes: Option<Vec<u8>>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Payload of an [`IrOp::StringManip`] (`STRING`, `UNSTRING`, `INSPECT`) operation.
#[derive(Debug, Clone)]
struct IrStringManipOp {
    /// Specific string verb.
    verb: IrStringVerbKind,
    /// Target place summary.
    target_label: String,
    /// Clause summary string.
    detail: String,
    /// `ON OVERFLOW` handler operations.
    on_overflow: Vec<IrOp>,
    /// `NOT ON OVERFLOW` handler operations.
    not_on_overflow: Vec<IrOp>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Payload of an [`IrOp::JsonGenerate`] operation.
#[derive(Debug, Clone)]
struct IrJsonGenerateOp {
    /// Destination buffer field label.
    dst_label: String,
    /// Source record/group field label.
    src_label: String,
    /// Destination byte offset.
    dst_offset: usize,
    /// Source byte offset.
    src_offset: usize,
    /// `ON EXCEPTION` handler operations.
    on_exception: Vec<IrOp>,
    /// `NOT ON EXCEPTION` handler operations.
    not_on_exception: Vec<IrOp>,
    /// Source span coordinates.
    loc: IrSourceLoc,
}

/// Pure-Rust lowered operation node powering MLIR, LLVM IR, `.wat`/`.wasm`, `x86_64`, and `AArch64` emission.
#[derive(Debug, Clone)]
enum IrOp {
    /// `MOVE src TO dst`, optionally constant-folded to pre-encoded storage bytes at `-O1`+.
    Move(IrMoveOp),
    /// `COMPUTE` / `ADD` / `SUBTRACT` / `MULTIPLY` / `DIVIDE` (`ROUNDED` & `ON SIZE ERROR`).
    Arith(IrArithOp),
    /// `IF` / desugared `EVALUATE` / `SEARCH` conditional branch.
    If {
        /// Formatted condition predicate text.
        cond_label: String,
        /// Whether condition was promoted to integer SSA `arith.cmpi`.
        fast_cmp: bool,
        /// `THEN` branch operations.
        then_ops: Vec<Self>,
        /// `ELSE` branch operations.
        else_ops: Vec<Self>,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// `PERFORM UNTIL` / `PERFORM VARYING` / `SEARCH` / `SEARCH ALL` structured loop.
    Loop {
        /// `true` for `WITH TEST BEFORE`, `false` for `WITH TEST AFTER`.
        test_before: bool,
        /// Formatted termination condition text.
        until_label: String,
        /// Loop body operations.
        body_ops: Vec<Self>,
        /// Cycle latch / increment operations.
        step_ops: Vec<Self>,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// Out-of-line `PERFORM start_proc [THRU end_proc]`.
    Perform {
        /// Start `ProcedureId`.
        start_id: ProcedureId,
        /// Inclusive end `ProcedureId`.
        end_id: ProcedureId,
        /// Start paragraph canonical name.
        start_name: String,
        /// End paragraph canonical name.
        end_name: String,
        /// Promoted private function symbol (`Some("__perform_...")` at `-O2`+ when non-overlapping).
        promoted_fn: Option<String>,
        /// Whether this promoted `PERFORM` sits in tail position (`return_call` / `jmp` / `b`).
        is_tail_call: bool,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// `STRING`, `UNSTRING`, or `INSPECT` operation.
    StringManip(IrStringManipOp),
    /// `DISPLAY` output emission.
    Display {
        /// Ordered `(optional_simple_item_id, formatted_expr, literal_text)` operands.
        operands: Vec<(Option<DataItemId>, String, Option<String>)>,
        /// Folded combined display text when all operands are compile-time constants (`-O1`+).
        folded_text: Option<String>,
        /// Runtime output device selector (`0` = stdout, `1` = stderr).
        device_code: i32,
        /// Whether a trailing LF (`\n`) is appended.
        newline: bool,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// `JSON GENERATE dst FROM src`.
    JsonGenerate(IrJsonGenerateOp),
    /// `STOP RUN`, `GOBACK`, or `EXIT PROGRAM`.
    Return {
        /// Termination flavor.
        mode: HirReturnMode,
        /// Optional return-code expression text.
        code_label: Option<String>,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
    /// General runtime-dispatched COBOL operation (`INITIALIZE`, `CALL`, `ACCEPT`, `GOTO`, file I/O, etc.).
    RuntimeDispatch {
        /// Canonical `cobol.*` MLIR op name.
        mlir_op: &'static str,
        /// Runtime C-ABI helper name (`__coblang_rt_*`).
        rt_symbol: &'static str,
        /// Human-readable attribute summary.
        detail: String,
        /// Source span coordinates.
        loc: IrSourceLoc,
    },
}

/// Pre-encoded constant source representation for constant `MOVE` folding.
#[derive(Debug, Clone)]
struct ConstInitBytes {
    /// Destination field [`DataItemId`].
    dst_item: DataItemId,
    /// Pre-encoded destination field bytes for this constant `MOVE`.
    encoded_dst: Vec<u8>,
    /// Human-readable display rendering of the stored destination field.
    display_text: String,
}

/// Lowered paragraph / procedure block inside [`ShowcaseIrProgram`].
#[derive(Debug, Clone)]
struct IrProcedureBlock {
    /// HIR `ProcedureId`.
    id: ProcedureId,
    /// Canonical COBOL paragraph/section name.
    cobol_name: String,
    /// Sanitized symbol suffix (`[a-z0-9_]+`).
    sym_name: String,
    /// Whether this paragraph was promoted to a standalone private function (`@__perform_<sym_name>`).
    promoted_fn: Option<String>,
    /// Lowered operations inside this paragraph.
    ops: Vec<IrOp>,
    /// Paragraph header source location.
    loc: IrSourceLoc,
}

/// Complete pure-Rust showcase IR representation of one [`HirProgram`].
#[derive(Debug, Clone)]
struct ShowcaseIrProgram {
    /// Canonical `PROGRAM-ID` name.
    program_name: String,
    /// Sanitized lowercase symbol stem.
    symbol_stem: String,
    /// Top-level entry statements preceding the first paragraph.
    entry_ops: Vec<IrOp>,
    /// Ordered paragraph/section blocks.
    procedures: Vec<IrProcedureBlock>,
    /// Set of `ProcedureId`s targeted by `ALTER` (ineligible for function promotion).
    altered_procs: BTreeSet<ProcedureId>,
    /// Program header source location.
    loc: IrSourceLoc,
}

/// Line-counting text buffer recording exact 1-based `source_line -> IrLineRange` provenance.
struct TrackedTextBuilder {
    /// Accumulated text buffer.
    buf: String,
    /// Current 1-based line cursor (`1` before any newline is written).
    current_line: u32,
    /// Recorded `source_line -> IrLineRange` spans.
    ranges: BTreeMap<LineNumber, IrLineRange>,
}

/// Shared immutable context during HIR-to-[`ShowcaseIrProgram`] lowering.
struct LowerCtx<'a> {
    ///Owning [`HirProgram`].
    prog: &'a HirProgram,
    /// Precomputed Data Division slab layout.
    slabs: &'a ProgramSlabPlan,
    /// [`SourceMap`] resolving spans.
    source_map: &'a SourceMap,
    /// [`SymbolInterner`] resolving symbols.
    interner: &'a SymbolInterner,
    /// Map of `ProcedureId` -> canonical paragraph name.
    proc_names: BTreeMap<ProcedureId, String>,
}

/// Linear-memory base offset for initialized `WORKING-STORAGE` data segments.
const WASM_WS_BASE_OFFSET: u32 = 256;

/// Mapping of root `01`/`77` [`DataItemId`] to `(SlabSectionKind, base_byte_offset)`.
type RootSlabMap = BTreeMap<DataItemId, (SlabSectionKind, usize)>;
