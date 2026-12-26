//! Cohesive `type_trees` submodule for `debug_info`.

use super::di_emitter::{
    alloc_unique_sym, append_program_debug_specs, build_dwarf_type, build_group_struct_di_type,
    build_redefines_union_di_type, collect_unit_tree, verify_llvm_module_raw,
    wrap_level_88_typedef,
};
use super::{
    DW_ATE_DECIMAL_FLOAT, DW_ATE_FLOAT, DW_ATE_SIGNED, DW_OP_DEREF, DW_OP_PLUS_UCONST,
    DebugInfoEmissionConfig, DebugLevel88Spec, DebugTypeTree, DiEmitEnv, DwarfCompileUnitSpec,
    DwarfDataTypeKind, DwarfDecimalEncoding, DwarfGlobalVarSpec, DwarfLocalVarSpec,
    DwarfSubprogramSpec, ModuleDebugSpecCtx, OwnedDiBuilder,
};
use crate::llvm_bridge::OwnedLlvmModule;
use coblang_common::{
    CoblangError, DebugInfoFormat, OptimizationLevel, ProgramUnitId, Result, TargetObjectFormat,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{HirModule, HirProgram};
use coblang_mlir_ffi::active_llvm_toolchain_version;
use coblang_mlir_ffi::llvm_c::LLVMModuleFlagBehavior;
use coblang_mlir_ffi::llvm_c::core::{
    LLVMAddModuleFlag, LLVMConstInt, LLVMGetFirstBasicBlock, LLVMGetFirstInstruction,
    LLVMGetMDKindIDInContext, LLVMGetModuleFlag, LLVMGetNamedFunctionWithLength,
    LLVMGetNamedGlobalWithLength, LLVMGetNextBasicBlock, LLVMGetNextInstruction,
    LLVMGlobalSetMetadata, LLVMInt32TypeInContext, LLVMIsDeclaration, LLVMValueAsMetadata,
};
use coblang_mlir_ffi::llvm_c::debuginfo::{
    LLVMCreateDIBuilder, LLVMDIBuilderCreateArrayType, LLVMDIBuilderCreateAutoVariable,
    LLVMDIBuilderCreateBasicType, LLVMDIBuilderCreateCompileUnit, LLVMDIBuilderCreateDebugLocation,
    LLVMDIBuilderCreateExpression, LLVMDIBuilderCreateFile, LLVMDIBuilderCreateFunction,
    LLVMDIBuilderCreateGlobalVariableExpression, LLVMDIBuilderCreateSubroutineType,
    LLVMDIBuilderCreateTypedef, LLVMDIBuilderFinalize, LLVMDIBuilderFinalizeSubprogram,
    LLVMDIBuilderGetOrCreateSubrange, LLVMDIBuilderInsertDbgValueRecordBefore,
    LLVMDIFlagPrototyped, LLVMDIFlagZero, LLVMDWARFEmissionKind, LLVMDWARFSourceLanguage,
    LLVMDebugMetadataVersion, LLVMDisposeDIBuilder, LLVMGetModuleDebugMetadataVersion,
    LLVMGetSubprogram, LLVMInstructionGetDebugLoc, LLVMInstructionSetDebugLoc, LLVMSetSubprogram,
};
use coblang_mlir_ffi::llvm_c::prelude::{
    LLVMContextRef, LLVMDIBuilderRef, LLVMMetadataRef, LLVMModuleRef, LLVMValueRef,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::ptr;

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
                triple: coblang_common::TargetTriple::from("<dwarf-verify>"),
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
                target_triple: coblang_common::TargetTriple::from(config.target_triple.clone()),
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
pub(super) unsafe fn populate_di_builder_metadata(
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
pub(super) unsafe fn ensure_codeview_module_flags(ctx: LLVMContextRef, raw_mod: LLVMModuleRef) {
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
pub(super) unsafe fn ensure_dwarf_module_flags(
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
pub(super) unsafe fn ensure_debug_info_version_flag(ctx: LLVMContextRef, raw_mod: LLVMModuleRef) {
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
pub(super) unsafe fn emit_global_variable_expr(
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
pub(super) unsafe fn emit_subprogram_and_locals(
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
pub(super) unsafe fn emit_local_variable(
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
pub(super) unsafe fn annotate_function_instructions(
    fn_val: LLVMValueRef,
    default_loc: LLVMMetadataRef,
) {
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
pub(super) unsafe fn build_cobol_subroutine_type(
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
pub(super) unsafe fn build_dwarf_type_tree(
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
pub(super) unsafe fn build_primitive_tree_type(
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
pub(super) unsafe fn build_occurs_array_tree_type(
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
