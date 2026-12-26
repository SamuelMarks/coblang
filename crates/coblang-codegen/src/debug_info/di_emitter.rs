//! Cohesive `di_emitter` submodule for `debug_info`.

use super::type_trees::build_dwarf_type_tree;
use super::{
    DW_ATE_ADDRESS, DW_ATE_FLOAT, DW_ATE_SIGNED, DW_ATE_UNSIGNED, DW_ATE_UNSIGNED_CHAR,
    DebugLevel88Spec, DebugMemberSpec, DebugTypeTree, DwarfDataTypeKind, DwarfDecimalEncoding,
    DwarfGlobalVarSpec, DwarfLocalVarSpec, DwarfSubprogramSpec, ModuleDebugSpecCtx,
    ProgramDebugTreeCtx,
};
use crate::llvm_bridge::OwnedLlvmModule;
use coblang_common::{DataItemId, DebugInfoFormat, LevelNumber, ProgramUnitId, SourceSpan};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_dynload::{SymbolMangleStyle, mangle_program_symbol};
use coblang_hir::{
    Comp6Mode, HirConstValue, HirDataItem, HirProgram, HirStorageSection, HirType, NumericSignSpec,
    Signedness,
};
use coblang_mlir::storage_init::build_program_storage_plan_with_owners;
use coblang_mlir_ffi::llvm_c::analysis::{LLVMVerifierFailureAction, LLVMVerifyModule};
use coblang_mlir_ffi::llvm_c::core::{
    LLVMAddFunction, LLVMAddGlobal, LLVMAppendBasicBlockInContext, LLVMContextCreate,
    LLVMFunctionType, LLVMInt32TypeInContext, LLVMModuleCreateWithNameInContext,
};
use coblang_mlir_ffi::llvm_c::debuginfo::{
    LLVMDIBuilderCreateArrayType, LLVMDIBuilderCreateBasicType, LLVMDIBuilderCreateMemberType,
    LLVMDIBuilderCreateStructType, LLVMDIBuilderCreateTypedef, LLVMDIBuilderCreateUnionType,
    LLVMDIBuilderGetOrCreateSubrange, LLVMDIFlagZero,
};
use coblang_mlir_ffi::llvm_c::prelude::{LLVMDIBuilderRef, LLVMMetadataRef, LLVMModuleRef};
use std::collections::{BTreeMap, BTreeSet};
use std::ptr;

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
pub(super) unsafe fn build_group_struct_di_type(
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
pub(super) unsafe fn build_redefines_union_di_type(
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
pub(super) unsafe fn wrap_level_88_typedef(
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
pub(super) unsafe fn build_dwarf_type(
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
pub(super) unsafe fn verify_llvm_module_raw(raw_mod: LLVMModuleRef) -> Option<String> {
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
pub(super) fn alloc_unique_sym(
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
pub(super) fn collect_unit_tree<'a>(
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
pub(super) fn append_program_debug_specs(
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

impl<'a> ProgramDebugTreeCtx<'a> {
    /// Indexes Level-88 conditions, `REDEFINES` overlays, and `66 RENAMES` spans across `prog`.
    ///
    /// # Arguments
    ///
    /// * `prog` - Source [`HirProgram`].
    /// * `storage_plan` - Program storage layout plan.
    /// * `source_map` - [`SourceMap`].
    /// * `interner` - [`SymbolInterner`].
    pub(super) fn build(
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
pub(super) fn format_const_for_88(val: &HirConstValue, interner: &SymbolInterner) -> String {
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
pub(super) fn resolve_item_display_name(item: &HirDataItem, interner: &SymbolInterner) -> String {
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
pub(super) fn build_item_debug_type_tree(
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
pub(super) fn build_unarrayed_debug_type(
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
pub(super) fn alpha_primitive_tree(
    elem_bytes: u64,
    conditions_88: Vec<DebugLevel88Spec>,
) -> DebugTypeTree {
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
pub(super) fn build_group_struct_tree(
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
pub(super) fn append_renames_66_members(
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
pub(super) fn wrap_anchor_with_redefines(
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
pub(super) fn append_data_item_debug_spec(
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
pub(super) fn span_line_or_one(source_map: &SourceMap, span: SourceSpan) -> u32 {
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
