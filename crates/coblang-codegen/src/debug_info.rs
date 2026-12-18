//! Audited LLVM 20 & LLVM 23 `LLVMDIBuilder` DWARF debug info synthesis (`Milestone M21`).
//!
//! Emits standard DWARF v4 debug metadata when `-g` is passed:
//! - `DICompileUnit` (`DW_LANG_Cobol85`) + `DIFile` + module flags (`Dwarf Version`, `Debug Info Version`);
//! - `DISubprogram` + instruction `DILocation` records for COBOL programs, UDFs, OO methods, and paragraphs;
//! - `DILocalVariable` (`RETURN-CODE` special register, `LOCAL-STORAGE`, and `LINKAGE` items);
//! - `DIGlobalVariableExpression` (with `DW_OP_plus_uconst` byte offsets for `WORKING-STORAGE` and `FILE` items).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::ptr;

use coblang_common::{
    CoblangError, DataItemId, DebugInfoFormat, LevelNumber, OptimizationLevel, ProgramUnitId,
    Result, SourceSpan, TargetObjectFormat,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{
    Comp6Mode, HirConstValue, HirDataItem, HirModule, HirProgram, HirStorageSection, HirType,
    NumericSignSpec, Signedness,
};
use coblang_mlir::storage_init::build_program_storage_plan_with_owners;
use coblang_mlir_ffi::active_llvm_toolchain_version;
use coblang_mlir_ffi::llvm_c::LLVMModuleFlagBehavior;
use coblang_mlir_ffi::llvm_c::analysis::{LLVMVerifierFailureAction, LLVMVerifyModule};
use coblang_mlir_ffi::llvm_c::core::{
    LLVMAddFunction, LLVMAddGlobal, LLVMAddModuleFlag, LLVMAppendBasicBlockInContext, LLVMConstInt,
    LLVMContextCreate, LLVMFunctionType, LLVMGetFirstBasicBlock, LLVMGetFirstInstruction,
    LLVMGetMDKindIDInContext, LLVMGetModuleFlag, LLVMGetNamedFunctionWithLength,
    LLVMGetNamedGlobalWithLength, LLVMGetNextBasicBlock, LLVMGetNextInstruction,
    LLVMGlobalSetMetadata, LLVMInt32TypeInContext, LLVMIsDeclaration,
    LLVMModuleCreateWithNameInContext, LLVMValueAsMetadata,
};
use coblang_mlir_ffi::llvm_c::debuginfo::{
    LLVMCreateDIBuilder, LLVMDIBuilderCreateArrayType, LLVMDIBuilderCreateAutoVariable,
    LLVMDIBuilderCreateBasicType, LLVMDIBuilderCreateCompileUnit, LLVMDIBuilderCreateDebugLocation,
    LLVMDIBuilderCreateExpression, LLVMDIBuilderCreateFile, LLVMDIBuilderCreateFunction,
    LLVMDIBuilderCreateGlobalVariableExpression, LLVMDIBuilderCreateMemberType,
    LLVMDIBuilderCreateStructType, LLVMDIBuilderCreateSubroutineType, LLVMDIBuilderCreateTypedef,
    LLVMDIBuilderCreateUnionType, LLVMDIBuilderFinalize, LLVMDIBuilderFinalizeSubprogram,
    LLVMDIBuilderGetOrCreateSubrange, LLVMDIBuilderInsertDbgValueRecordBefore,
    LLVMDIFlagPrototyped, LLVMDIFlagZero, LLVMDWARFEmissionKind, LLVMDWARFSourceLanguage,
    LLVMDebugMetadataVersion, LLVMDisposeDIBuilder, LLVMGetModuleDebugMetadataVersion,
    LLVMGetSubprogram, LLVMInstructionGetDebugLoc, LLVMInstructionSetDebugLoc, LLVMSetSubprogram,
};
use coblang_mlir_ffi::llvm_c::prelude::{
    LLVMContextRef, LLVMDIBuilderRef, LLVMMetadataRef, LLVMModuleRef, LLVMValueRef,
};

use crate::llvm_bridge::OwnedLlvmModule;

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

impl DwarfDecimalEncoding {
    /// Formats the deterministic `__cobol_*` DWARF typedef name consumed by `coblang_gdb.py` & `coblang_lldb.py`.
    ///
    /// # Arguments
    ///
    /// * `digits` - Declared decimal digit precision (`1..=38`).
    /// * `signed` - Whether the COBOL `PICTURE` carries an operational sign (`S`).
    /// * `scale` - Power-of-ten scale factor (`-38..=38`).
    /// * `byte_size` - Backing storage byte width (`>= 1`).
    #[must_use]
    pub fn typedef_tag(self, digits: u8, signed: bool, scale: i16, byte_size: u64) -> String {
        if self == Self::PicEdited {
            return format!("__cobol_pic_edited_{}", byte_size.max(1));
        }
        let prefix = match self {
            Self::Comp3 => "comp3",
            Self::Comp6 => "comp6",
            Self::ZonedTrailing => "zoned_trail",
            Self::ZonedLeading => "zoned_lead",
            Self::ZonedSeparateTrailing => "zoned_sep_trail",
            Self::ZonedSeparateLeading | Self::PicEdited => "zoned_sep_lead",
        };
        let sign_ch = if signed && self != Self::Comp6 {
            's'
        } else {
            'u'
        };
        let (dir_ch, mag) = if scale >= 0 {
            ('v', scale)
        } else {
            ('p', scale.saturating_neg())
        };
        format!("__cobol_{prefix}_{sign_ch}{digits}{dir_ch}{mag}")
    }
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

impl DebugTypeTree {
    /// Returns the total storage byte width (`>= 1`) represented by this [`DebugTypeTree`].
    #[must_use]
    pub fn byte_size(&self) -> u64 {
        match self {
            Self::Primitive { byte_size, .. }
            | Self::ScaledDecimal { byte_size, .. }
            | Self::GroupStruct { byte_size, .. }
            | Self::RedefinesUnion { byte_size, .. } => (*byte_size).max(1),
            Self::OccursArray {
                max_occurs,
                element_byte_size,
                ..
            } => max_occurs
                .saturating_mul((*element_byte_size).max(1))
                .max(1),
        }
    }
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

impl DebugInfoEmissionConfig {
    /// Constructs a [`DebugInfoEmissionConfig`] choosing `CodeViewPdb` for COFF triples and `DwarfV4` for ELF/Mach-O.
    ///
    /// # Arguments
    ///
    /// * `target_triple` - Target triple string (e.g. `"x86_64-pc-windows-msvc"`).
    #[must_use]
    pub fn for_target_triple(target_triple: &str) -> Self {
        let obj_fmt = TargetObjectFormat::from_target_triple(target_triple);
        Self {
            format: DebugInfoFormat::default_for_object_format(obj_fmt),
            target_triple: String::from(target_triple),
        }
    }
}

/// Normalizes debug `DIFile` path separators (`'/'` -> `'\\'` under `CodeViewPdb` when slashes are present).
///
/// # Arguments
///
/// * `raw_path` - Source directory or filename string.
/// * `format` - Active [`DebugInfoFormat`].
#[must_use]
pub fn normalize_debug_path_for_format(raw_path: &str, format: DebugInfoFormat) -> String {
    if format == DebugInfoFormat::CodeViewPdb && raw_path.contains('/') {
        raw_path.replace('/', "\\")
    } else {
        String::from(raw_path)
    }
}

/// RAII wrapper ensuring `LLVMDisposeDIBuilder` always executes even on early return.
struct OwnedDiBuilder {
    /// Non-null `LLVMDIBuilderRef` tied to an `LLVMModuleRef`.
    raw: LLVMDIBuilderRef,
}

impl Drop for OwnedDiBuilder {
    /// Disposes the underlying `LLVMDIBuilderRef`.
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Audited RAII disposal of `LLVMDIBuilderRef`.")]
        // SAFETY: `self.raw` was allocated by `LLVMCreateDIBuilder` on a live `LLVMModuleRef`.
        unsafe {
            LLVMDisposeDIBuilder(self.raw);
        }
    }
}

/// Synthesizes a [`DwarfCompileUnitSpec`] from a resolved [`HirModule`] and [`SourceMap`].
///
/// # Arguments
///
/// * `hir` - Lowered [`HirModule`] for the compilation group.
/// * `source_map` - [`SourceMap`] used to resolve `SourceSpan`s to 1-based line numbers.
/// * `interner` - [`SymbolInterner`] resolving `SymbolId`s to original COBOL spellings.
/// * `source_path` - Path to the primary COBOL source file.
/// * `opt_level` - Active [`OptimizationLevel`].
#[must_use]
pub fn build_dwarf_compile_unit_spec(
    hir: &HirModule,
    source_map: &SourceMap,
    interner: &SymbolInterner,
    source_path: &Path,
    opt_level: OptimizationLevel,
) -> DwarfCompileUnitSpec {
    let source_filename = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("stdin.cob")
        .to_owned();
    let source_directory = source_path
        .parent()
        .and_then(|p| p.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(".")
        .to_owned();

    let mut subprograms = Vec::new();
    let mut global_variables = Vec::new();
    let mut used_syms = BTreeSet::new();
    let mut prog_syms: BTreeMap<ProgramUnitId, (String, String)> = BTreeMap::new();
    let mut flattened: Vec<(&HirProgram, String, String)> = Vec::new();

    for top in &hir.programs {
        let orig = interner.resolve_original(top.name).unwrap_or("PROG");
        let root_canon = mangle_program_symbol(orig, SymbolMangleStyle::CobolCanonical);
        let rc_sym = format!("__cobol_rc_{root_canon}");
        collect_unit_tree(
            top,
            &rc_sym,
            interner,
            &mut used_syms,
            &mut prog_syms,
            &mut flattened,
        );
    }
    for udf in &hir.functions {
        let ext = interner
            .resolve_original(udf.external_name)
            .unwrap_or("UDF");
        let canon = mangle_program_symbol(ext, SymbolMangleStyle::CobolCanonical);
        let rc_sym = format!("__cobol_rc_{canon}");
        let _ignored = used_syms.insert(canon.clone());
        let _ignored = prog_syms.insert(udf.body.id, (canon.clone(), String::new()));
        flattened.push((&udf.body, canon, rc_sym));
    }
    for cls in &hir.classes {
        for meth in &cls.methods {
            let orig = interner.resolve_original(meth.name).unwrap_or("METH");
            let base = mangle_program_symbol(orig, SymbolMangleStyle::CobolCanonical);
            let canon = alloc_unique_sym(&base, meth.id, &mut used_syms);
            let rc_sym = format!("__cobol_rc_{canon}");
            let _ignored = prog_syms.insert(meth.id, (canon.clone(), String::new()));
            flattened.push((meth, canon, rc_sym));
        }
    }

    let spec_ctx = ModuleDebugSpecCtx {
        prog_syms: &prog_syms,
        source_map,
        interner,
    };
    for (prog, canon_sym, rc_sym) in flattened {
        append_program_debug_specs(
            prog,
            &canon_sym,
            &rc_sym,
            &spec_ctx,
            &mut subprograms,
            &mut global_variables,
        );
    }

    DwarfCompileUnitSpec {
        source_filename,
        source_directory,
        producer: String::from(active_llvm_toolchain_version().dwarf_producer()),
        is_optimized: opt_level != OptimizationLevel::O0,
        subprograms,
        global_variables,
    }
}

/// Emits DWARF v4 debug info (`DICompileUnit`, `DISubprogram`, `DILocalVariable`,
/// `DIGlobalVariableExpression`) into `llvm_mod` and validates module integrity via `LLVMVerifyModule`.
///
/// # Arguments
///
/// * `llvm_mod` - Translated [`OwnedLlvmModule`] to instrument in place.
/// * `spec` - Complete [`DwarfCompileUnitSpec`] describing programs and data items.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::CodegenTarget`] if `LLVMVerifyModule` detects malformed debug metadata.
pub fn emit_dwarf_debug_info(
    llvm_mod: &OwnedLlvmModule,
    spec: &DwarfCompileUnitSpec,
) -> Result<()> {
    let (ctx, raw_mod) = llvm_mod.raw_parts();
    #[expect(
        unsafe_code,
        reason = "Audited LLVM 20/23 `LLVMDIBuilder` DWARF metadata emission and `LLVMVerifyModule` verification."
    )]
    // SAFETY: `ctx` and `raw_mod` are live non-null handles owned exclusively by `llvm_mod`.
    unsafe {
        populate_di_builder_metadata(ctx, raw_mod, spec, DebugInfoFormat::DwarfV4);
        if let Some(detail) = verify_llvm_module_raw(raw_mod) {
            return Err(CoblangError::CodegenTarget {
                triple: String::from("<dwarf-verify>"),
                message: detail,
            });
        }
        Ok(())
    }
}

/// Emits format-aware debug metadata (`DwarfV4` or `CodeViewPdb`, or no-op for `None`) into `llvm_mod`.
///
/// When `config.format == DebugInfoFormat::CodeViewPdb`, attaches `"CodeView" = 1` module flags so
/// `LLVMTargetMachineEmitToMemoryBuffer` lowers `DICompileUnit`, `DISubprogram`, `DILocalVariable`,
/// and `DIGlobalVariableExpression` records into `.debug$S` and `.debug$T` COFF subsections for PDB linking.
///
/// # Arguments
///
/// * `llvm_mod` - Translated [`OwnedLlvmModule`] to instrument in place.
/// * `spec` - Complete [`DwarfCompileUnitSpec`] describing programs and data items.
/// * `config` - Target [`DebugInfoEmissionConfig`].
///
/// # Errors
///
/// Returns [`CoblangError::DebugInfoEmission`] if `LLVMVerifyModule` detects malformed debug metadata.
pub fn emit_debug_info_for_format(
    llvm_mod: &OwnedLlvmModule,
    spec: &DwarfCompileUnitSpec,
    config: &DebugInfoEmissionConfig,
) -> Result<()> {
    if config.format == DebugInfoFormat::None {
        return Ok(());
    }
    let (ctx, raw_mod) = llvm_mod.raw_parts();
    #[expect(
        unsafe_code,
        reason = "Audited format-aware DWARF v4 / `CodeView` metadata synthesis and `LLVMVerifyModule` check."
    )]
    // SAFETY: `ctx` and `raw_mod` are live non-null handles owned exclusively by `llvm_mod`.
    unsafe {
        populate_di_builder_metadata(ctx, raw_mod, spec, config.format);
        if let Some(detail) = verify_llvm_module_raw(raw_mod) {
            return Err(CoblangError::DebugInfoEmission {
                format: config.format,
                target_triple: config.target_triple.clone(),
                message: detail,
            });
        }
        Ok(())
    }
}

