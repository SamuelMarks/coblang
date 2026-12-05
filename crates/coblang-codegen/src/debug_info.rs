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
    CoblangError, DebugInfoFormat, OptimizationLevel, ProgramUnitId, Result, SourceSpan,
    TargetObjectFormat,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{HirDataItem, HirModule, HirProgram, HirStorageSection, HirType, Signedness};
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
    LLVMDIBuilderCreateGlobalVariableExpression, LLVMDIBuilderCreateSubroutineType,
    LLVMDIBuilderFinalize, LLVMDIBuilderFinalizeSubprogram, LLVMDIBuilderGetOrCreateSubrange,
    LLVMDIBuilderInsertDbgValueRecordBefore, LLVMDIFlagPrototyped, LLVMDIFlagZero,
    LLVMDWARFEmissionKind, LLVMDWARFSourceLanguage, LLVMDebugMetadataVersion, LLVMDisposeDIBuilder,
    LLVMGetModuleDebugMetadataVersion, LLVMGetSubprogram, LLVMInstructionGetDebugLoc,
    LLVMInstructionSetDebugLoc, LLVMSetSubprogram,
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
    /// Compiler producer banner (`"coblang 0.0.1 [MLIR/LLVM 20]"`).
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
        let _ = used_syms.insert(canon.clone());
        let _ = prog_syms.insert(udf.body.id, (canon.clone(), String::new()));
        flattened.push((&udf.body, canon, rc_sym));
    }
    for cls in &hir.classes {
        for meth in &cls.methods {
            let orig = interner.resolve_original(meth.name).unwrap_or("METH");
            let base = mangle_program_symbol(orig, SymbolMangleStyle::CobolCanonical);
            let canon = alloc_unique_sym(&base, meth.id, &mut used_syms);
            let rc_sym = format!("__cobol_rc_{canon}");
            let _ = prog_syms.insert(meth.id, (canon.clone(), String::new()));
            flattened.push((meth, canon, rc_sym));
        }
    }

    for (prog, canon_sym, rc_sym) in flattened {
        append_program_debug_specs(
            prog,
            &canon_sym,
            &rc_sym,
            &prog_syms,
            source_map,
            interner,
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
            let label = if config.format == DebugInfoFormat::CodeViewPdb {
                "CodeView-PDB"
            } else {
                "DWARF-v4"
            };
            return Err(CoblangError::DebugInfoEmission {
                format: label,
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
        if format == DebugInfoFormat::CodeViewPdb {
            ensure_codeview_module_flags(ctx, raw_mod);
        } else {
            ensure_dwarf_module_flags(ctx, raw_mod);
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
        let mut attached_globals = BTreeSet::new();
        for gvar in &spec.global_variables {
            emit_global_variable_expr(
                dib.raw,
                raw_mod,
                cu_md,
                di_file,
                dbg_kind_id,
                gvar,
                &mut attached_globals,
            );
        }

        let sub_ty = build_cobol_subroutine_type(dib.raw, di_file);
        for sub in &spec.subprograms {
            emit_subprogram_and_locals(
                ctx,
                dib.raw,
                raw_mod,
                di_file,
                sub_ty,
                spec.is_optimized,
                sub,
            );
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

/// Ensures `"Dwarf Version"` (`4`) and `"Debug Info Version"` (`3`) module flags exist on `raw_mod`.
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
    reason = "Audited `LLVMAddModuleFlag` setup for DWARF v4 metadata."
)]
unsafe fn ensure_dwarf_module_flags(ctx: LLVMContextRef, raw_mod: LLVMModuleRef) {
    // SAFETY: Caller guarantees `ctx` and `raw_mod` are valid and belong to the same LLVM context.
    unsafe {
        let i32_ty = LLVMInt32TypeInContext(ctx);
        let dwarf_key = "Dwarf Version";
        if LLVMGetModuleFlag(raw_mod, dwarf_key.as_ptr().cast(), dwarf_key.len()).is_null() {
            let dwarf_v4 = LLVMValueAsMetadata(LLVMConstInt(i32_ty, 4, 0));
            LLVMAddModuleFlag(
                raw_mod,
                LLVMModuleFlagBehavior::LLVMModuleFlagBehaviorWarning,
                dwarf_key.as_ptr().cast(),
                dwarf_key.len(),
                dwarf_v4,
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

/// Emits a `DIGlobalVariableExpression` and binds `!dbg` on its backing `LLVMGlobalValue` (once per global).
///
/// # Arguments
///
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `raw_mod` - Target `LLVMModuleRef`.
/// * `cu_md` - Enclosing `DICompileUnit` metadata handle.
/// * `di_file` - `DIFile` metadata handle.
/// * `dbg_kind_id` - Context `"dbg"` metadata kind ID.
/// * `gvar` - [`DwarfGlobalVarSpec`] descriptor.
/// * `attached_globals` - Set tracking globals that already own a primary `!dbg` attachment.
///
/// # Safety
///
/// `dib`, `raw_mod`, `cu_md`, and `di_file` must be valid, non-null handles owned by the same LLVM module/context.
#[expect(
    unsafe_code,
    reason = "Audited `LLVMDIBuilderCreateGlobalVariableExpression` + `LLVMGlobalSetMetadata` FFI call."
)]
unsafe fn emit_global_variable_expr(
    dib: LLVMDIBuilderRef,
    raw_mod: LLVMModuleRef,
    cu_md: LLVMMetadataRef,
    di_file: LLVMMetadataRef,
    dbg_kind_id: u32,
    gvar: &DwarfGlobalVarSpec,
    attached_globals: &mut BTreeSet<String>,
) {
    // SAFETY: All metadata and module pointers are live and owned by the caller's `OwnedLlvmModule`.
    unsafe {
        let ty_md = build_dwarf_type(dib, gvar.type_kind, gvar.byte_size);
        let mut expr_ops = [DW_OP_PLUS_UCONST, gvar.byte_offset];
        let expr_md = if gvar.byte_offset == 0 {
            LLVMDIBuilderCreateExpression(dib, ptr::null_mut(), 0)
        } else {
            LLVMDIBuilderCreateExpression(dib, expr_ops.as_mut_ptr(), expr_ops.len())
        };
        let line = gvar.line.max(1);
        let gve = LLVMDIBuilderCreateGlobalVariableExpression(
            dib,
            cu_md,
            gvar.name.as_ptr().cast(),
            gvar.name.len(),
            gvar.global_symbol.as_ptr().cast(),
            gvar.global_symbol.len(),
            di_file,
            line,
            ty_md,
            1,
            expr_md,
            ptr::null_mut(),
            8,
        );
        let global_val = LLVMGetNamedGlobalWithLength(
            raw_mod,
            gvar.global_symbol.as_ptr().cast(),
            gvar.global_symbol.len(),
        );
        if !global_val.is_null()
            && LLVMIsDeclaration(global_val) == 0
            && gvar.byte_offset == 0
            && attached_globals.insert(gvar.global_symbol.clone())
        {
            LLVMGlobalSetMetadata(global_val, dbg_kind_id, gve);
        }
    }
}

/// Emits a `DISubprogram`, attaches instruction `DILocation`s, and emits scoped `DILocalVariable`s.
///
/// # Arguments
///
/// * `ctx` - Owning `LLVMContextRef`.
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `raw_mod` - Target `LLVMModuleRef`.
/// * `di_file` - `DIFile` metadata handle.
/// * `sub_ty` - Shared `DISubroutineType` (`() -> i32`).
/// * `is_optimized` - Whether optimization passes are active.
/// * `sub` - [`DwarfSubprogramSpec`] descriptor.
///
/// # Safety
///
/// `ctx`, `dib`, `raw_mod`, `di_file`, and `sub_ty` must be valid, non-null handles in the same LLVM context.
#[expect(
    unsafe_code,
    reason = "Audited `DISubprogram`, `DILocalVariable`, and `DILocation` emission."
)]
unsafe fn emit_subprogram_and_locals(
    ctx: LLVMContextRef,
    dib: LLVMDIBuilderRef,
    raw_mod: LLVMModuleRef,
    di_file: LLVMMetadataRef,
    sub_ty: LLVMMetadataRef,
    is_optimized: bool,
    sub: &DwarfSubprogramSpec,
) {
    // SAFETY: `ctx`, `dib`, `raw_mod`, `di_file`, and `sub_ty` are live non-null handles in the same LLVM context.
    unsafe {
        let fn_val = LLVMGetNamedFunctionWithLength(
            raw_mod,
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
                dib,
                di_file,
                sub.name.as_ptr().cast(),
                sub.name.len(),
                sub.linkage_name.as_ptr().cast(),
                sub.linkage_name.len(),
                di_file,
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

        let default_loc = LLVMDIBuilderCreateDebugLocation(ctx, line, 1, sp_md, ptr::null_mut());
        annotate_function_instructions(fn_val, default_loc);

        let entry_bb = LLVMGetFirstBasicBlock(fn_val);
        let first_inst = LLVMGetFirstInstruction(entry_bb);
        for lvar in &sub.local_variables {
            emit_local_variable(ctx, dib, raw_mod, di_file, sp_md, first_inst, lvar);
        }

        if existing_sp.is_null() {
            LLVMDIBuilderFinalizeSubprogram(dib, sp_md);
        }
    }
}

/// Emits a `DILocalVariable` (`AlwaysPreserve = 1`) and attaches a `#dbg_value` record before `first_inst`.
///
/// # Arguments
///
/// * `ctx` - Owning `LLVMContextRef`.
/// * `dib` - Active `LLVMDIBuilderRef`.
/// * `raw_mod` - Target `LLVMModuleRef`.
/// * `di_file` - `DIFile` metadata handle.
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
    ctx: LLVMContextRef,
    dib: LLVMDIBuilderRef,
    raw_mod: LLVMModuleRef,
    di_file: LLVMMetadataRef,
    sp_md: LLVMMetadataRef,
    first_inst: LLVMValueRef,
    lvar: &DwarfLocalVarSpec,
) {
    // SAFETY: All LLVM context, builder, module, scope, and instruction handles are valid and owned by `llvm_mod`.
    unsafe {
        let ty_md = build_dwarf_type(dib, lvar.type_kind, lvar.byte_size);
        let line = lvar.line.max(1);
        let var_md = LLVMDIBuilderCreateAutoVariable(
            dib,
            sp_md,
            lvar.name.as_ptr().cast(),
            lvar.name.len(),
            di_file,
            line,
            ty_md,
            1,
            LLVMDIFlagZero,
            8,
        );
        let backing = LLVMGetNamedGlobalWithLength(
            raw_mod,
            lvar.storage_symbol.as_ptr().cast(),
            lvar.storage_symbol.len(),
        );
        if !backing.is_null() {
            let mut ops_off = [DW_OP_PLUS_UCONST, lvar.byte_offset, DW_OP_DEREF];
            let mut ops_zero = [DW_OP_DEREF];
            let expr_md = if lvar.byte_offset == 0 {
                LLVMDIBuilderCreateExpression(dib, ops_zero.as_mut_ptr(), ops_zero.len())
            } else {
                LLVMDIBuilderCreateExpression(dib, ops_off.as_mut_ptr(), ops_off.len())
            };
            let loc_md = LLVMDIBuilderCreateDebugLocation(ctx, line, 1, sp_md, ptr::null_mut());
            let _ = LLVMDIBuilderInsertDbgValueRecordBefore(
                dib, backing, var_md, expr_md, loc_md, first_inst,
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
        let _ = used_syms.insert(unique.clone());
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
    let _ = prog_syms.insert(prog.id, (canon.clone(), String::new()));
    out.push((prog, canon, String::from(rc_sym)));
    for child in &prog.nested {
        collect_unit_tree(child, rc_sym, interner, used_syms, prog_syms, out);
    }
}

/// Appends subprogram, paragraph, global-variable, and local-variable DWARF specs for `prog`.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `canon_sym` - Canonical mangled LLVM function name of `prog`.
/// * `rc_sym` - Backing `RETURN-CODE` global symbol.
/// * `prog_syms` - Module-wide `(canon_sym, raw_alias)` map.
/// * `source_map` - [`SourceMap`] for line resolution.
/// * `interner` - [`SymbolInterner`] for identifier resolution.
/// * `subprograms` - Output [`DwarfSubprogramSpec`] vector.
/// * `global_variables` - Output [`DwarfGlobalVarSpec`] vector.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal HIR-to-DWARF collector."
)]
fn append_program_debug_specs(
    prog: &HirProgram,
    canon_sym: &str,
    rc_sym: &str,
    prog_syms: &BTreeMap<ProgramUnitId, (String, String)>,
    source_map: &SourceMap,
    interner: &SymbolInterner,
    subprograms: &mut Vec<DwarfSubprogramSpec>,
    global_variables: &mut Vec<DwarfGlobalVarSpec>,
) {
    let prog_display = interner.resolve_original(prog.name).unwrap_or(canon_sym);
    let prog_line = span_line_or_one(source_map, prog.span);

    let mut local_variables = vec![DwarfLocalVarSpec {
        name: String::from("RETURN-CODE"),
        storage_symbol: String::from(rc_sym),
        line: prog_line,
        byte_offset: 0,
        byte_size: 4,
        type_kind: DwarfDataTypeKind::SignedInteger,
    }];

    if let Ok(storage_plan) =
        build_program_storage_plan_with_owners(prog, canon_sym, prog_syms, source_map, interner)
    {
        for item in &prog.data_items {
            append_data_item_debug_spec(
                item,
                &storage_plan,
                source_map,
                interner,
                global_variables,
                &mut local_variables,
            );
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

/// Classifies a single named [`HirDataItem`] into either `global_variables` or `local_variables`.
///
/// # Arguments
///
/// * `item` - Resolved [`HirDataItem`].
/// * `storage_plan` - Program storage layout plan.
/// * `source_map` - [`SourceMap`] for line lookup.
/// * `interner` - [`SymbolInterner`] for item name lookup.
/// * `global_variables` - Output [`DwarfGlobalVarSpec`] list.
/// * `local_variables` - Output [`DwarfLocalVarSpec`] list.
fn append_data_item_debug_spec(
    item: &HirDataItem,
    storage_plan: &coblang_mlir::storage_init::ProgramStoragePlan,
    source_map: &SourceMap,
    interner: &SymbolInterner,
    global_variables: &mut Vec<DwarfGlobalVarSpec>,
    local_variables: &mut Vec<DwarfLocalVarSpec>,
) {
    let Some(sym_id) = item.name else {
        return;
    };
    let Ok(name_str) = interner.resolve_original(sym_id) else {
        return;
    };
    if name_str.eq_ignore_ascii_case("FILLER") {
        return;
    }
    let Some(Some(resolved)) = storage_plan.items.get(item.id.as_u32() as usize) else {
        return;
    };

    let line = span_line_or_one(source_map, item.span);
    let byte_offset = u64::from(resolved.base_byte_offset);
    let byte_size = u64::from(resolved.elem_byte_len.max(1));
    let type_kind = classify_hir_dwarf_type(&item.ty);

    match item.section {
        HirStorageSection::LocalStorage | HirStorageSection::Linkage => {
            local_variables.push(DwarfLocalVarSpec {
                name: String::from(name_str),
                storage_symbol: resolved.root_storage_sym.clone(),
                line,
                byte_offset,
                byte_size,
                type_kind,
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
        let _ = LLVMAddGlobal(raw_mod, i32_ty, c"__ext_decl_global".as_ptr());
        let _ = LLVMAddFunction(raw_mod, c"__ext_decl_fn".as_ptr(), fn_ty);
        if inject_unterminated_fn {
            let bad_fn = LLVMAddFunction(raw_mod, c"__broken_fn".as_ptr(), fn_ty);
            let _ = LLVMAppendBasicBlockInContext(ctx, bad_fn, c"unterminated".as_ptr());
        }
        OwnedLlvmModule::from_raw_parts(ctx, raw_mod)
    }
}
