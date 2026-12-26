//! Cohesive `slab_planner` submodule for `storage_init`.

use super::value_encoder::{collect_item_or_group_init_entries, encode_const_for_program};
use super::{
    MAX_INLINE_INIT_IMAGE_BYTES, MIN_UNIFORM_FILL_BSS_BYTES, ProgramStoragePlan,
    ResolvedItemStorage, RootBackingKind, RootInitStrategy, RootStorageRecord,
    adjust_host_encoded_native_scalar,
};
use coblang_common::{DataItemId, LevelNumber, ProgramUnitId, Result};
use coblang_decimal::{FixedDecimal, OverpunchDialect, PackedSignPolicy};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    DataCategory, HirConstValue, HirDataItem, HirExternalCaseMode, HirOccursDim, HirProgram,
    HirProgramFormatting, HirSignConvention, HirStorageSection, HirType,
};
use coblang_pic::{
    DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc, MoveSource, execute_move,
};
use coblang_rt_core::desc_codec::{DecodedInitPlan, RuntimeFieldSpec, encode_init_plan};
use std::collections::BTreeMap;

impl RootInitStrategy {
    /// Returns the inline byte slice for [`Self::StaticImage`], or `&[]` for `.bss`-backed strategies.
    #[must_use]
    pub const fn static_image_slice(&self) -> &[u8] {
        match self {
            Self::StaticImage(bytes) => bytes.as_slice(),
            Self::UniformFillBss { .. } | Self::DeferredBss { .. } => &[],
        }
    }
}

/// Builds a [`RuntimeFieldSpec`] for `ty` under `fmt`.
///
/// # Arguments
///
/// * `ty` - HIR storage type.
/// * `fmt` - Program-level formatting conventions.
#[must_use]
pub const fn make_runtime_field_spec(ty: HirType, fmt: HirProgramFormatting) -> RuntimeFieldSpec {
    let (overpunch, packed_sign_rule) = match fmt.sign_convention {
        HirSignConvention::AsciiGnu => (OverpunchDialect::AsciiGnu, PackedSignPolicy::Gnu),
        HirSignConvention::EbcdicOverpunch => {
            (OverpunchDialect::Cobol85Standard, PackedSignPolicy::Gnu)
        }
        HirSignConvention::IbmMainframe => {
            (OverpunchDialect::Cobol85Standard, PackedSignPolicy::Ibm)
        }
        HirSignConvention::MicroFocus => (OverpunchDialect::MicroFocus, PackedSignPolicy::Gnu),
        HirSignConvention::EbcdicNative => (OverpunchDialect::EbcdicIbm, PackedSignPolicy::Ibm),
    };
    RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty,
            overpunch,
            decimal_char: fmt.decimal_char,
            currency_symbol: fmt.currency_symbol,
            display_style: fmt.display_style,
        },
        packed_sign_rule,
    }
}

/// Resolves the single-element storage byte size of `item`, honoring `4`-byte `ILP32` (`wasm32-*`)
/// vs `8`-byte `LP64`/`LLP64` sizing on `Pointer`, `ProgramPointer`, `Index`, and `ObjectRef` items.
///
/// # Arguments
///
/// * `item` - Resolved [`HirDataItem`].
#[must_use]
pub fn resolved_item_elem_byte_size(item: &HirDataItem) -> u32 {
    if matches!(
        item.ty,
        HirType::Pointer | HirType::ProgramPointer | HirType::Index | HirType::ObjectRef { .. }
    ) {
        let stride = item
            .dimensions
            .last()
            .map_or(item.total_byte_size, |d| d.element_byte_stride);
        return if stride == 4 { 4 } else { 8 };
    }
    item.ty.static_byte_size().max(1)
}

/// Returns the required ABI byte alignment (`1..=16`) for a resolved [`HirDataItem`].
///
/// # Arguments
///
/// * `item` - Resolved [`HirDataItem`].
#[must_use]
pub(super) fn required_item_alignment(item: &HirDataItem) -> u32 {
    if matches!(
        item.ty,
        HirType::Pointer | HirType::ProgramPointer | HirType::Index | HirType::ObjectRef { .. }
    ) {
        return resolved_item_elem_byte_size(item);
    }
    required_type_alignment(&item.ty)
}