/// Populates `DICompileUnit`, `DIGlobalVariableExpression`, `DISubprogram`, and `DILocalVariable` records.
///
/// # Arguments
///
/// * `ctx` - Owning `LLVMContextRef`.
/// * `raw_mod` - Target `LLVMModuleRef`.
/// * `spec` - [`DwarfCompileUnitSpec`] descriptor.
/// * `format` - Active [`DebugInfoFormat`] (`DwarfV4` or `CodeViewPdb`).
///
/// # Safety
///
/// `ctx` and `raw_mod` must be valid, non-null handles belonging to the same live LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilder` metadata population shared across DWARF v4 and `CodeView`/PDB."
)]
unsafe fn populate_di_builder_metadata(
    ctx: LLVMContextRef,
    raw_mod: LLVMModuleRef,
    spec: &DwarfCompileUnitSpec,
    format: DebugInfoFormat,
) {
    let norm_file = normalize_debug_path_for_format(&spec.source_filename, format);
    let norm_dir = normalize_debug_path_for_format(&spec.source_directory, format);
    // SAFETY: `ctx` and `raw_mod` are valid handles; `OwnedDiBuilder` disposes `dib` after `LLVMDIBuilderFinalize`.
    unsafe {
        match format {
            DebugInfoFormat::CodeViewPdb => ensure_codeview_module_flags(ctx, raw_mod),
            DebugInfoFormat::DwarfV5 => ensure_dwarf_module_flags(ctx, raw_mod, 5),
            DebugInfoFormat::DwarfV4 | DebugInfoFormat::None => {
                ensure_dwarf_module_flags(ctx, raw_mod, 4);
            }
        }
        let dib = OwnedDiBuilder {
            raw: LLVMCreateDIBuilder(raw_mod),
        };
        let di_file = LLVMDIBuilderCreateFile(
            dib.raw,
            norm_file.as_ptr().cast(),
            norm_file.len(),
            norm_dir.as_ptr().cast(),
            norm_dir.len(),
        );
        let cu_md = LLVMDIBuilderCreateCompileUnit(
            dib.raw,
            LLVMDWARFSourceLanguage::LLVMDWARFSourceLanguageCobol85,
            di_file,
            spec.producer.as_ptr().cast(),
            spec.producer.len(),
            i32::from(spec.is_optimized),
            ptr::null(),
            0,
            0,
            ptr::null(),
            0,
            LLVMDWARFEmissionKind::LLVMDWARFEmissionKindFull,
            0,
            0,
            0,
            ptr::null(),
            0,
            ptr::null(),
            0,
        );

        let dbg_kind_id = LLVMGetMDKindIDInContext(ctx, c"dbg".as_ptr(), 3);
        let env = DiEmitEnv {
            ctx,
            dib: dib.raw,
            raw_mod,
            cu_md,
            di_file,
            dbg_kind_id,
            format,
        };
        let mut attached_globals = BTreeSet::new();
        for gvar in &spec.global_variables {
            emit_global_variable_expr(&env, gvar, &mut attached_globals);
        }

        let sub_ty = build_cobol_subroutine_type(dib.raw, di_file);
        for sub in &spec.subprograms {
            emit_subprogram_and_locals(&env, sub_ty, spec.is_optimized, sub);
        }

        LLVMDIBuilderFinalize(dib.raw);
    }
}

/// Ensures `"CodeView"` (`1`) and `"Debug Info Version"` (`3`) module flags exist on `raw_mod` for PDB generation.
///
/// # Arguments
///
/// * `ctx` - Owning `LLVMContextRef`.
/// * `raw_mod` - Target `LLVMModuleRef`.
///
/// # Safety
///
/// `ctx` and `raw_mod` must be valid, non-null handles belonging to the same live LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMAddModuleFlag` setup for Microsoft `CodeView`/PDB metadata."
)]
unsafe fn ensure_codeview_module_flags(ctx: LLVMContextRef, raw_mod: LLVMModuleRef) {
    // SAFETY: Caller guarantees `ctx` and `raw_mod` are valid and belong to the same LLVM context.
    unsafe {
        let i32_ty = LLVMInt32TypeInContext(ctx);
        let cv_key = "CodeView";
        if LLVMGetModuleFlag(raw_mod, cv_key.as_ptr().cast(), cv_key.len()).is_null() {
            let cv_enabled = LLVMValueAsMetadata(LLVMConstInt(i32_ty, 1, 0));
            LLVMAddModuleFlag(
                raw_mod,
                LLVMModuleFlagBehavior::LLVMModuleFlagBehaviorWarning,
                cv_key.as_ptr().cast(),
                cv_key.len(),
                cv_enabled,
            );
        }
        ensure_debug_info_version_flag(ctx, raw_mod);
    }
}

