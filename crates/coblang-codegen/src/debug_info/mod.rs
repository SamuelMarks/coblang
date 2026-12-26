//! Audited LLVM 20 & LLVM 23 `LLVMDIBuilder` DWARF debug info synthesis (`Milestone M21`).
//!
//! Emits standard DWARF v4 debug metadata when `-g` is passed:
//! - `DICompileUnit` (`DW_LANG_Cobol85`) + `DIFile` + module flags (`Dwarf Version`, `Debug Info Version`);
//! - `DISubprogram` + instruction `DILocation` records for COBOL programs, UDFs, OO methods, and paragraphs;
//! - `DILocalVariable` (`RETURN-CODE` special register, `LOCAL-STORAGE`, and `LINKAGE` items);
//! - `DIGlobalVariableExpression` (with `DW_OP_plus_uconst` byte offsets for `WORKING-STORAGE` and `FILE` items).

/// Submodule `di_emitter` of `debug_info`.
mod di_emitter;
/// Submodule `type_trees` of `debug_info`.
mod type_trees;

use coblang_common::{DataItemId, DebugInfoFormat, ProgramUnitId};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::HirProgram;
use coblang_mlir_ffi::llvm_c::prelude::{
    LLVMContextRef, LLVMDIBuilderRef, LLVMMetadataRef, LLVMModuleRef,
};
use std::collections::BTreeMap;

pub use self::di_emitter::{classify_hir_dwarf_type, new_synthetic_dwarf_test_module};
pub use self::type_trees::{
    build_dwarf_compile_unit_spec, emit_debug_info_for_format, emit_dwarf_debug_info,
    normalize_debug_path_for_format,
};

/// DWARF `DW_ATE_address` base type encoding (`0x01`).
const DW_ATE_ADDRESS: u32 = 0x01;

/// DWARF `DW_ATE_float` base type encoding (`0x04`).
const DW_ATE_FLOAT: u32 = 0x04;

/// DWARF `DW_ATE_signed` base type encoding (`0x05`).
const DW_ATE_SIGNED: u32 = 0x05;

/// DWARF `DW_ATE_unsigned` base type encoding (`0x07`).
const DW_ATE_UNSIGNED: u32 = 0x07;

/// DWARF `DW_ATE_unsigned_char` base type encoding (`0x08`).
const DW_ATE_UNSIGNED_CHAR: u32 = 0x08;

/// DWARF `DW_ATE_decimal_float` IEEE 754-2008 decimal floating-point encoding (`0x0F`).
const DW_ATE_DECIMAL_FLOAT: u32 = 0x0F;

/// DWARF expression opcode `DW_OP_deref` (`0x06`).
const DW_OP_DEREF: u64 = 0x06;

/// DWARF expression opcode `DW_OP_plus_uconst` (`0x23`).
const DW_OP_PLUS_UCONST: u64 = 0x23;

/// Strongly-typed DWARF base/composite type classification for COBOL data items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DwarfDataTypeKind {
    /// Fixed-length alphanumeric or edited character buffer (`[N x u8]`).
    Alphanumeric,
    /// Exact decimal (`ZonedDecimal` / `PackedDecimal`) byte representation.
    Decimal,
    /// Signed binary integer (`1`, `2`, `4`, `8`, or `16` bytes).
    SignedInteger,
    /// Unsigned binary integer (`1`, `2`, `4`, `8`, or `16` bytes).
    UnsignedInteger,
    /// IEEE-754 / decimal floating-point item (`4`, `8`, or `16` bytes).
    Float,
    /// 64-bit `USAGE POINTER` / `PROGRAM-POINTER` / `OBJECT REFERENCE`.
    Pointer,
    /// Structured `01`..`49` group byte record (`[N x u8]`).
    Group,
}

/// Exact COBOL decimal storage flavor encoded in [`DebugTypeTree::ScaledDecimal`] (`Phase G3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DwarfDecimalEncoding {
    /// Standard `PACKED-DECIMAL` / `COMP-3` (`__cobol_comp3_<s|u><d>v<s>`).
    Comp3,
    /// Unsigned packed BCD `COMP-6` (`__cobol_comp6_u<d>v<s>`).
    Comp6,
    /// Trailing embedded overpunch zoned decimal (`__cobol_zoned_trail_<s|u><d>v<s>`).
    ZonedTrailing,
    /// Leading embedded overpunch zoned decimal (`__cobol_zoned_lead_<s|u><d>v<s>`).
    ZonedLeading,
    /// Trailing separate-sign zoned decimal (`__cobol_zoned_sep_trail_s<d>v<s>`).
    ZonedSeparateTrailing,
    /// Leading separate-sign zoned decimal (`__cobol_zoned_sep_lead_s<d>v<s>`).
    ZonedSeparateLeading,
    /// Numeric-edited display buffer (`__cobol_pic_edited_<bytes>`).
    PicEdited,
}

/// Level-88 condition-name value/range attachment on a [`DebugTypeTree`] node (`Phase G3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugLevel88Spec {
    /// Hyphenated COBOL condition-name (e.g. `"ACCT-ACTIVE"`).
    pub name: String,
    /// Compact literal or range summary string (e.g. `"A"` or `"10..99"`).
    pub summary: String,
}