/// Returns the required ABI byte alignment (`1..=16`) for any [`HirType`].
///
/// # Arguments
///
/// * `ty` - HIR type whose storage alignment is queried.
#[must_use]
pub const fn required_type_alignment(ty: &HirType) -> u32 {
    match ty {
        HirType::Alphabetic { .. }
        | HirType::Alphanumeric { .. }
        | HirType::AlphanumericEdited { .. }
        | HirType::ZonedDecimal { .. }
        | HirType::PackedDecimal { .. }
        | HirType::NumericEdited { .. }
        | HirType::Group { .. }
        | HirType::Utf8 { .. }
        | HirType::Utf8Chars { .. }
        | HirType::Bit { .. } => 1,
        HirType::BinaryInt { byte_width, .. } => match *byte_width {
            1 => 1,
            2 => 2,
            3..=4 => 4,
            5..=8 => 8,
            _ => 16,
        },
        HirType::FloatBinary { width } => match width {
            coblang_hir::FloatBinaryWidth::Bits32 => 4,
            coblang_hir::FloatBinaryWidth::Bits64 => 8,
            coblang_hir::FloatBinaryWidth::Bits128 => 16,
        },
        HirType::FloatDecimal { width } => match width {
            coblang_hir::FloatDecimalWidth::Decimal64 => 8,
            coblang_hir::FloatDecimalWidth::Decimal128 => 16,
        },
        HirType::Pointer | HirType::ProgramPointer | HirType::Index | HirType::ObjectRef { .. } => {
            8
        }
        HirType::National { .. } | HirType::NationalEdited { .. } => 2,
    }
}

/// Builds the complete [`ProgramStoragePlan`] for `prog`, computing all root `01`/`77` initial byte buffers.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `prog_sym` - Mangled program symbol prefix.
/// * `source_map` - Source map for diagnostics.
/// * `interner` - Symbol interner for literal text resolution.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if pre-encoding an initial `VALUE` buffer fails.
pub fn build_program_storage_plan(
    prog: &HirProgram,
    prog_sym: &str,
    source_map: &SourceMap,
    interner: &SymbolInterner,
) -> Result<ProgramStoragePlan> {
    build_program_storage_plan_with_owners(prog, prog_sym, &BTreeMap::new(), source_map, interner)
}

/// Builds the complete [`ProgramStoragePlan`] for `prog`, resolving enclosing `IS GLOBAL` ancestor symbols via `program_symbols`.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `prog_sym` - Mangled program symbol prefix.
/// * `program_symbols` - Module-wide `(canon_sym, raw_alias)` map keyed by [`ProgramUnitId`].
/// * `source_map` - Source map for diagnostics.
/// * `interner` - Symbol interner for literal text resolution.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if pre-encoding an initial `VALUE` buffer fails.
pub fn build_program_storage_plan_with_owners(
    prog: &HirProgram,
    prog_sym: &str,
    program_symbols: &BTreeMap<ProgramUnitId, (String, String)>,
    source_map: &SourceMap,
    interner: &SymbolInterner,
) -> Result<ProgramStoragePlan> {
    let is_udf = is_udf_unit_in_source(prog, source_map);
    let mut plan = ProgramStoragePlan {
        roots: Vec::new(),
        items: vec![None; prog.data_items.len()],
    };
    let mut root_idx_by_id: BTreeMap<DataItemId, usize> = BTreeMap::new();

    for item in &prog.data_items {
        let is_backed_special = item.section == HirStorageSection::SpecialRegister
            && !matches!(
                item.name.and_then(|s| interner.resolve_canonical(s).ok()),
                Some(
                    "RETURN-CODE"
                        | "WHEN-COMPILED"
                        | "XML-CODE"
                        | "XML-INFORMATION"
                        | "XML-EVENT"
                        | "XML-TEXT"
                        | "XML-NTEXT"
                        | "XML-NAMESPACE"
                        | "XML-NNAMESPACE"
                        | "XML-NAMESPACE-PREFIX"
                        | "XML-NNAMESPACE-PREFIX"
                        | "JSON-CODE"
                        | "JSON-STATUS"
                )
            );
        if matches!(
            item.level,
            LevelNumber::Condition88 | LevelNumber::Constant78
        ) || (matches!(
            item.section,
            HirStorageSection::SpecialRegister | HirStorageSection::CompileTimeConstant
        ) && !is_backed_special)
        {
            continue;
        }
        let align = required_item_alignment(item);

        let root_id = resolve_primary_root_id(item, &prog.data_items);
        let root_sec = prog
            .data_items
            .get(root_id.as_u32() as usize)
            .map_or(item.section, |ri| ri.section);
        let root_sym = match root_sec {
            HirStorageSection::InheritedGlobal {
                owner_unit,
                owner_root,
            } => {
                let owner_sym = program_symbols
                    .get(&owner_unit)
                    .map_or(prog_sym, |(s, _)| s.as_str());
                format!("__cobol_ws_{owner_sym}_{}", owner_root.as_u32())
            }
            _ => format!("__cobol_ws_{prog_sym}_{}", root_id.as_u32()),
        };
        let elem_len = resolved_item_elem_byte_size(item);
        let item_off = item.byte_offset.as_u32();
        let fd_min_root_len = match root_sec {
            HirStorageSection::FileSection(fc_id) => prog
                .files
                .iter()
                .find(|f| f.id == fc_id)
                .map_or(1, |f| f.max_record_bytes.max(1)),
            _ => 1,
        };
        let req_root_len = item_off
            .saturating_add(item.total_byte_size.max(elem_len))
            .max(fd_min_root_len);

        let r_idx = upsert_storage_root(
            item,
            (root_id, root_sec, &root_sym, is_udf),
            (align, req_root_len, item_off),
            prog,
            interner,
            &mut plan,
            &mut root_idx_by_id,
        )?;

        let _ignored = plan.items.get_mut(item.id.as_u32() as usize).map(|slot| {
            *slot = Some(ResolvedItemStorage {
                root_storage_sym: root_sym,
                root_id,
                root_idx: r_idx,
                base_byte_offset: item_off,
                elem_byte_len: elem_len,
                field_spec: make_runtime_field_spec(item.ty.clone(), prog.formatting),
            });
        });
    }

    populate_initial_root_images(&mut plan, prog, interner)?;
    Ok(plan)
}