/// Ensures `"Dwarf Version"` (`4` or `5`) and `"Debug Info Version"` (`3`) module flags exist on `raw_mod`.
///
/// # Arguments
///
/// * `ctx` - Owning `LLVMContextRef`.
/// * `raw_mod` - Target `LLVMModuleRef`.
/// * `dwarf_version` - DWARF specification version (`4` or `5`).
///
/// # Safety
///
/// `ctx` and `raw_mod` must be valid, non-null handles belonging to the same live LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMAddModuleFlag` setup for DWARF v4/v5 metadata."
)]
unsafe fn ensure_dwarf_module_flags(
    ctx: LLVMContextRef,
    raw_mod: LLVMModuleRef,
    dwarf_version: u64,
) {
    // SAFETY: Caller guarantees `ctx` and `raw_mod` are valid and belong to the same LLVM context.
    unsafe {
        let i32_ty = LLVMInt32TypeInContext(ctx);
        let dwarf_key = "Dwarf Version";
        if LLVMGetModuleFlag(raw_mod, dwarf_key.as_ptr().cast(), dwarf_key.len()).is_null() {
            let dwarf_ver = LLVMValueAsMetadata(LLVMConstInt(i32_ty, dwarf_version, 0));
            LLVMAddModuleFlag(
                raw_mod,
                LLVMModuleFlagBehavior::LLVMModuleFlagBehaviorWarning,
                dwarf_key.as_ptr().cast(),
                dwarf_key.len(),
                dwarf_ver,
            );
        }

        ensure_debug_info_version_flag(ctx, raw_mod);
    }
}

/// Ensures `"Debug Info Version"` (`LLVMDebugMetadataVersion()`) exists on `raw_mod`.
///
/// # Arguments
///
/// * `ctx` - Owning `LLVMContextRef`.
/// * `raw_mod` - Target `LLVMModuleRef`.
///
/// # Safety
///
/// `ctx` and `raw_mod` must be valid, non-null handles belonging to the same live LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMAddModuleFlag` setup for `Debug Info Version`."
)]
unsafe fn ensure_debug_info_version_flag(ctx: LLVMContextRef, raw_mod: LLVMModuleRef) {
    // SAFETY: Caller guarantees `ctx` and `raw_mod` are valid and belong to the same LLVM context.
    unsafe {
        if LLVMGetModuleDebugMetadataVersion(raw_mod) == 0 {
            let i32_ty = LLVMInt32TypeInContext(ctx);
            let dbg_ver = u64::from(LLVMDebugMetadataVersion());
            let dbg_md = LLVMValueAsMetadata(LLVMConstInt(i32_ty, dbg_ver, 0));
            let ver_key = "Debug Info Version";
            LLVMAddModuleFlag(
                raw_mod,
                LLVMModuleFlagBehavior::LLVMModuleFlagBehaviorWarning,
                ver_key.as_ptr().cast(),
                ver_key.len(),
                dbg_md,
            );
        }
    }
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

/// Emits a `DIGlobalVariableExpression` and binds `!dbg` on its backing `LLVMGlobalValue` (once per global).
///
/// # Arguments
///
/// * `env` - Shared [`DiEmitEnv`] builder context.
/// * `gvar` - [`DwarfGlobalVarSpec`] descriptor.
/// * `attached_globals` - Set tracking globals that already own a primary `!dbg` attachment.
///
/// # Safety
///
/// All pointers inside `env` must be valid, non-null handles owned by the same LLVM module/context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateGlobalVariableExpression` + `LLVMGlobalSetMetadata` FFI call."
)]
unsafe fn emit_global_variable_expr(
    env: &DiEmitEnv,
    gvar: &DwarfGlobalVarSpec,
    attached_globals: &mut BTreeSet<String>,
) {
    // SAFETY: All metadata and module pointers are live and owned by the caller's `OwnedLlvmModule`.
    unsafe {
        let ty_md = gvar.type_tree.as_ref().map_or_else(
            || build_dwarf_type(env.dib, gvar.type_kind, gvar.byte_size),
            |tree| build_dwarf_type_tree(env.dib, env.di_file, env.format, tree),
        );
        let mut expr_ops = [DW_OP_PLUS_UCONST, gvar.byte_offset];
        let expr_md = if gvar.byte_offset == 0 {
            LLVMDIBuilderCreateExpression(env.dib, ptr::null_mut(), 0)
        } else {
            LLVMDIBuilderCreateExpression(env.dib, expr_ops.as_mut_ptr(), expr_ops.len())
        };
        let line = gvar.line.max(1);
        let gve = LLVMDIBuilderCreateGlobalVariableExpression(
            env.dib,
            env.cu_md,
            gvar.name.as_ptr().cast(),
            gvar.name.len(),
            gvar.global_symbol.as_ptr().cast(),
            gvar.global_symbol.len(),
            env.di_file,
            line,
            ty_md,
            1,
            expr_md,
            ptr::null_mut(),
            8,
        );
        let global_val = LLVMGetNamedGlobalWithLength(
            env.raw_mod,
            gvar.global_symbol.as_ptr().cast(),
            gvar.global_symbol.len(),
        );
        if !global_val.is_null()
            && LLVMIsDeclaration(global_val) == 0
            && gvar.byte_offset == 0
            && attached_globals.insert(gvar.global_symbol.clone())
        {
            LLVMGlobalSetMetadata(global_val, env.dbg_kind_id, gve);
        }
    }
}

/// Emits a `DISubprogram`, attaches instruction `DILocation`s, and emits scoped `DILocalVariable`s.
///
/// # Arguments
///
/// * `env` - Shared [`DiEmitEnv`] builder context.
/// * `sub_ty` - Shared `DISubroutineType` (`() -> i32`).
/// * `is_optimized` - Whether optimization passes are active.
/// * `sub` - [`DwarfSubprogramSpec`] descriptor.
///
/// # Safety
///
/// All pointers inside `env` and `sub_ty` must be valid, non-null handles in the same LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `DISubprogram`, `DILocalVariable`, and `DILocation` emission."
)]
unsafe fn emit_subprogram_and_locals(
    env: &DiEmitEnv,
    sub_ty: LLVMMetadataRef,
    is_optimized: bool,
    sub: &DwarfSubprogramSpec,
) {
    // SAFETY: `env` and `sub_ty` are live non-null handles in the same LLVM context.
    unsafe {
        let fn_val = LLVMGetNamedFunctionWithLength(
            env.raw_mod,
            sub.linkage_name.as_ptr().cast(),
            sub.linkage_name.len(),
        );
        if fn_val.is_null() || LLVMIsDeclaration(fn_val) != 0 {
            return;
        }
        let line = sub.line.max(1);
        let existing_sp = LLVMGetSubprogram(fn_val);
        let sp_md = if existing_sp.is_null() {
            let created = LLVMDIBuilderCreateFunction(
                env.dib,
                env.di_file,
                sub.name.as_ptr().cast(),
                sub.name.len(),
                sub.linkage_name.as_ptr().cast(),
                sub.linkage_name.len(),
                env.di_file,
                line,
                sub_ty,
                i32::from(sub.is_local_to_unit),
                1,
                line,
                LLVMDIFlagPrototyped,
                i32::from(is_optimized),
            );
            LLVMSetSubprogram(fn_val, created);
            created
        } else {
            existing_sp
        };

        let default_loc =
            LLVMDIBuilderCreateDebugLocation(env.ctx, line, 1, sp_md, ptr::null_mut());
        annotate_function_instructions(fn_val, default_loc);

        let entry_bb = LLVMGetFirstBasicBlock(fn_val);
        let first_inst = LLVMGetFirstInstruction(entry_bb);
        for lvar in &sub.local_variables {
            emit_local_variable(env, sp_md, first_inst, lvar);
        }

        if existing_sp.is_null() {
            LLVMDIBuilderFinalizeSubprogram(env.dib, sp_md);
        }
    }
}