/// Struct or union member descriptor inside [`DebugTypeTree::GroupStruct`] or [`DebugTypeTree::RedefinesUnion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugMemberSpec {
    /// Hyphenated COBOL field name (e.g. `"CUST-ID"` or `"ACCT-BALANCE"`).
    pub name: String,
    /// 1-based source declaration line.
    pub line: u32,
    /// Bit offset from parent struct start (`0` inside unions).
    pub bit_offset: u64,
    /// Bit width of this member (`>= 8`).
    pub bit_size: u64,
    /// Recursive member [`DebugTypeTree`].
    pub member_type: DebugTypeTree,
}

/// Hierarchical COBOL DWARF v4/v5 & `CodeView` type tree (`Phase G3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugTypeTree {
    /// Scalar base or character buffer type with optional `__cobol_*` typedef and Level-88 metadata.
    Primitive {
        /// Base DWARF scalar class.
        kind: DwarfDataTypeKind,
        /// Storage byte size (`>= 1`).
        byte_size: u64,
        /// Optional typedef wrapper name (`__cobol_alpha_*`, `__cobol_utf8_*`, `__cobol_national_*`, `__cobol_float_dec_*`).
        typedef_tag: Option<String>,
        /// `true` for IEEE 754-2008 `FLOAT-DECIMAL-16`/`34` (`DW_ATE_decimal_float` on DWARF).
        is_decimal_float: bool,
        /// Attached Level-88 condition-names.
        conditions_88: Vec<DebugLevel88Spec>,
    },
    /// Exact scaled decimal (`COMP-3`, `COMP-6`, `Zoned`, `NumericEdited`) typedef wrapper.
    ScaledDecimal {
        /// Decimal encoding flavor.
        encoding: DwarfDecimalEncoding,
        /// Declared decimal digit count (`1..=38`).
        digits: u8,
        /// Operational signedness.
        signed: bool,
        /// Power-of-ten scale factor (`-38..=38`).
        scale: i16,
        /// Backing storage byte width (`>= 1`).
        byte_size: u64,
        /// Attached Level-88 condition-names.
        conditions_88: Vec<DebugLevel88Spec>,
    },
    /// 1-based COBOL `OCCURS` array (`lower_bound = 1`, `count = max_occurs`, optional ODO upper-bound reference).
    OccursArray {
        /// Single-occurrence element type.
        element: Box<Self>,
        /// Maximum static occurrence count (`>= 1`).
        max_occurs: u64,
        /// Single-element byte stride (`>= 1`).
        element_byte_size: u64,
        /// Optional `OCCURS DEPENDING ON` object variable name.
        depending_on_name: Option<String>,
    },
    /// Hierarchical `01`..`49` `DW_TAG_structure_type` group record with exact bit-offset members.
    GroupStruct {
        /// Hyphenated COBOL group identifier (e.g. `"CUST-RECORD"`).
        name: String,
        /// 1-based source declaration line.
        line: u32,
        /// Total group byte size (`>= 1`).
        byte_size: u64,
        /// Subordinate member fields.
        members: Vec<DebugMemberSpec>,
        /// Attached Level-88 condition-names.
        conditions_88: Vec<DebugLevel88Spec>,
    },
    /// Overlapping `REDEFINES` or `66 RENAMES` `DW_TAG_union_type` displaying all active views simultaneously.
    RedefinesUnion {
        /// Union tag name (e.g. `"__cobol_redefines_CUST-RAW"`).
        name: String,
        /// 1-based source declaration line.
        line: u32,
        /// Maximum byte span across union variants (`>= 1`).
        byte_size: u64,
        /// Overlapping alternative member views (`bit_offset = 0`).
        variants: Vec<DebugMemberSpec>,
    },
}

/// Specification for a `DIGlobalVariableExpression` attached to a Working/File-Storage buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DwarfGlobalVarSpec {
    /// Source COBOL identifier (e.g. `"WS-TOTAL"`).
    pub name: String,
    /// Backing LLVM global symbol name (e.g. `"__cobol_ws_MAIN_0"`).
    pub global_symbol: String,
    /// 1-based declaration line number.
    pub line: u32,
    /// Byte offset from the start of `global_symbol` (`0` for root `01`/`77` items).
    pub byte_offset: u64,
    /// Storage byte width (`>= 1`).
    pub byte_size: u64,
    /// DWARF representation flavor.
    pub type_kind: DwarfDataTypeKind,
    /// Optional hierarchical [`DebugTypeTree`] (`GroupStruct`, `RedefinesUnion`, `OccursArray`, `ScaledDecimal`).
    pub type_tree: Option<DebugTypeTree>,
}