/// Classifies `root_sec` into `(RootBackingKind, Option<external_name>)`.
///
/// # Arguments
///
/// * `root_sec` - Root [`HirStorageSection`].
/// * `files` - Program file connectors (used to detect `FD ... EXTERNAL`).
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if external symbol resolution fails in `interner`.
pub(super) fn resolve_root_backing(
    root_sec: HirStorageSection,
    files: &[coblang_hir::HirFileConnector],
    interner: &SymbolInterner,
) -> Result<(RootBackingKind, Option<String>)> {
    match root_sec {
        HirStorageSection::BasedStorage | HirStorageSection::Linkage => {
            Ok((RootBackingKind::IndirectBasePointer, None))
        }
        HirStorageSection::InheritedGlobal { .. } => {
            Ok((RootBackingKind::InheritedGlobalBuffer, None))
        }
        HirStorageSection::ExternalWorkingStorage {
            external_name,
            case_mode,
        } => {
            let res = match case_mode {
                HirExternalCaseMode::CanonicalUpper => interner.resolve_canonical(external_name),
                HirExternalCaseMode::ExactAlias => interner.resolve_original(external_name),
            };
            res.map(|resolved| {
                (
                    RootBackingKind::ExternalPointer,
                    Some(String::from(resolved)),
                )
            })
        }
        HirStorageSection::FileSection(fc_id) => {
            if let Some(coblang_hir::HirConnectorSharing::External { external_name }) =
                files.iter().find(|f| f.id == fc_id).map(|f| &f.sharing)
            {
                Ok((
                    RootBackingKind::ExternalPointer,
                    Some(format!("__FD_{external_name}")),
                ))
            } else {
                Ok((RootBackingKind::DirectBuffer, None))
            }
        }
        _ => Ok((RootBackingKind::DirectBuffer, None)),
    }
}