/// Emits a `DILocalVariable` (`AlwaysPreserve = 1`) and attaches a `#dbg_value` record before `first_inst`.
///
/// # Arguments
///
/// * `env` - Shared [`DiEmitEnv`] builder context.
/// * `sp_md` - Enclosing `DISubprogram` metadata handle.
/// * `first_inst` - First instruction in the function entry basic block (`LLVMValueRef`).
/// * `lvar` - [`DwarfLocalVarSpec`] descriptor.
///
/// # Safety
///
/// All LLVM context, builder, module, scope, and instruction handles must be valid and belong to the same module.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateAutoVariable` + `LLVMDIBuilderInsertDbgValueRecordBefore` FFI call."
)]
unsafe fn emit_local_variable(
    env: &DiEmitEnv,
    sp_md: LLVMMetadataRef,
    first_inst: LLVMValueRef,
    lvar: &DwarfLocalVarSpec,
) {
    // SAFETY: All LLVM context, builder, module, scope, and instruction handles are valid and owned by `llvm_mod`.
    unsafe {
        let ty_md = lvar.type_tree.as_ref().map_or_else(
            || build_dwarf_type(env.dib, lvar.type_kind, lvar.byte_size),
            |tree| build_dwarf_type_tree(env.dib, env.di_file, env.format, tree),
        );
        let line = lvar.line.max(1);
        let var_md = LLVMDIBuilderCreateAutoVariable(
            env.dib,
            sp_md,
            lvar.name.as_ptr().cast(),
            lvar.name.len(),
            env.di_file,
            line,
            ty_md,
            1,
            LLVMDIFlagZero,
            8,
        );
        let backing = LLVMGetNamedGlobalWithLength(
            env.raw_mod,
            lvar.storage_symbol.as_ptr().cast(),
            lvar.storage_symbol.len(),
        );
        if !backing.is_null() {
            let mut ops_off = [DW_OP_PLUS_UCONST, lvar.byte_offset, DW_OP_DEREF];
            let mut ops_zero = [DW_OP_DEREF];
            let expr_md = if lvar.byte_offset == 0 {
                LLVMDIBuilderCreateExpression(env.dib, ops_zero.as_mut_ptr(), ops_zero.len())
            } else {
                LLVMDIBuilderCreateExpression(env.dib, ops_off.as_mut_ptr(), ops_off.len())
            };
            let loc_md = LLVMDIBuilderCreateDebugLocation(env.ctx, line, 1, sp_md, ptr::null_mut());
            let _ignored = LLVMDIBuilderInsertDbgValueRecordBefore(
                env.dib, backing, var_md, expr_md, loc_md, first_inst,
            );
        }
    }
}

/// Ensures every instruction in `fn_val` carries a valid `!dbg` `DILocation` (required by LLVM's inliner verifier).
///
/// # Arguments
///
/// * `fn_val` - Defined `LLVMValueRef` function.
/// * `default_loc` - Fallback `DILocation` scoped to `fn_val`'s `DISubprogram`.
///
/// # Safety
///
/// `fn_val` must be a valid non-declaration function and `default_loc` must belong to its `DISubprogram`.
#[expect(
    unsafe_code,
    reason = "Audited basic-block / instruction traversal setting missing `DILocation`s."
)]
unsafe fn annotate_function_instructions(fn_val: LLVMValueRef, default_loc: LLVMMetadataRef) {
    // SAFETY: `fn_val` is a valid non-declaration function and `default_loc` belongs to its `DISubprogram`.
    unsafe {
        let mut bb = LLVMGetFirstBasicBlock(fn_val);
        while !bb.is_null() {
            let mut inst = LLVMGetFirstInstruction(bb);
            while !inst.is_null() {
                if LLVMInstructionGetDebugLoc(inst).is_null() {
                    LLVMInstructionSetDebugLoc(inst, default_loc);
                }
                inst = LLVMGetNextInstruction(inst);
            }
            bb = LLVMGetNextBasicBlock(bb);
        }
    }
}

/// Builds the shared `() -> i32` `DISubroutineType` for COBOL program and paragraph entrypoints.
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `di_file` - `DIFile` metadata handle.
///
/// # Safety
///
/// `dib` and `di_file` must be valid, non-null metadata builder handles in the same LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateSubroutineType` construction."
)]
unsafe fn build_cobol_subroutine_type(
    dib: LLVMDIBuilderRef,
    di_file: LLVMMetadataRef,
) -> LLVMMetadataRef {
    // SAFETY: `dib` and `di_file` are valid non-null metadata builder handles.
    unsafe {
        let ret_name = "RETURN-STATUS";
        let i32_di = LLVMDIBuilderCreateBasicType(
            dib,
            ret_name.as_ptr().cast(),
            ret_name.len(),
            32,
            DW_ATE_SIGNED,
            LLVMDIFlagZero,
        );
        let mut param_tys = [i32_di];
        LLVMDIBuilderCreateSubroutineType(
            dib,
            di_file,
            param_tys.as_mut_ptr(),
            1,
            LLVMDIFlagPrototyped,
        )
    }
}

/// Recursively lowers a [`DebugTypeTree`] into LLVM `DIType` metadata (`DW_TAG_structure_type`,
/// `DW_TAG_union_type`, `DW_TAG_array_type`, `DW_TAG_typedef`, and `DIBasicType`).
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `di_file` - Declaring `DIFile` metadata handle.
/// * `format` - Active [`DebugInfoFormat`].
/// * `tree` - Hierarchical [`DebugTypeTree`] node.
///
/// # Safety
///
/// `dib` and `di_file` must be valid, non-null handles owned by the same LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited recursive `LLVMDIBuilderCreateStructType`/`UnionType`/`MemberType`/`Typedef` construction."
)]
unsafe fn build_dwarf_type_tree(
    dib: LLVMDIBuilderRef,
    di_file: LLVMMetadataRef,
    format: DebugInfoFormat,
    tree: &DebugTypeTree,
) -> LLVMMetadataRef {
    // SAFETY: `dib` and `di_file` are live non-null metadata handles in the same LLVM context.
    unsafe {
        match tree {
            DebugTypeTree::Primitive {
                kind,
                byte_size,
                typedef_tag,
                is_decimal_float,
                conditions_88,
            } => build_primitive_tree_type(
                dib,
                di_file,
                format,
                (*kind, *byte_size, *is_decimal_float),
                typedef_tag.as_deref(),
                conditions_88,
            ),
            DebugTypeTree::ScaledDecimal {
                encoding,
                digits,
                signed,
                scale,
                byte_size,
                conditions_88,
            } => {
                let raw_arr = build_dwarf_type(dib, DwarfDataTypeKind::Decimal, *byte_size);
                let inner = wrap_level_88_typedef(dib, di_file, raw_arr, conditions_88);
                let tag = encoding.typedef_tag(*digits, *signed, *scale, *byte_size);
                LLVMDIBuilderCreateTypedef(
                    dib,
                    inner,
                    tag.as_ptr().cast(),
                    tag.len(),
                    di_file,
                    1,
                    di_file,
                    8,
                )
            }
            DebugTypeTree::OccursArray {
                element,
                max_occurs,
                element_byte_size,
                depending_on_name,
            } => build_occurs_array_tree_type(
                dib,
                di_file,
                format,
                element,
                (*max_occurs, *element_byte_size),
                depending_on_name.as_deref(),
            ),
            DebugTypeTree::GroupStruct {
                name,
                line,
                byte_size,
                members,
                conditions_88,
            } => build_group_struct_di_type(
                dib,
                di_file,
                format,
                (name, *line, *byte_size),
                members,
                conditions_88,
            ),
            DebugTypeTree::RedefinesUnion {
                name,
                line,
                byte_size,
                variants,
            } => build_redefines_union_di_type(
                dib,
                di_file,
                format,
                (name, *line, *byte_size),
                variants,
            ),
        }
    }
}

/// Emits a primitive scalar/buffer `DIType` with optional Level-88 and `__cobol_*` typedef wrappers.
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `di_file` - Declaring `DIFile`.
/// * `format` - Active [`DebugInfoFormat`].
/// * `scalar` - `(kind, byte_size, is_decimal_float)` tuple.
/// * `typedef_tag` - Optional outer typedef tag name.
/// * `conditions_88` - Attached Level-88 specs.
///
/// # Safety
///
/// `dib` and `di_file` must be valid, non-null handles.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateBasicType`/`CreateTypedef` calls."
)]
unsafe fn build_primitive_tree_type(
    dib: LLVMDIBuilderRef,
    di_file: LLVMMetadataRef,
    format: DebugInfoFormat,
    scalar: (DwarfDataTypeKind, u64, bool),
    typedef_tag: Option<&str>,
    conditions_88: &[DebugLevel88Spec],
) -> LLVMMetadataRef {
    let (kind, byte_size, is_decimal_float) = scalar;
    // SAFETY: `dib` and `di_file` are valid handles.
    unsafe {
        let mut md = if is_decimal_float {
            let bits = byte_size.max(1).saturating_mul(8);
            let enc = if format == DebugInfoFormat::CodeViewPdb {
                DW_ATE_FLOAT
            } else {
                DW_ATE_DECIMAL_FLOAT
            };
            let df_name = "COBOL-DECIMAL-FLOAT";
            LLVMDIBuilderCreateBasicType(
                dib,
                df_name.as_ptr().cast(),
                df_name.len(),
                bits,
                enc,
                LLVMDIFlagZero,
            )
        } else {
            build_dwarf_type(dib, kind, byte_size)
        };
        md = wrap_level_88_typedef(dib, di_file, md, conditions_88);
        if let Some(tag) = typedef_tag {
            md = LLVMDIBuilderCreateTypedef(
                dib,
                md,
                tag.as_ptr().cast(),
                tag.len(),
                di_file,
                1,
                di_file,
                8,
            );
        }
        md
    }
}