/// Specification for a `DILocalVariable` scoped to a [`DwarfSubprogramSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DwarfLocalVarSpec {
    /// Source COBOL identifier (e.g. `"LS-COUNT"` or `"RETURN-CODE"`).
    pub name: String,
    /// Backing LLVM symbol holding the variable or indirect pointer slot.
    pub storage_symbol: String,
    /// 1-based declaration line number.
    pub line: u32,
    /// Byte offset inside `storage_symbol`.
    pub byte_offset: u64,
    /// Storage byte width (`>= 1`).
    pub byte_size: u64,
    /// DWARF representation flavor.
    pub type_kind: DwarfDataTypeKind,
    /// Optional hierarchical [`DebugTypeTree`] (`GroupStruct`, `RedefinesUnion`, `OccursArray`, `ScaledDecimal`).
    pub type_tree: Option<DebugTypeTree>,
}

/// Specification for a `DISubprogram` attached to a defined LLVM function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DwarfSubprogramSpec {
    /// Human-readable COBOL program or `PROGRAM.PARAGRAPH` display name.
    pub name: String,
    /// Exact LLVM IR function symbol name (e.g. `"MAIN"` or `"__cobol_proc_MAIN_0"`).
    pub linkage_name: String,
    /// 1-based source line number.
    pub line: u32,
    /// `true` for file-internal paragraph helpers (`__cobol_proc_*`).
    pub is_local_to_unit: bool,
    /// Scoped `DILocalVariable` records (`RETURN-CODE`, `LOCAL-STORAGE`, `LINKAGE`).
    pub local_variables: Vec<DwarfLocalVarSpec>,
}

/// Complete `DICompileUnit` DWARF specification for a translated COBOL compilation group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DwarfCompileUnitSpec {
    /// Source file basename (e.g. `"prog.cob"`).
    pub source_filename: String,
    /// Source parent directory path (e.g. `"/workspace"`).
    pub source_directory: String,
    /// Compiler producer banner (`"coblang 0.0.2 [MLIR/LLVM 20]"`).
    pub producer: String,
    /// `true` when compiled with `-O1`, `-O2`, `-O3`, or `-Os`.
    pub is_optimized: bool,
    /// `DISubprogram` entries for programs, functions, methods, and paragraphs.
    pub subprograms: Vec<DwarfSubprogramSpec>,
    /// `DIGlobalVariableExpression` entries for Working-Storage and File-Section items.
    pub global_variables: Vec<DwarfGlobalVarSpec>,
}

/// Configuration selecting DWARF v4 vs Microsoft `CodeView`/PDB debug metadata emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugInfoEmissionConfig {
    /// Requested [`DebugInfoFormat`] (`None`, `DwarfV4`, or `CodeViewPdb`).
    pub format: DebugInfoFormat,
    /// Active target triple string used for diagnostics and default format selection.
    pub target_triple: String,
}

/// RAII wrapper ensuring `LLVMDisposeDIBuilder` always executes even on early return.
struct OwnedDiBuilder {
    /// Non-null `LLVMDIBuilderRef` tied to an `LLVMModuleRef`.
    raw: LLVMDIBuilderRef,
}

/// Shared LLVM `DIBuilder` handles passed across global, subprogram, and local variable emitters.
#[derive(Clone, Copy)]
struct DiEmitEnv {
    /// Owning `LLVMContextRef`.
    ctx: LLVMContextRef,
    /// Active `LLVMDIBuilderRef`.
    dib: LLVMDIBuilderRef,
    /// Target `LLVMModuleRef`.
    raw_mod: LLVMModuleRef,
    /// Enclosing `DICompileUnit` metadata handle.
    cu_md: LLVMMetadataRef,
    /// Primary `DIFile` metadata handle.
    di_file: LLVMMetadataRef,
    /// Context `"dbg"` metadata kind ID.
    dbg_kind_id: u32,
    /// Active [`DebugInfoFormat`].
    format: DebugInfoFormat,
}

/// Shared module-level lookup context for emitting DWARF specifications across flattened program units.
#[derive(Debug, Clone, Copy)]
struct ModuleDebugSpecCtx<'a> {
    /// Module-wide `(canon_sym, raw_alias)` map.
    prog_syms: &'a BTreeMap<ProgramUnitId, (String, String)>,
    /// [`SourceMap`] for line resolution.
    source_map: &'a SourceMap,
    /// [`SymbolInterner`] for identifier resolution.
    interner: &'a SymbolInterner,
}

/// Pre-indexed per-program lookup tables for constructing hierarchical [`DebugTypeTree`]s.
struct ProgramDebugTreeCtx<'a> {
    /// Owning [`HirProgram`].
    prog: &'a HirProgram,
    /// Solved storage layout plan.
    storage_plan: &'a coblang_mlir::storage_init::ProgramStoragePlan,
    /// Source map for line lookups.
    source_map: &'a SourceMap,
    /// Symbol interner for original hyphenated COBOL identifiers.
    interner: &'a SymbolInterner,
    /// Level-88 conditions indexed by `parent_item` [`DataItemId`].
    conditions_by_parent: BTreeMap<DataItemId, Vec<DebugLevel88Spec>>,
    /// Direct `REDEFINES` sibling IDs indexed by anchor [`DataItemId`].
    redefines_by_anchor: BTreeMap<DataItemId, Vec<DataItemId>>,
    /// Level-66 `RENAMES` item IDs declared in `prog`.
    renames_66: Vec<DataItemId>,
}