/// Inserts or expands the [`RootStorageRecord`] for `root_id`, returning its index in `plan.roots`.
///
/// # Arguments
///
/// * `item` - Current [`HirDataItem`].
/// * `root_meta` - `(root_id, root_sec, root_sym, is_udf)` tuple.
/// * `sizing` - `(align, req_root_len, item_off)` tuple.
/// * `prog` - Source [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `plan` - Mutable [`ProgramStoragePlan`].
/// * `root_idx_by_id` - Map from `DataItemId` to index in `plan.roots`.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if root backing symbol resolution fails.
pub(super) fn upsert_storage_root(
    item: &HirDataItem,
    root_meta: (DataItemId, HirStorageSection, &str, bool),
    sizing: (u32, u32, u32),
    prog: &HirProgram,
    interner: &SymbolInterner,
    plan: &mut ProgramStoragePlan,
    root_idx_by_id: &mut BTreeMap<DataItemId, usize>,
) -> Result<usize> {
    let (root_id, root_sec, root_sym, is_udf) = root_meta;
    let (align, req_root_len, item_off) = sizing;
    if let Some(&r_idx) = root_idx_by_id.get(&root_id) {
        for existing in plan.roots.iter_mut().skip(r_idx).take(1) {
            existing.alignment = existing.alignment.max(align);
            existing.byte_size = existing.byte_size.max(req_root_len.max(1));
            if matches!(item.ty, HirType::Pointer | HirType::ProgramPointer)
                && !is_item_under_redefines(item, None, &prog.data_items)
            {
                collect_pointer_leaf_offsets(
                    item_off,
                    &item.dimensions,
                    &mut existing.pointer_zero_offsets,
                );
            }
        }
        Ok(r_idx)
    } else {
        let r_idx = plan.roots.len();
        let _ignored = root_idx_by_id.insert(root_id, r_idx);
        let is_rec_local = root_sec == HirStorageSection::LocalStorage
            && prog.recursivity == coblang_hir::HirRecursivity::Recursive
            && prog.nested.is_empty();
        let is_prog_returning_linkage = !is_udf
            && root_sec == HirStorageSection::Linkage
            && prog.returning_item.is_some_and(|ret_id| {
                prog.data_items
                    .get(ret_id.as_u32() as usize)
                    .is_some_and(|ri| resolve_primary_root_id(ri, &prog.data_items) == root_id)
            })
            && !prog.using_params.iter().any(|up| {
                prog.data_items
                    .get(up.item.as_u32() as usize)
                    .is_some_and(|ui| resolve_primary_root_id(ui, &prog.data_items) == root_id)
            });
        let backing_res = if is_rec_local {
            Ok((RootBackingKind::IndirectBasePointer, None))
        } else if is_prog_returning_linkage {
            Ok((RootBackingKind::DirectBuffer, None))
        } else {
            resolve_root_backing(root_sec, &prog.files, interner)
        };
        backing_res.map(|(backing, external_name)| {
            let mut pointer_zero_offsets = Vec::new();
            if matches!(item.ty, HirType::Pointer | HirType::ProgramPointer) {
                collect_pointer_leaf_offsets(item_off, &item.dimensions, &mut pointer_zero_offsets);
            }
            plan.roots.push(RootStorageRecord {
                sym_name: String::from(root_sym),
                root_id,
                backing,
                external_name,
                alignment: align,
                byte_size: req_root_len.max(1),
                pointer_zero_offsets,
                init: RootInitStrategy::StaticImage(Vec::new()),
            });
            r_idx
        })
    }
}

/// Returns `true` when `prog.span` in `source_map` begins a `FUNCTION-ID` unit rather than a `PROGRAM-ID` unit.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `source_map` - Compilation [`SourceMap`].
pub(super) fn is_udf_unit_in_source(prog: &HirProgram, source_map: &SourceMap) -> bool {
    let Ok(file) = source_map.get_file(prog.span.file_id) else {
        return false;
    };
    let start = prog.span.start.as_u32() as usize;
    let end = (prog
        .span
        .start
        .as_u32()
        .saturating_add(prog.span.len.as_u32()) as usize)
        .min(file.content().len());
    let Some(slice) = file.content().get(start..end) else {
        return false;
    };
    let head = slice.get(..slice.len().min(512)).unwrap_or(slice);
    let upper = head.to_ascii_uppercase();
    match (upper.find("FUNCTION-ID"), upper.find("PROGRAM-ID")) {
        (Some(f_pos), Some(p_pos)) => f_pos < p_pos,
        (Some(_), None) => true,
        _ => false,
    }
}

/// Walks `parent` and root-level `redefines` chains to find the primary root `01` / `77` [`DataItemId`].
///
/// # Arguments
///
/// * `item` - Starting [`HirDataItem`].
/// * `all_items` - Program data items slice.
pub(super) fn resolve_primary_root_id(item: &HirDataItem, all_items: &[HirDataItem]) -> DataItemId {
    let mut cur = item;
    for _ in 0..all_items.len() {
        if let Some(parent_item) = cur
            .parent
            .and_then(|pid| all_items.get(pid.as_u32() as usize))
        {
            cur = parent_item;
        } else if let Some(redef_item) = cur
            .redefines
            .and_then(|rid| all_items.get(rid.as_u32() as usize))
        {
            cur = redef_item;
        } else {
            break;
        }
    }
    cur.id
}

/// Returns `true` if `item` or any ancestor up to `stop_parent` (exclusive) bears `REDEFINES` or `66 RENAMES`.
///
/// # Arguments
///
/// * `item` - Candidate item.
/// * `stop_parent` - Optional ancestor boundary (`None` checks all the way to root).
/// * `all_items` - Program data items slice.
#[must_use]
pub fn is_item_under_redefines(
    item: &HirDataItem,
    stop_parent: Option<DataItemId>,
    all_items: &[HirDataItem],
) -> bool {
    if matches!(item.level, LevelNumber::Renames66) {
        return true;
    }
    let mut cur = item;
    let mut guard = 0_usize;
    while guard < all_items.len() {
        guard += 1;
        if Some(cur.id) == stop_parent {
            return false;
        }
        if cur.redefines.is_some() {
            return true;
        }
        let Some(pid) = cur.parent else {
            return false;
        };
        if Some(pid) == stop_parent {
            return false;
        }
        let Some(p_item) = all_items.get(pid.as_u32() as usize) else {
            return false;
        };
        cur = p_item;
    }
    false
}