/// Emits a 1-based COBOL `OCCURS` `DICompositeType` array (`lower_bound = 1`) with optional ODO typedef.
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `di_file` - Declaring `DIFile`.
/// * `format` - Active [`DebugInfoFormat`].
/// * `element` - Single-occurrence [`DebugTypeTree`].
/// * `bounds` - `(max_occurs, element_byte_size)` pair.
/// * `depending_on_name` - Optional `OCCURS DEPENDING ON` variable name.
///
/// # Safety
///
/// `dib` and `di_file` must be valid, non-null handles.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateArrayType`/`CreateTypedef` calls."
)]
unsafe fn build_occurs_array_tree_type(
    dib: LLVMDIBuilderRef,
    di_file: LLVMMetadataRef,
    format: DebugInfoFormat,
    element: &DebugTypeTree,
    bounds: (u64, u64),
    depending_on_name: Option<&str>,
) -> LLVMMetadataRef {
    let (max_occurs, element_byte_size) = bounds;
    // SAFETY: `dib` and `di_file` are valid handles.
    unsafe {
        let elem_md = build_dwarf_type_tree(dib, di_file, format, element);
        let cnt = i64::try_from(max_occurs.max(1)).unwrap_or(i64::MAX);
        let total_bits = max_occurs
            .max(1)
            .saturating_mul(element_byte_size.max(1))
            .saturating_mul(8);
        let subrange = LLVMDIBuilderGetOrCreateSubrange(dib, 1, cnt);
        let mut subs = [subrange];
        let arr_md =
            LLVMDIBuilderCreateArrayType(dib, total_bits, 8, elem_md, subs.as_mut_ptr(), 1);
        depending_on_name.map_or(arr_md, |odo_var| {
            let odo_tag = format!("__cobol_odo_{odo_var}");
            LLVMDIBuilderCreateTypedef(
                dib,
                arr_md,
                odo_tag.as_ptr().cast(),
                odo_tag.len(),
                di_file,
                1,
                di_file,
                8,
            )
        })
    }
}

/// Emits a `DW_TAG_structure_type` (`LLVMDIBuilderCreateStructType`) for a `01`..`49` COBOL group.
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `di_file` - Declaring `DIFile`.
/// * `format` - Active [`DebugInfoFormat`].
/// * `head` - `(name, line, byte_size)` group header.
/// * `members` - Subordinate [`DebugMemberSpec`] slice.
/// * `conditions_88` - Attached Level-88 specs.
///
/// # Safety
///
/// `dib` and `di_file` must be valid, non-null handles.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateStructType`/`CreateMemberType` calls."
)]
unsafe fn build_group_struct_di_type(
    dib: LLVMDIBuilderRef,
    di_file: LLVMMetadataRef,
    format: DebugInfoFormat,
    head: (&str, u32, u64),
    members: &[DebugMemberSpec],
    conditions_88: &[DebugLevel88Spec],
) -> LLVMMetadataRef {
    let (name, line, byte_size) = head;
    // SAFETY: `dib` and `di_file` are valid handles.
    unsafe {
        let mut elems: Vec<LLVMMetadataRef> = members
            .iter()
            .map(|m| {
                let m_ty = build_dwarf_type_tree(dib, di_file, format, &m.member_type);
                LLVMDIBuilderCreateMemberType(
                    dib,
                    di_file,
                    m.name.as_ptr().cast(),
                    m.name.len(),
                    di_file,
                    m.line.max(1),
                    m.bit_size.max(8),
                    8,
                    m.bit_offset,
                    LLVMDIFlagZero,
                    m_ty,
                )
            })
            .collect();
        let struct_md = LLVMDIBuilderCreateStructType(
            dib,
            di_file,
            name.as_ptr().cast(),
            name.len(),
            di_file,
            line.max(1),
            byte_size.max(1).saturating_mul(8),
            8,
            LLVMDIFlagZero,
            ptr::null_mut(),
            elems.as_mut_ptr(),
            u32::try_from(elems.len()).unwrap_or(u32::MAX),
            0,
            ptr::null_mut(),
            ptr::null(),
            0,
        );
        wrap_level_88_typedef(dib, di_file, struct_md, conditions_88)
    }
}

/// Emits a `DW_TAG_union_type` (`LLVMDIBuilderCreateUnionType`) for overlapping `REDEFINES` views.
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `di_file` - Declaring `DIFile`.
/// * `format` - Active [`DebugInfoFormat`].
/// * `head` - `(name, line, byte_size)` union header.
/// * `variants` - Overlapping [`DebugMemberSpec`] variants.
///
/// # Safety
///
/// `dib` and `di_file` must be valid, non-null handles.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateUnionType`/`CreateMemberType` calls."
)]
unsafe fn build_redefines_union_di_type(
    dib: LLVMDIBuilderRef,
    di_file: LLVMMetadataRef,
    format: DebugInfoFormat,
    head: (&str, u32, u64),
    variants: &[DebugMemberSpec],
) -> LLVMMetadataRef {
    let (name, line, byte_size) = head;
    // SAFETY: `dib` and `di_file` are valid handles.
    unsafe {
        let mut elems: Vec<LLVMMetadataRef> = variants
            .iter()
            .map(|v| {
                let v_ty = build_dwarf_type_tree(dib, di_file, format, &v.member_type);
                LLVMDIBuilderCreateMemberType(
                    dib,
                    di_file,
                    v.name.as_ptr().cast(),
                    v.name.len(),
                    di_file,
                    v.line.max(1),
                    v.bit_size.max(8),
                    8,
                    0,
                    LLVMDIFlagZero,
                    v_ty,
                )
            })
            .collect();
        LLVMDIBuilderCreateUnionType(
            dib,
            di_file,
            name.as_ptr().cast(),
            name.len(),
            di_file,
            line.max(1),
            byte_size.max(1).saturating_mul(8),
            8,
            LLVMDIFlagZero,
            elems.as_mut_ptr(),
            u32::try_from(elems.len()).unwrap_or(u32::MAX),
            0,
            ptr::null(),
            0,
        )
    }
}

/// Wraps `base_ty` in an inner `__cobol_88_<NAME>=<VAL>` `DIDerivedType` typedef when Level-88 conditions exist.
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `di_file` - Declaring `DIFile`.
/// * `base_ty` - Underlying `DIType` metadata handle.
/// * `conditions_88` - Attached [`DebugLevel88Spec`] slice.
///
/// # Safety
///
/// `dib`, `di_file`, and `base_ty` must be valid, non-null metadata handles in the same LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateTypedef` wrapper for Level-88 condition metadata."
)]
unsafe fn wrap_level_88_typedef(
    dib: LLVMDIBuilderRef,
    di_file: LLVMMetadataRef,
    base_ty: LLVMMetadataRef,
    conditions_88: &[DebugLevel88Spec],
) -> LLVMMetadataRef {
    if conditions_88.is_empty() {
        return base_ty;
    }
    let joined: Vec<String> = conditions_88
        .iter()
        .map(|c| format!("{}={}", c.name, c.summary))
        .collect();
    let tag = format!("__cobol_88_{}", joined.join(";"));
    // SAFETY: `dib`, `di_file`, and `base_ty` are valid handles.
    unsafe {
        LLVMDIBuilderCreateTypedef(
            dib,
            base_ty,
            tag.as_ptr().cast(),
            tag.len(),
            di_file,
            1,
            di_file,
            8,
        )
    }
}

/// Builds a `DIType` (`DIBasicType` or `DICompositeType` byte array) matching `(kind, byte_size)`.
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `kind` - [`DwarfDataTypeKind`] classification.
/// * `byte_size` - Storage width in bytes (`>= 1`).
///
/// # Safety
///
/// `dib` must be a valid, non-null `LLVMDIBuilderRef`.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateBasicType` / `LLVMDIBuilderCreateArrayType` construction."
)]
unsafe fn build_dwarf_type(
    dib: LLVMDIBuilderRef,
    kind: DwarfDataTypeKind,
    byte_size: u64,
) -> LLVMMetadataRef {
    let clamped_bytes = byte_size.max(1);
    let bits = clamped_bytes.saturating_mul(8);
    // SAFETY: `dib` is a valid `LLVMDIBuilderRef`; all static type name slices remain valid across the call.
    unsafe {
        match kind {
            DwarfDataTypeKind::SignedInteger => {
                let name = "COBOL-SIGNED-BIN";
                LLVMDIBuilderCreateBasicType(
                    dib,
                    name.as_ptr().cast(),
                    name.len(),
                    bits,
                    DW_ATE_SIGNED,
                    LLVMDIFlagZero,
                )
            }
            DwarfDataTypeKind::UnsignedInteger => {
                let name = "COBOL-UNSIGNED-BIN";
                LLVMDIBuilderCreateBasicType(
                    dib,
                    name.as_ptr().cast(),
                    name.len(),
                    bits,
                    DW_ATE_UNSIGNED,
                    LLVMDIFlagZero,
                )
            }
            DwarfDataTypeKind::Float => {
                let name = "COBOL-FLOAT";
                LLVMDIBuilderCreateBasicType(
                    dib,
                    name.as_ptr().cast(),
                    name.len(),
                    bits,
                    DW_ATE_FLOAT,
                    LLVMDIFlagZero,
                )
            }
            DwarfDataTypeKind::Pointer => {
                let name = "COBOL-POINTER";
                LLVMDIBuilderCreateBasicType(
                    dib,
                    name.as_ptr().cast(),
                    name.len(),
                    64,
                    DW_ATE_ADDRESS,
                    LLVMDIFlagZero,
                )
            }
            DwarfDataTypeKind::Alphanumeric
            | DwarfDataTypeKind::Decimal
            | DwarfDataTypeKind::Group => {
                let elem_name = match kind {
                    DwarfDataTypeKind::Decimal => "COBOL-DECIMAL-BYTE",
                    DwarfDataTypeKind::Group => "COBOL-GROUP-BYTE",
                    _ => "COBOL-CHAR",
                };
                let byte_di = LLVMDIBuilderCreateBasicType(
                    dib,
                    elem_name.as_ptr().cast(),
                    elem_name.len(),
                    8,
                    DW_ATE_UNSIGNED_CHAR,
                    LLVMDIFlagZero,
                );
                let count_i64 = i64::try_from(clamped_bytes).unwrap_or(i64::MAX);
                let subrange = LLVMDIBuilderGetOrCreateSubrange(dib, 1, count_i64);
                let mut subs = [subrange];
                LLVMDIBuilderCreateArrayType(dib, bits, 8, byte_di, subs.as_mut_ptr(), 1)
            }
        }
    }
}

/// Runs `LLVMVerifyModule` after debug metadata finalization, returning `Some(detail)` on malformed IR.
///
/// # Arguments
///
/// * `raw_mod` - Finalized `LLVMModuleRef`.
///
/// # Safety
///
/// `raw_mod` must be a valid, non-null `LLVMModuleRef`.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMVerifyModule` post-debug validation."
)]
unsafe fn verify_llvm_module_raw(raw_mod: LLVMModuleRef) -> Option<String> {
    // SAFETY: `raw_mod` is a valid `LLVMModuleRef`; `err_ptr` is consumed and disposed by `consume_llvm_error_message`.
    unsafe {
        let mut err_ptr: *mut core::ffi::c_char = ptr::null_mut();
        let failed = LLVMVerifyModule(
            raw_mod,
            LLVMVerifierFailureAction::LLVMReturnStatusAction,
            &raw mut err_ptr,
        );
        let detail = crate::llvm_bridge::consume_llvm_error_message(err_ptr);
        if failed != 0 {
            return Some(detail);
        }
        None
    }
}

/// Allocates a collision-free symbol name mirroring `coblang-mlir`'s unit symbol deduplication.
///
/// # Arguments
///
/// * `base` - Base mangled symbol.
/// * `unit_id` - Owning [`ProgramUnitId`].
/// * `used_syms` - Mutable set of already-claimed symbol names.
fn alloc_unique_sym(
    base: &str,
    unit_id: ProgramUnitId,
    used_syms: &mut BTreeSet<String>,
) -> String {
    if used_syms.insert(String::from(base)) {
        String::from(base)
    } else {
        let unique = format!("{base}_u{}", unit_id.as_u32());
        let _ignored = used_syms.insert(unique.clone());
        unique
    }
}

/// Recursively collects `(prog, rc_sym)` entries across nested programs using `coblang-mlir`'s mangling rules.
///
/// # Arguments
///
/// * `prog` - Current [`HirProgram`].
/// * `rc_sym` - Shared `RETURN-CODE` global symbol.
/// * `interner` - [`SymbolInterner`].
/// * `used_syms` - Mutable symbol deduplication set.
/// * `prog_syms` - Output `(canon_sym, raw_alias)` map.
/// * `out` - Output flattened `(prog, rc_sym)` list.
fn collect_unit_tree<'a>(
    prog: &'a HirProgram,
    rc_sym: &str,
    interner: &SymbolInterner,
    used_syms: &mut BTreeSet<String>,
    prog_syms: &mut BTreeMap<ProgramUnitId, (String, String)>,
    out: &mut Vec<(&'a HirProgram, String, String)>,
) {
    let orig = interner.resolve_original(prog.name).unwrap_or("PROG");
    let base = mangle_program_symbol(orig, SymbolMangleStyle::CobolCanonical);
    let canon = alloc_unique_sym(&base, prog.id, used_syms);
    let _ignored = prog_syms.insert(prog.id, (canon.clone(), String::new()));
    out.push((prog, canon, String::from(rc_sym)));
    for child in &prog.nested {
        collect_unit_tree(child, rc_sym, interner, used_syms, prog_syms, out);
    }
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

/// Appends subprogram, paragraph, global-variable, and local-variable DWARF specs for `prog`.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `canon_sym` - Canonical mangled LLVM function name of `prog`.
/// * `rc_sym` - Backing `RETURN-CODE` global symbol.
/// * `ctx` - Shared [`ModuleDebugSpecCtx`] containing symbol table, source map, and interner.
/// * `subprograms` - Output [`DwarfSubprogramSpec`] vector.
/// * `global_variables` - Output [`DwarfGlobalVarSpec`] vector.
fn append_program_debug_specs(
    prog: &HirProgram,
    canon_sym: &str,
    rc_sym: &str,
    ctx: &ModuleDebugSpecCtx<'_>,
    subprograms: &mut Vec<DwarfSubprogramSpec>,
    global_variables: &mut Vec<DwarfGlobalVarSpec>,
) {
    let ModuleDebugSpecCtx {
        prog_syms,
        source_map,
        interner,
    } = *ctx;
    let prog_display = interner.resolve_original(prog.name).unwrap_or(canon_sym);
    let prog_line = span_line_or_one(source_map, prog.span);

    let mut local_variables = vec![DwarfLocalVarSpec {
        name: String::from("RETURN-CODE"),
        storage_symbol: String::from(rc_sym),
        line: prog_line,
        byte_offset: 0,
        byte_size: 4,
        type_kind: DwarfDataTypeKind::SignedInteger,
        type_tree: None,
    }];

    if let Ok(storage_plan) =
        build_program_storage_plan_with_owners(prog, canon_sym, prog_syms, source_map, interner)
    {
        let tree_ctx = ProgramDebugTreeCtx::build(prog, &storage_plan, source_map, interner);
        for item in &prog.data_items {
            append_data_item_debug_spec(item, &tree_ctx, global_variables, &mut local_variables);
        }
    }

    subprograms.push(DwarfSubprogramSpec {
        name: String::from(prog_display),
        linkage_name: String::from(canon_sym),
        line: prog_line,
        is_local_to_unit: false,
        local_variables,
    });

    for proc_entry in &prog.procedures {
        let para_name = interner
            .resolve_original(proc_entry.name)
            .unwrap_or("PARAGRAPH");
        let para_line = span_line_or_one(source_map, proc_entry.span);
        subprograms.push(DwarfSubprogramSpec {
            name: format!("{prog_display}.{para_name}"),
            linkage_name: format!("__cobol_proc_{canon_sym}_{}", proc_entry.id.as_u32()),
            line: para_line,
            is_local_to_unit: true,
            local_variables: Vec::new(),
        });
    }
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

impl<'a> ProgramDebugTreeCtx<'a> {
    /// Indexes Level-88 conditions, `REDEFINES` overlays, and `66 RENAMES` spans across `prog`.
    ///
    /// # Arguments
    ///
    /// * `prog` - Source [`HirProgram`].
    /// * `storage_plan` - Program storage layout plan.
    /// * `source_map` - [`SourceMap`].
    /// * `interner` - [`SymbolInterner`].
    fn build(
        prog: &'a HirProgram,
        storage_plan: &'a coblang_mlir::storage_init::ProgramStoragePlan,
        source_map: &'a SourceMap,
        interner: &'a SymbolInterner,
    ) -> Self {
        let mut conditions_by_parent: BTreeMap<DataItemId, Vec<DebugLevel88Spec>> = BTreeMap::new();
        for cond in &prog.conditions_88 {
            let cname = interner
                .resolve_original(cond.name)
                .unwrap_or("COND-88")
                .to_owned();
            let parts: Vec<String> = cond
                .ranges
                .iter()
                .map(|(lo, hi_opt)| {
                    let lo_s = format_const_for_88(lo, interner);
                    match hi_opt {
                        Some(hi) => format!("{lo_s}..{}", format_const_for_88(hi, interner)),
                        None => lo_s,
                    }
                })
                .collect();
            conditions_by_parent
                .entry(cond.parent_item)
                .or_default()
                .push(DebugLevel88Spec {
                    name: cname,
                    summary: parts.join(","),
                });
        }
        let mut redefines_by_anchor: BTreeMap<DataItemId, Vec<DataItemId>> = BTreeMap::new();
        let mut renames_66 = Vec::new();
        for item in &prog.data_items {
            if item.level == LevelNumber::Renames66 {
                renames_66.push(item.id);
            } else if let Some(anchor) = item.redefines {
                redefines_by_anchor.entry(anchor).or_default().push(item.id);
            }
        }
        Self {
            prog,
            storage_plan,
            source_map,
            interner,
            conditions_by_parent,
            redefines_by_anchor,
            renames_66,
        }
    }
}

/// Formats a [`HirConstValue`] into a compact summary token for Level-88 DWARF metadata.
///
/// # Arguments
///
/// * `val` - Constant value atom.
/// * `interner` - [`SymbolInterner`].
fn format_const_for_88(val: &HirConstValue, interner: &SymbolInterner) -> String {
    match val {
        HirConstValue::Decimal { text, .. } | HirConstValue::Float(text) => {
            String::from(interner.resolve_original(*text).unwrap_or("0"))
        }
        HirConstValue::Bytes(bytes) | HirConstValue::Utf8Bytes(bytes) => {
            String::from_utf8_lossy(bytes).into_owned()
        }
        HirConstValue::NationalBytes(bytes) => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_be_bytes)
                .collect();
            String::from_utf16_lossy(&units)
        }
        HirConstValue::Figurative(fig) => format!("{fig:?}"),
    }
}

/// Resolves the original COBOL display name of `item` (`"FILLER"` when unnamed).
///
/// # Arguments
///
/// * `item` - Target [`HirDataItem`].
/// * `interner` - [`SymbolInterner`].
fn resolve_item_display_name(item: &HirDataItem, interner: &SymbolInterner) -> String {
    item.name
        .and_then(|s| interner.resolve_original(s).ok())
        .unwrap_or("FILLER")
        .to_owned()
}