/// Allocates the initial `StaticImage` or `DeferredBss` backing strategies for every root in `plan`.
///
/// # Arguments
///
/// * `plan` - Mutable storage plan.
/// * `prog` - Source HIR program.
/// * `interner` - Symbol interner for literal text resolution.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if deferred `.bss` startup plan encoding fails.
pub(super) fn allocate_blank_root_images(
    plan: &mut ProgramStoragePlan,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<()> {
    let ws_fill = prog.formatting.default_byte.unwrap_or(0);
    for root in &mut plan.roots {
        if root.backing == RootBackingKind::InheritedGlobalBuffer {
            continue;
        }
        if matches!(
            root.backing,
            RootBackingKind::DirectBuffer | RootBackingKind::IndirectBasePointer
        ) && root.byte_size > MAX_INLINE_INIT_IMAGE_BYTES
        {
            if root.backing == RootBackingKind::DirectBuffer
                && let Some(fill_byte) = try_classify_large_uniform_root_fill(
                    root.root_id,
                    root.byte_size,
                    prog,
                    interner,
                )?
            {
                root.init = RootInitStrategy::UniformFillBss {
                    byte_size: root.byte_size,
                    fill_byte,
                };
                continue;
            }
            let plan_bytes =
                build_root_startup_init_plan(root.root_id, root.backing, prog, interner)?;
            root.init = RootInitStrategy::DeferredBss {
                byte_size: root.byte_size,
                plan_bytes,
            };
        } else {
            let bg = match root.backing {
                RootBackingKind::DirectBuffer => ws_fill,
                RootBackingKind::InheritedGlobalBuffer
                | RootBackingKind::IndirectBasePointer
                | RootBackingKind::ExternalPointer => 0,
            };
            root.init = RootInitStrategy::StaticImage(vec![bg; root.byte_size as usize]);
        }
    }
    Ok(())
}

/// Populates compile-time initial byte images (or deferred startup `.bss` plans) for `plan.roots`.
///
/// # Arguments
///
/// * `plan` - Mutable storage plan.
/// * `prog` - Source HIR program.
/// * `interner` - Symbol interner for literal text resolution.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if initial `VALUE` literal encoding or symbol lookup fails.
pub(super) fn populate_initial_root_images(
    plan: &mut ProgramStoragePlan,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<()> {
    allocate_blank_root_images(plan, prog, interner)?;
    apply_default_category_root_images(plan, prog);

    // Pass 2: apply explicit `VALUE` clauses in declaration order on StaticImage roots.
    for item in &prog.data_items {
        if matches!(
            item.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) || is_item_blocked_by_redefines_for_init(item, prog)
        {
            continue;
        }
        let Some(loc) = plan
            .items
            .get(item.id.as_u32() as usize)
            .and_then(Option::as_ref)
        else {
            continue;
        };
        let Some(RootStorageRecord {
            init: RootInitStrategy::StaticImage(init_bytes),
            ..
        }) = plan.roots.get_mut(loc.root_idx)
        else {
            continue;
        };
        if let Some(multi) = prog.table_init_values.get(&item.id) {
            let mut flat_idx = 0_usize;
            apply_across_dims(
                init_bytes,
                loc.base_byte_offset as usize,
                loc.elem_byte_len as usize,
                &item.dimensions,
                |slice| {
                    if let Some(v) = multi.get(flat_idx) {
                        encode_const_for_program(v, slice, &loc.field_spec.desc, prog, interner)?;
                    }
                    flat_idx = flat_idx.saturating_add(1);
                    Ok(())
                },
            )?;
            continue;
        }
        let Some(val) = &item.initial_value else {
            continue;
        };
        apply_across_dims(
            init_bytes,
            loc.base_byte_offset as usize,
            loc.elem_byte_len as usize,
            &item.dimensions,
            |slice| encode_const_for_program(val, slice, &loc.field_spec.desc, prog, interner),
        )?;
    }
    promote_uniform_static_images_to_bss(plan);
    Ok(())
}

/// Checks whether `item` is excluded from static `VALUE` initialization due to `REDEFINES`
/// (allowing `COMMUNICATION SECTION` `01` record overlays of a `CD` root unless nested under an inner `REDEFINES`).
///
/// # Arguments
///
/// * `item` - Candidate [`HirDataItem`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub(super) fn is_item_blocked_by_redefines_for_init(item: &HirDataItem, prog: &HirProgram) -> bool {
    let mut top = item;
    while let Some(pid) = top.parent {
        let Some(p) = prog.data_items.get(pid.as_u32() as usize) else {
            break;
        };
        top = p;
    }
    if let Some(red_base) = top.redefines
        && prog.comm_cds.iter().any(|c| c.cd_item == red_base)
    {
        return is_item_under_redefines(item, Some(top.id), &prog.data_items);
    }
    is_item_under_redefines(item, None, &prog.data_items)
}

/// Converts any [`RootBackingKind::DirectBuffer`] [`RootInitStrategy::StaticImage`] exceeding
/// [`MIN_UNIFORM_FILL_BSS_BYTES`] whose bytes are 100% identical into [`RootInitStrategy::UniformFillBss`].
///
/// # Arguments
///
/// * `plan` - Mutable [`ProgramStoragePlan`] updated in place.
pub(super) fn promote_uniform_static_images_to_bss(plan: &mut ProgramStoragePlan) {
    let min_len = MIN_UNIFORM_FILL_BSS_BYTES as usize;
    for root in &mut plan.roots {
        if root.backing != RootBackingKind::DirectBuffer {
            continue;
        }
        let uniform_opt = match &root.init {
            RootInitStrategy::StaticImage(bytes) if bytes.len() > min_len => bytes
                .first()
                .copied()
                .filter(|&b0| coblang_pic::is_all_byte_16(bytes, b0)),
            _ => None,
        };
        if let Some(fill_byte) = uniform_opt {
            root.init = RootInitStrategy::UniformFillBss {
                byte_size: root.byte_size,
                fill_byte,
            };
        }
    }
}

/// Checks in $O(\text{items})$ time whether a `> 64 KiB` direct root (`root_id`) initializes every byte
///
/// in `0..root_byte_size` to a single uniform byte (e.g., `01 WS-TBL. 05 R OCCURS 50000 PIC X(80) VALUE SPACES.`),
/// avoiding materializing tens of thousands of `RuntimeInitEntry` descriptors in `.rodata`.
///
/// # Arguments
///
/// * `root_id` - Primary root `DataItemId`.
/// * `root_byte_size` - Total byte size of the root allocation.
/// * `prog` - Source [`HirProgram`].
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if encoding an item's `VALUE` clause fails.
pub(super) fn try_classify_large_uniform_root_fill(
    root_id: DataItemId,
    root_byte_size: u32,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Option<u8>> {
    let ws_fill = prog.formatting.default_byte.unwrap_or(0);
    let mut uniform_byte: Option<u8> = None;
    let mut covered_bytes: u64 = 0;

    for item in &prog.data_items {
        if matches!(
            item.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) || resolve_primary_root_id(item, &prog.data_items) != root_id
        {
            continue;
        }
        if item.redefines.is_some() || prog.table_init_values.contains_key(&item.id) {
            return Ok(None);
        }
        if matches!(item.ty, HirType::Group { .. }) {
            if item.initial_value.is_some() {
                return Ok(None);
            }
            continue;
        }
        let elem_len = resolved_item_elem_byte_size(item);
        if elem_len > MAX_INLINE_INIT_IMAGE_BYTES {
            if item.initial_value.is_some()
                && !matches!(
                    item.initial_value,
                    Some(HirConstValue::Figurative(coblang_hir::HirFigurative::Space))
                )
            {
                return Ok(None);
            }
            let spec = make_runtime_field_spec(item.ty.clone(), prog.formatting);
            if !matches!(
                spec.desc.category(),
                DataCategory::Alphabetic | DataCategory::Alphanumeric
            ) {
                return Ok(None);
            }
            let b = spec.desc.overpunch.space_byte();
            if uniform_byte.is_some_and(|prev| prev != b) {
                return Ok(None);
            }
            uniform_byte = Some(b);
        } else {
            let spec = make_runtime_field_spec(item.ty.clone(), prog.formatting);
            let mut sample = vec![ws_fill; elem_len as usize];
            if prog.formatting.default_byte.is_none()
                || matches!(
                    item.ty,
                    HirType::Pointer | HirType::ProgramPointer | HirType::Index
                )
            {
                encode_default_category_bytes_for_endian(
                    &mut sample,
                    &spec.desc,
                    prog.formatting.target_endianness,
                );
            }
            if let Some(val) = &item.initial_value {
                encode_const_for_program(val, &mut sample, &spec.desc, prog, interner)?;
            }
            let b0 = sample.first().copied().unwrap_or(ws_fill);
            if !sample.iter().all(|&b| b == b0) || uniform_byte.is_some_and(|prev| prev != b0) {
                return Ok(None);
            }
            uniform_byte = Some(b0);
        }
        let occ_count = item
            .dimensions
            .iter()
            .fold(1_u64, |acc, d| acc.saturating_mul(u64::from(d.max.max(1))));
        covered_bytes = covered_bytes.saturating_add(u64::from(elem_len).saturating_mul(occ_count));
    }

    Ok(uniform_byte.filter(|&b| b == ws_fill || covered_bytes == u64::from(root_byte_size)))
}

/// Applies default category byte initialization to primary elementary items on `StaticImage` roots.
///
/// # Arguments
///
/// * `plan` - Mutable storage plan.
/// * `prog` - Source [`HirProgram`].
pub(super) fn apply_default_category_root_images(plan: &mut ProgramStoragePlan, prog: &HirProgram) {
    for item in &prog.data_items {
        if matches!(
            item.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) || matches!(item.ty, HirType::Group { .. })
            || is_item_under_redefines(item, None, &prog.data_items)
        {
            continue;
        }
        let Some(loc) = plan
            .items
            .get(item.id.as_u32() as usize)
            .and_then(Option::as_ref)
        else {
            continue;
        };
        let Some(RootStorageRecord {
            backing,
            init: RootInitStrategy::StaticImage(init_bytes),
            ..
        }) = plan.roots.get_mut(loc.root_idx)
        else {
            continue;
        };
        let default_byte_opt = (*backing == RootBackingKind::DirectBuffer)
            .then_some(prog.formatting.default_byte)
            .flatten();
        if let Some(fb) = default_byte_opt {
            if matches!(item.ty, HirType::Index) {
                let fill_val = i64::from(i32::from_be_bytes([fb; 4]));
                let target_end = prog.formatting.target_endianness;
                let _ignored = apply_across_dims(
                    init_bytes,
                    loc.base_byte_offset as usize,
                    loc.elem_byte_len as usize,
                    &item.dimensions,
                    |slice| {
                        encode_target_index_bytes(fill_val, slice, target_end);
                        Ok(())
                    },
                );
                continue;
            }
            if !matches!(item.ty, HirType::Pointer | HirType::ProgramPointer) {
                continue;
            }
        }
        let target_end = prog.formatting.target_endianness;
        let _ignored = apply_across_dims(
            init_bytes,
            loc.base_byte_offset as usize,
            loc.elem_byte_len as usize,
            &item.dimensions,
            |slice| {
                encode_default_category_bytes_for_endian(slice, &loc.field_spec.desc, target_end);
                Ok(())
            },
        );
    }
}

/// Builds a startup [`DecodedInitPlan`] (`IncludeFiller`, `RestoreValue`) for a large `.bss` root `01`/`77` item.
///
/// # Arguments
///
/// * `root_id` - Primary root `DataItemId`.
/// * `backing` - Root storage backing kind.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if subordinate `VALUE` encoding fails.
pub(super) fn build_root_startup_init_plan(
    root_id: DataItemId,
    backing: RootBackingKind,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let mut entries = Vec::new();
    let idx = root_id.as_u32() as usize;
    let default_mode = match (backing, prog.formatting.default_byte) {
        (RootBackingKind::DirectBuffer, Some(fb)) => DefaultInitMode::DefaultByteUnvalued(fb),
        _ => DefaultInitMode::IncludePointersAndBit,
    };
    prog.data_items
        .get(idx..=idx)
        .unwrap_or(&[])
        .iter()
        .try_for_each(|base_item| {
            collect_item_or_group_init_entries(base_item, &[], prog, interner, &mut entries)
        })
        .map(|()| {
            encode_init_plan(&DecodedInitPlan {
                filler_policy: FillerPolicy::IncludeFiller,
                to_value_mask: InitCategoryMask::ALL,
                default_mode,
                entries,
            })
        })
}

/// Appends the byte offsets of every 8-byte pointer element across `dims` into `out`.
///
/// # Arguments
///
/// * `base_off` - Base byte offset of element `(1, 1, ...)`.
/// * `dims` - Outer-to-inner fixed/maximum `OCCURS` dimensions.
/// * `out` - Output vector receiving 8-byte pointer slot offsets.
pub(super) fn collect_pointer_leaf_offsets(
    base_off: u32,
    dims: &[HirOccursDim],
    out: &mut Vec<u32>,
) {
    let Some((first, rest)) = dims.split_first() else {
        out.push(base_off);
        return;
    };
    let max_n = first.max.min(65_536);
    for idx in 0..max_n {
        let off = base_off.saturating_add(idx.saturating_mul(first.element_byte_stride));
        collect_pointer_leaf_offsets(off, rest, out);
    }
}

/// Invokes `writer` on every multi-dimensional element slice described by `dims`.
///
/// # Arguments
///
/// * `buf` - Root byte buffer.
/// * `base_off` - Starting byte offset.
/// * `elem_len` - Single-element byte length.
/// * `dims` - Dimension table.
/// * `writer` - Element encoder callback.
///
/// # Errors
///
/// Propagates any [`coblang_common::CoblangError`] returned by `writer`.
pub(super) fn apply_across_dims<F>(
    buf: &mut [u8],
    base_off: usize,
    elem_len: usize,
    dims: &[HirOccursDim],
    mut writer: F,
) -> Result<()>
where
    F: FnMut(&mut [u8]) -> Result<()>,
{
    apply_across_dims_ref(buf, base_off, elem_len, dims, &mut writer)
}

/// Recursive helper borrowing `writer` across nested `OCCURS` dimensions.
///
/// # Arguments
///
/// * `buf` - Root byte buffer.
/// * `base_off` - Current byte offset.
/// * `elem_len` - Leaf byte length.
/// * `dims` - Remaining dimensions.
/// * `writer` - Borrowed element encoder callback.
///
/// # Errors
///
/// Propagates any [`coblang_common::CoblangError`] returned by `writer`.
pub(super) fn apply_across_dims_ref<F>(
    buf: &mut [u8],
    base_off: usize,
    elem_len: usize,
    dims: &[HirOccursDim],
    writer: &mut F,
) -> Result<()>
where
    F: FnMut(&mut [u8]) -> Result<()>,
{
    if let Some((first, rest)) = dims.split_first() {
        let count = first.max.clamp(1, 65_536) as usize;
        let stride = first.element_byte_stride as usize;
        (0..count).try_for_each(|idx| {
            let sub_off = base_off.saturating_add(idx.saturating_mul(stride));
            apply_across_dims_ref(buf, sub_off, elem_len, rest, writer)
        })
    } else {
        let end = base_off.saturating_add(elem_len);
        buf.get_mut(base_off..end).map_or(Ok(()), writer)
    }
}

/// Encodes a signed 64-bit `INDEX` scalar into `slice` (`4`-byte `ILP32` or `8`-byte `LP64`) in `target_endianness`.
///
/// # Arguments
///
/// * `val` - Logical 1-based index value (`1` by default).
/// * `slice` - Destination `4`-byte or `8`-byte element storage slice.
/// * `target_endianness` - Target CPU native byte order.
pub(super) fn encode_target_index_bytes(
    val: i64,
    slice: &mut [u8],
    target_endianness: coblang_common::TargetEndianness,
) {
    if slice.len() == 4 {
        let [b0, b1, b2, b3, ..] = val.to_le_bytes();
        let v32 = i32::from_le_bytes([b0, b1, b2, b3]);
        let bytes4 = if target_endianness.is_big_endian() {
            v32.to_be_bytes()
        } else {
            v32.to_le_bytes()
        };
        slice.copy_from_slice(&bytes4);
    } else {
        let bytes8 = if target_endianness.is_big_endian() {
            val.to_be_bytes()
        } else {
            val.to_le_bytes()
        };
        for (d, s) in slice.iter_mut().zip(bytes8) {
            *d = s;
        }
    }
}

/// Writes default Working-Storage bytes (`SPACE` for alpha/edited, `0` for numeric, `1` for index, `0x00` for pointer) into `slice`.
///
/// # Arguments
///
/// * `slice` - Target element storage slice.
/// * `desc` - Field descriptor.
/// * `target_endianness` - Target CPU native byte order.
pub(super) fn encode_default_category_bytes_for_endian(
    slice: &mut [u8],
    desc: &MoveFieldDesc,
    target_endianness: coblang_common::TargetEndianness,
) {
    if crate::lower_m17::encode_default_m17_category_bytes(slice, desc) {
        return;
    }
    match desc.category() {
        DataCategory::Alphabetic
        | DataCategory::Alphanumeric
        | DataCategory::AlphanumericEdited
        | DataCategory::Group => {
            slice.fill(desc.overpunch.space_byte());
        }
        DataCategory::Numeric | DataCategory::NumericEdited => {
            let _ignored = execute_move(MoveSource::Decimal(FixedDecimal::ZERO), slice, desc);
            adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
        }
        DataCategory::Index => {
            encode_target_index_bytes(1, slice, target_endianness);
        }
        _ => {
            slice.fill(0);
        }
    }
}