/// Synthesizes the recursive [`DebugTypeTree`] for `item` (including `GroupStruct`, `RedefinesUnion`,
/// `OccursArray`, `ScaledDecimal`, and Level-88 attachments).
///
/// # Arguments
///
/// * `item` - Target [`HirDataItem`].
/// * `parent_dims` - Number of `OCCURS` dimensions inherited from enclosing parent groups.
/// * `include_root_redefines` - `true` to wrap a `01` anchor and its `01 REDEFINES` peers into a union.
/// * `ctx` - Pre-indexed [`ProgramDebugTreeCtx`].
fn build_item_debug_type_tree(
    item: &HirDataItem,
    parent_dims: usize,
    include_root_redefines: bool,
    ctx: &ProgramDebugTreeCtx<'_>,
) -> DebugTypeTree {
    let fallback_bytes = u64::from(item.total_byte_size.max(1));
    let elem_bytes = ctx
        .storage_plan
        .items
        .get(item.id.as_u32() as usize)
        .and_then(Option::as_ref)
        .map_or(fallback_bytes, |r| u64::from(r.elem_byte_len.max(1)));
    let conds = ctx
        .conditions_by_parent
        .get(&item.id)
        .cloned()
        .unwrap_or_default();
    let base_tree = build_unarrayed_debug_type(item, elem_bytes, conds, ctx);

    let mut arrayed = base_tree;
    for dim in item.dimensions.iter().skip(parent_dims).rev() {
        let max_occ = u64::from(if dim.max == u32::MAX {
            1
        } else {
            dim.max.max(1)
        });
        let stride = u64::from(dim.element_byte_stride.max(1));
        let dep_name = dim
            .depending_on
            .and_then(|did| ctx.prog.data_items.get(did.as_u32() as usize))
            .map(|di| resolve_item_display_name(di, ctx.interner));
        arrayed = DebugTypeTree::OccursArray {
            element: Box::new(arrayed),
            max_occurs: max_occ,
            element_byte_size: stride,
            depending_on_name: dep_name,
        };
    }

    if include_root_redefines
        && item.parent.is_none()
        && item.redefines.is_none()
        && let Some(peers) = ctx.redefines_by_anchor.get(&item.id)
    {
        return wrap_anchor_with_redefines(item, arrayed, peers, parent_dims, ctx);
    }
    arrayed
}

/// Builds the single-occurrence (pre-`OCCURS`) [`DebugTypeTree`] for `item`.
///
/// # Arguments
///
/// * `item` - Target [`HirDataItem`].
/// * `elem_bytes` - Single-occurrence byte size (`>= 1`).
/// * `conditions_88` - Level-88 condition specs attached to `item`.
/// * `ctx` - Pre-indexed [`ProgramDebugTreeCtx`].
fn build_unarrayed_debug_type(
    item: &HirDataItem,
    elem_bytes: u64,
    conditions_88: Vec<DebugLevel88Spec>,
    ctx: &ProgramDebugTreeCtx<'_>,
) -> DebugTypeTree {
    match &item.ty {
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => DebugTypeTree::ScaledDecimal {
            encoding: if *unsigned_comp6 == Comp6Mode::UnsignedComp6 {
                DwarfDecimalEncoding::Comp6
            } else {
                DwarfDecimalEncoding::Comp3
            },
            digits: digits.get(),
            signed: *sign == Signedness::Signed,
            scale: scale.get(),
            byte_size: elem_bytes,
            conditions_88,
        },
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => {
            let encoding = match sign {
                NumericSignSpec::Unsigned | NumericSignSpec::EmbeddedTrailing => {
                    DwarfDecimalEncoding::ZonedTrailing
                }
                NumericSignSpec::EmbeddedLeading => DwarfDecimalEncoding::ZonedLeading,
                NumericSignSpec::SeparateTrailing => DwarfDecimalEncoding::ZonedSeparateTrailing,
                NumericSignSpec::SeparateLeading => DwarfDecimalEncoding::ZonedSeparateLeading,
            };
            DebugTypeTree::ScaledDecimal {
                encoding,
                digits: digits.get(),
                signed: *sign != NumericSignSpec::Unsigned,
                scale: scale.get(),
                byte_size: elem_bytes,
                conditions_88,
            }
        }
        HirType::NumericEdited {
            digits,
            scale,
            sign_capability,
            ..
        } => DebugTypeTree::ScaledDecimal {
            encoding: DwarfDecimalEncoding::PicEdited,
            digits: digits.get(),
            signed: *sign_capability == Signedness::Signed,
            scale: scale.get(),
            byte_size: elem_bytes,
            conditions_88,
        },
        HirType::FloatDecimal { .. } => DebugTypeTree::Primitive {
            kind: DwarfDataTypeKind::Float,
            byte_size: elem_bytes,
            typedef_tag: Some(format!("__cobol_float_dec_{}", elem_bytes * 8)),
            is_decimal_float: true,
            conditions_88,
        },
        HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. } => {
            DebugTypeTree::Primitive {
                kind: DwarfDataTypeKind::Alphanumeric,
                byte_size: elem_bytes,
                typedef_tag: Some(format!("__cobol_national_{}", (*char_len).max(1))),
                is_decimal_float: false,
                conditions_88,
            }
        }
        HirType::Utf8 { .. } | HirType::Utf8Chars { .. } => DebugTypeTree::Primitive {
            kind: DwarfDataTypeKind::Alphanumeric,
            byte_size: elem_bytes,
            typedef_tag: Some(format!("__cobol_utf8_{elem_bytes}")),
            is_decimal_float: false,
            conditions_88,
        },
        HirType::Alphanumeric { .. }
        | HirType::Alphabetic { .. }
        | HirType::AlphanumericEdited { .. } => alpha_primitive_tree(elem_bytes, conditions_88),
        HirType::Group { .. } if item.level == LevelNumber::Renames66 => {
            alpha_primitive_tree(elem_bytes, conditions_88)
        }
        HirType::Group { .. } => build_group_struct_tree(item, elem_bytes, conditions_88, ctx),
        _ => DebugTypeTree::Primitive {
            kind: classify_hir_dwarf_type(&item.ty),
            byte_size: elem_bytes,
            typedef_tag: None,
            is_decimal_float: false,
            conditions_88,
        },
    }
}

/// Constructs an alphanumeric `__cobol_alpha_<N>` [`DebugTypeTree::Primitive`] node.
///
/// # Arguments
///
/// * `elem_bytes` - Storage byte size (`>= 1`).
/// * `conditions_88` - Attached Level-88 specs.
fn alpha_primitive_tree(elem_bytes: u64, conditions_88: Vec<DebugLevel88Spec>) -> DebugTypeTree {
    DebugTypeTree::Primitive {
        kind: DwarfDataTypeKind::Alphanumeric,
        byte_size: elem_bytes,
        typedef_tag: Some(format!("__cobol_alpha_{elem_bytes}")),
        is_decimal_float: false,
        conditions_88,
    }
}

/// Builds a [`DebugTypeTree::GroupStruct`] containing subordinate `02`..`49` members,
/// nested `RedefinesUnion`s, and overlapping `66 RENAMES` views.
///
/// # Arguments
///
/// * `group` - Group [`HirDataItem`].
/// * `elem_bytes` - Group byte size (`>= 1`).
/// * `conditions_88` - Attached Level-88 specs.
/// * `ctx` - Pre-indexed [`ProgramDebugTreeCtx`].
fn build_group_struct_tree(
    group: &HirDataItem,
    elem_bytes: u64,
    conditions_88: Vec<DebugLevel88Spec>,
    ctx: &ProgramDebugTreeCtx<'_>,
) -> DebugTypeTree {
    let group_name = resolve_item_display_name(group, ctx.interner);
    let group_line = span_line_or_one(ctx.source_map, group.span);
    let child_parent_dims = group.dimensions.len();
    let mut members = Vec::new();

    for ch in group
        .children
        .iter()
        .filter_map(|cid| ctx.prog.data_items.get(cid.as_u32() as usize))
    {
        if ch.redefines.is_some() {
            continue;
        }
        let rel_off = u64::from(
            ch.byte_offset
                .as_u32()
                .saturating_sub(group.byte_offset.as_u32()),
        );
        let ch_tree = build_item_debug_type_tree(ch, child_parent_dims, false, ctx);
        let ch_name = resolve_item_display_name(ch, ctx.interner);
        let ch_line = span_line_or_one(ctx.source_map, ch.span);
        if let Some(peers) = ctx.redefines_by_anchor.get(&ch.id) {
            let union_tree = wrap_anchor_with_redefines(ch, ch_tree, peers, child_parent_dims, ctx);
            let union_bits = union_tree.byte_size().saturating_mul(8);
            members.push(DebugMemberSpec {
                name: ch_name,
                line: ch_line,
                bit_offset: rel_off.saturating_mul(8),
                bit_size: union_bits,
                member_type: union_tree,
            });
        } else {
            let ch_bits = ch_tree.byte_size().saturating_mul(8);
            members.push(DebugMemberSpec {
                name: ch_name,
                line: ch_line,
                bit_offset: rel_off.saturating_mul(8),
                bit_size: ch_bits,
                member_type: ch_tree,
            });
        }
    }

    append_renames_66_members(group, ctx, &mut members);

    DebugTypeTree::GroupStruct {
        name: group_name,
        line: group_line,
        byte_size: elem_bytes,
        members,
        conditions_88,
    }
}

/// Appends overlapping `66 RENAMES` member slices that lie inside a root `01` `group`.
///
/// # Arguments
///
/// * `group` - Root `01` group [`HirDataItem`].
/// * `ctx` - Pre-indexed [`ProgramDebugTreeCtx`].
/// * `members` - Output member list.
fn append_renames_66_members(
    group: &HirDataItem,
    ctx: &ProgramDebugTreeCtx<'_>,
    members: &mut Vec<DebugMemberSpec>,
) {
    if group.parent.is_some() {
        return;
    }
    let g_start = group.byte_offset.as_u32();
    for r66 in ctx
        .renames_66
        .iter()
        .filter_map(|r66_id| ctx.prog.data_items.get(r66_id.as_u32() as usize))
    {
        if r66.parent == Some(group.id) {
            let r_name = resolve_item_display_name(r66, ctx.interner);
            let r_line = span_line_or_one(ctx.source_map, r66.span);
            let r_bytes = u64::from(r66.total_byte_size.max(1));
            let rel_start = r66.byte_offset.as_u32().saturating_sub(g_start);
            members.push(DebugMemberSpec {
                name: r_name,
                line: r_line,
                bit_offset: u64::from(rel_start).saturating_mul(8),
                bit_size: r_bytes.saturating_mul(8),
                member_type: DebugTypeTree::Primitive {
                    kind: DwarfDataTypeKind::Alphanumeric,
                    byte_size: r_bytes,
                    typedef_tag: Some(format!("__cobol_alpha_{r_bytes}")),
                    is_decimal_float: false,
                    conditions_88: Vec::new(),
                },
            });
        }
    }
}

/// Wraps an `anchor` item and its `REDEFINES` `peers` into a [`DebugTypeTree::RedefinesUnion`].
///
/// # Arguments
///
/// * `anchor` - Primary anchor [`HirDataItem`].
/// * `anchor_tree` - Pre-built [`DebugTypeTree`] for `anchor`.
/// * `peers` - Slice of redefining [`DataItemId`]s targeting `anchor`.
/// * `parent_dims` - Inherited `OCCURS` dimension count.
/// * `ctx` - Pre-indexed [`ProgramDebugTreeCtx`].
fn wrap_anchor_with_redefines(
    anchor: &HirDataItem,
    anchor_tree: DebugTypeTree,
    peers: &[DataItemId],
    parent_dims: usize,
    ctx: &ProgramDebugTreeCtx<'_>,
) -> DebugTypeTree {
    let anchor_name = resolve_item_display_name(anchor, ctx.interner);
    let anchor_line = span_line_or_one(ctx.source_map, anchor.span);
    let mut max_bytes = anchor_tree.byte_size();
    let mut variants = vec![DebugMemberSpec {
        name: anchor_name.clone(),
        line: anchor_line,
        bit_offset: 0,
        bit_size: max_bytes.saturating_mul(8),
        member_type: anchor_tree,
    }];
    for peer in peers
        .iter()
        .filter_map(|pid| ctx.prog.data_items.get(pid.as_u32() as usize))
    {
        let p_tree = build_item_debug_type_tree(peer, parent_dims, false, ctx);
        let p_bytes = p_tree.byte_size();
        max_bytes = max_bytes.max(p_bytes);
        variants.push(DebugMemberSpec {
            name: resolve_item_display_name(peer, ctx.interner),
            line: span_line_or_one(ctx.source_map, peer.span),
            bit_offset: 0,
            bit_size: p_bytes.saturating_mul(8),
            member_type: p_tree,
        });
    }
    DebugTypeTree::RedefinesUnion {
        name: format!("__cobol_redefines_{anchor_name}"),
        line: anchor_line,
        byte_size: max_bytes.max(1),
        variants,
    }
}

/// Classifies a single named [`HirDataItem`] into either `global_variables` or `local_variables`.
///
/// # Arguments
///
/// * `item` - Resolved [`HirDataItem`].
/// * `ctx` - Pre-indexed [`ProgramDebugTreeCtx`].
/// * `global_variables` - Output [`DwarfGlobalVarSpec`] list.
/// * `local_variables` - Output [`DwarfLocalVarSpec`] list.
fn append_data_item_debug_spec(
    item: &HirDataItem,
    ctx: &ProgramDebugTreeCtx<'_>,
    global_variables: &mut Vec<DwarfGlobalVarSpec>,
    local_variables: &mut Vec<DwarfLocalVarSpec>,
) {
    let Some(sym_id) = item.name else {
        return;
    };
    let Ok(name_str) = ctx.interner.resolve_original(sym_id) else {
        return;
    };
    if name_str.eq_ignore_ascii_case("FILLER") {
        return;
    }
    let Some(Some(resolved)) = ctx.storage_plan.items.get(item.id.as_u32() as usize) else {
        return;
    };

    let line = span_line_or_one(ctx.source_map, item.span);
    let byte_offset = u64::from(resolved.base_byte_offset);
    let type_kind = classify_hir_dwarf_type(&item.ty);
    let parent_dims = item
        .parent
        .and_then(|pid| ctx.prog.data_items.get(pid.as_u32() as usize))
        .map_or(0, |p| p.dimensions.len());
    let tree = build_item_debug_type_tree(item, parent_dims, true, ctx);
    let byte_size = tree
        .byte_size()
        .max(u64::from(resolved.elem_byte_len.max(1)));

    match item.section {
        HirStorageSection::LocalStorage | HirStorageSection::Linkage => {
            local_variables.push(DwarfLocalVarSpec {
                name: String::from(name_str),
                storage_symbol: resolved.root_storage_sym.clone(),
                line,
                byte_offset,
                byte_size,
                type_kind,
                type_tree: Some(tree),
            });
        }
        _ => {
            global_variables.push(DwarfGlobalVarSpec {
                name: String::from(name_str),
                global_symbol: resolved.root_storage_sym.clone(),
                line,
                byte_offset,
                byte_size,
                type_kind,
                type_tree: Some(tree),
            });
        }
    }
}

/// Maps a [`HirType`] to its [`DwarfDataTypeKind`] DWARF encoding class.
///
/// # Arguments
///
/// * `ty` - COBOL [`HirType`] of the data item.
#[must_use]
pub fn classify_hir_dwarf_type(ty: &HirType) -> DwarfDataTypeKind {
    match ty {
        HirType::BinaryInt { sign, .. } => {
            if *sign == Signedness::Signed {
                DwarfDataTypeKind::SignedInteger
            } else {
                DwarfDataTypeKind::UnsignedInteger
            }
        }
        HirType::Index => DwarfDataTypeKind::SignedInteger,
        HirType::ZonedDecimal { .. } | HirType::PackedDecimal { .. } => DwarfDataTypeKind::Decimal,
        HirType::FloatBinary { .. } | HirType::FloatDecimal { .. } => DwarfDataTypeKind::Float,
        HirType::Pointer | HirType::ProgramPointer | HirType::ObjectRef { .. } => {
            DwarfDataTypeKind::Pointer
        }
        HirType::Group { .. } => DwarfDataTypeKind::Group,
        _ => DwarfDataTypeKind::Alphanumeric,
    }
}

/// Resolves a [`SourceSpan`] to a 1-based line number, defaulting to `1` on synthetic spans.
///
/// # Arguments
///
/// * `source_map` - [`SourceMap`] owning source files.
/// * `span` - [`SourceSpan`] to look up.
fn span_line_or_one(source_map: &SourceMap, span: SourceSpan) -> u32 {
    source_map
        .resolve_span(span)
        .ok()
        .map_or(1, |loc| loc.line.get())
}

/// Constructs a standalone [`OwnedLlvmModule`] without pre-populated `"Debug Info Version"` flags
///
/// (including an `@__ext_decl_global` external global declaration and an optional unterminated
/// function block) to exercise module-flag bootstrap and `LLVMVerifyModule` failure handling.
///
/// # Arguments
///
/// * `inject_unterminated_fn` - When `true`, adds a function with an empty basic block so `LLVMVerifyModule` fails.
#[must_use]
pub fn new_synthetic_dwarf_test_module(inject_unterminated_fn: bool) -> OwnedLlvmModule {
    crate::llvm_bridge::ensure_llvm_targets_initialized();
    #[expect(
        unsafe_code,
        reason = "Audited synthetic `LLVMModuleRef` builder for DWARF verifier unit tests."
    )]
    // SAFETY: Creates a fresh isolated `LLVMContextRef` and `LLVMModuleRef` transferred to `OwnedLlvmModule`.
    unsafe {
        let ctx = LLVMContextCreate();
        let raw_mod = LLVMModuleCreateWithNameInContext(c"dwarf_test_mod".as_ptr(), ctx);
        let i32_ty = LLVMInt32TypeInContext(ctx);
        let fn_ty = LLVMFunctionType(i32_ty, ptr::null_mut(), 0, 0);
        let _ignored = LLVMAddGlobal(raw_mod, i32_ty, c"__ext_decl_global".as_ptr());
        let _ignored = LLVMAddFunction(raw_mod, c"__ext_decl_fn".as_ptr(), fn_ty);
        if inject_unterminated_fn {
            let bad_fn = LLVMAddFunction(raw_mod, c"__broken_fn".as_ptr(), fn_ty);
            let _ignored = LLVMAppendBasicBlockInContext(ctx, bad_fn, c"unterminated".as_ptr());
        }
        OwnedLlvmModule::from_raw_parts(ctx, raw_mod)
    }
}
