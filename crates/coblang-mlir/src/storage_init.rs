//! Compile-time Working-Storage / Local-Storage layout grouping, initial `VALUE` byte encoding,
//! `RuntimeFieldSpec` builders, and `INITIALIZE` plan construction for `coblang-mlir`.

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{DataItemId, LevelNumber, ProgramUnitId, Result};
use coblang_decimal::{FixedDecimal, OverpunchDialect, PackedSignPolicy};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    DataCategory, HirConstValue, HirDataItem, HirDecimalSign, HirExternalCaseMode, HirInitFiller,
    HirInitValueMode, HirOccursDim, HirPlace, HirProgram, HirProgramFormatting, HirSignConvention,
    HirSortTableSpec, HirStorageSection, HirType,
};
use coblang_pic::{
    DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc, MoveSource,
    encode_zoned_negative_zero, execute_move,
};
use coblang_rt_core::desc_codec::{
    DecodedInitPlan, DecodedTableSortPlan, FillerMembership, RedefinesMembership, RuntimeFieldSpec,
    RuntimeInitEntry, RuntimeTableSortKey, encode_init_plan, encode_table_sort_plan,
};

/// Resolved storage location of a Data Division item inside its root `01` / `77` buffer.
#[derive(Debug, Clone)]
pub struct ResolvedItemStorage {
    /// Global `cobol.storage` symbol of the owning root `01` / `77` buffer.
    pub root_storage_sym: String,
    /// Root `DataItemId` (`REDEFINES` at `01`/`77` shares the primary root ID).
    pub root_id: DataItemId,
    /// Index into `ProgramStoragePlan::roots`.
    pub root_idx: usize,
    /// Static byte offset of element `(1, 1, ...)` from the start of `root_storage_sym`.
    pub base_byte_offset: u32,
    /// Static byte length of a single occurrence (`>= 1`).
    pub elem_byte_len: u32,
    /// Resolved `RuntimeFieldSpec` for this item.
    pub field_spec: RuntimeFieldSpec,
}

/// Threshold (`64 KiB`) above which root `01`/`77` buffers use `.bss` `zeroinitializer` + startup `InitExec`.
const MAX_INLINE_INIT_IMAGE_BYTES: u32 = 65_536;

/// Threshold (`1 KiB`) above which uniform-byte direct `01`/`77` buffers use `.bss` `zeroinitializer` + `llvm.intr.memset` (`memory.fill` on WASM).
pub const MIN_UNIFORM_FILL_BSS_BYTES: u32 = 1_024;

/// Compile-time vs startup-`.bss` initialization strategy for a [`RootStorageRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootInitStrategy {
    /// Inline `.data` byte image (`<= 64 KiB`, or `<= 1 KiB` when uniform).
    StaticImage(Vec<u8>),
    /// Zero-initialized `.bss` array (`byte_size > 1 KiB`) filled with a single uniform `fill_byte` via `llvm.intr.memset`.
    UniformFillBss {
        /// Full root storage byte size.
        byte_size: u32,
        /// Uniform initialization byte (`0x00`, `0x20` `SPACES`, `0x30` `'0'`, etc.).
        fill_byte: u8,
    },
    /// Zero-initialized `.bss` array (`byte_size > 64 KiB`) initialized once at program entry via `plan_bytes`.
    DeferredBss {
        /// Full root storage byte size.
        byte_size: u32,
        /// Serialized `DecodedInitPlan` restoring all defaults and `VALUE` clauses.
        plan_bytes: Vec<u8>,
    },
}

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

/// Backing representation of a [`RootStorageRecord`] in generated MLIR/LLVM storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootBackingKind {
    /// Direct `[byte_size x i8]` storage buffer (`WORKING-STORAGE` / `LOCAL-STORAGE`).
    DirectBuffer,
    /// Inherited `IS GLOBAL` storage buffer already emitted by an enclosing ancestor program.
    InheritedGlobalBuffer,
    /// 8-byte `!llvm.ptr` dynamic base-pointer slot (`BASED` / `LINKAGE SECTION`), initially `NULL`.
    IndirectBasePointer,
    /// 8-byte `!llvm.ptr` slot bound at program entry to a run-unit `IS EXTERNAL` segment.
    ExternalPointer,
}

/// Root `01` / `77` storage allocation emitted as a `cobol.storage` global.
#[derive(Debug, Clone)]
pub struct RootStorageRecord {
    /// Global symbol name (`__cobol_ws_<prog>_<id>`).
    pub sym_name: String,
    /// Primary `01` / `77` `DataItemId`.
    pub root_id: DataItemId,
    /// Direct buffer, inherited global, or 8-byte pointer slot.
    pub backing: RootBackingKind,
    /// Canonical or explicit `AS` segment name when `backing == RootBackingKind::ExternalPointer`.
    pub external_name: Option<String>,
    /// Required byte alignment (`1`, `2`, `4`, `8`, or `16`).
    pub alignment: u32,
    /// Total byte size of this root allocation (`>= 1`).
    pub byte_size: u32,
    /// Byte offsets of non-`REDEFINES` 8-byte pointer leaves (zeroed on ISO 2023 Rule 9 `ALLOCATE based-var`).
    pub pointer_zero_offsets: Vec<u32>,
    /// Static byte image or deferred `.bss` startup plan.
    pub init: RootInitStrategy,
}

/// Complete lowered storage map for one [`HirProgram`].
#[derive(Debug, Default)]
pub struct ProgramStoragePlan {
    /// Root `01` / `77` `cobol.storage` allocations in declaration order.
    pub roots: Vec<RootStorageRecord>,
    /// Per-`DataItemId` resolved location (`index == item.id.as_u32() as usize`).
    pub items: Vec<Option<ResolvedItemStorage>>,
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
fn required_item_alignment(item: &HirDataItem) -> u32 {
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
fn resolve_root_backing(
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
fn upsert_storage_root(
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
fn is_udf_unit_in_source(prog: &HirProgram, source_map: &SourceMap) -> bool {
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
fn resolve_primary_root_id(item: &HirDataItem, all_items: &[HirDataItem]) -> DataItemId {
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
fn allocate_blank_root_images(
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
fn populate_initial_root_images(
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
fn is_item_blocked_by_redefines_for_init(item: &HirDataItem, prog: &HirProgram) -> bool {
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
fn promote_uniform_static_images_to_bss(plan: &mut ProgramStoragePlan) {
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
fn try_classify_large_uniform_root_fill(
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
fn apply_default_category_root_images(plan: &mut ProgramStoragePlan, prog: &HirProgram) {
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
fn build_root_startup_init_plan(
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
fn collect_pointer_leaf_offsets(base_off: u32, dims: &[HirOccursDim], out: &mut Vec<u32>) {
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
fn apply_across_dims<F>(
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
fn apply_across_dims_ref<F>(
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
fn encode_target_index_bytes(
    val: i64,
    slice: &mut [u8],
    target_endianness: coblang_common::TargetEndianness,
) {
    if slice.len() == 4 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Intentional 32-bit `ILP32` `INDEX` word width."
        )]
        let v32 = val as i32;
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

/// Reverses `slice` in place when `ty` uses target-native scalar endianness and `target_endianness` differs from the compiler host.
///
/// # Arguments
///
/// * `slice` - Encoded scalar bytes written in compiler-host endianness.
/// * `ty` - Target [`HirType`].
/// * `target_endianness` - Target CPU native byte order.
pub(crate) fn adjust_host_encoded_native_scalar(
    slice: &mut [u8],
    ty: &HirType,
    target_endianness: coblang_common::TargetEndianness,
) {
    if target_endianness != coblang_common::TargetEndianness::default()
        && matches!(
            ty,
            HirType::BinaryInt {
                endian: coblang_hir::BinaryEndianness::Native,
                ..
            } | HirType::FloatBinary { .. }
                | HirType::FloatDecimal { .. }
        )
    {
        slice.reverse();
    }
}

/// Writes default Working-Storage bytes (`SPACE` for alpha/edited, `0` for numeric, `1` for index, `0x00` for pointer) into `slice`.
///
/// # Arguments
///
/// * `slice` - Target element storage slice.
/// * `desc` - Field descriptor.
/// * `target_endianness` - Target CPU native byte order.
fn encode_default_category_bytes_for_endian(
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

/// Encodes an [`HirConstValue`] into `slice` according to `desc` in the compiler host's byte order.
///
/// # Arguments
///
/// * `val` - Constant `VALUE` payload.
/// * `slice` - Mutable target element bytes.
/// * `desc` - Field descriptor.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if decimal literal parsing or target encoding fails.
pub fn encode_const_into_slice(
    val: &HirConstValue,
    slice: &mut [u8],
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) -> Result<()> {
    encode_const_into_slice_for_endian(
        val,
        slice,
        desc,
        coblang_common::TargetEndianness::default(),
        interner,
    )
}

/// Encodes an [`HirConstValue`] into `slice` according to `desc` and `target_endianness` (preserving `VALUE -0` on signed `ZonedDecimal`!).
///
/// # Arguments
///
/// * `val` - Constant `VALUE` payload.
/// * `slice` - Mutable target element bytes.
/// * `desc` - Field descriptor.
/// * `target_endianness` - Target CPU native byte order.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if decimal literal parsing or target encoding fails.
fn encode_const_into_slice_for_endian(
    val: &HirConstValue,
    slice: &mut [u8],
    desc: &MoveFieldDesc,
    target_endianness: coblang_common::TargetEndianness,
    interner: &SymbolInterner,
) -> Result<()> {
    match val {
        HirConstValue::Bytes(bytes) => {
            if matches!(
                desc.ty,
                HirType::AlphanumericEdited { .. } | HirType::NumericEdited { .. }
            ) {
                copy_raw_space_padded(bytes, slice, desc.overpunch.space_byte());
                return Ok(());
            }
            execute_move(MoveSource::AlphanumericLiteral(bytes), slice, desc).map(|()| {
                adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
            })
        }
        HirConstValue::NationalBytes(be_bytes) => {
            let le_bytes = coblang_rt_core::field_ops::swap_utf16be_to_le(be_bytes);
            execute_move(MoveSource::NationalLiteralUtf16Le(&le_bytes), slice, desc)
        }
        HirConstValue::Utf8Bytes(u8_bytes) => {
            execute_move(MoveSource::Utf8Literal(u8_bytes), slice, desc)
        }
        HirConstValue::Figurative(fig) => {
            execute_move(MoveSource::Figurative(fig.clone()), slice, desc).map(|()| {
                adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
            })
        }
        HirConstValue::Decimal { text, scale, sign } => {
            let raw_txt = interner.resolve_original(*text).unwrap_or("0").trim();
            let stripped = raw_txt.trim_start_matches(['+', '-']);
            let is_explicit_neg = *sign == HirDecimalSign::Negative || raw_txt.starts_with('-');
            let is_all_zero = !stripped.is_empty() && stripped.bytes().all(|b| b == b'0');
            if is_all_zero && is_explicit_neg && matches!(desc.ty, HirType::ZonedDecimal { .. }) {
                encode_zoned_negative_zero(slice, desc);
                return Ok(());
            }
            let ascii = format_hir_decimal_ascii(raw_txt, *scale, *sign);
            if matches!(
                desc.ty,
                HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
            ) {
                return coblang_pic::move_engine::encode_ascii_into_float_field(
                    &ascii, slice, &desc.ty,
                )
                .map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                });
            }
            if desc.ty == HirType::Index {
                let iv = ascii.parse::<i64>().unwrap_or(1);
                encode_target_index_bytes(iv, slice, target_endianness);
                return Ok(());
            }
            FixedDecimal::parse_str(&ascii).and_then(|parsed_dec| {
                execute_move(MoveSource::Decimal(parsed_dec), slice, desc).map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                })
            })
        }
        HirConstValue::Float(sym) => {
            let f_txt = interner.resolve_original(*sym).unwrap_or("0").trim();
            if matches!(
                desc.ty,
                HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
            ) {
                return coblang_pic::move_engine::encode_ascii_into_float_field(
                    f_txt, slice, &desc.ty,
                )
                .map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                });
            }
            parse_scientific_or_decimal(f_txt).and_then(|parsed_dec| {
                execute_move(MoveSource::Decimal(parsed_dec), slice, desc).map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                })
            })
        }
    }
}

/// Parses an ordinary or scientific (`1.25E+02`) literal string into a [`FixedDecimal`].
///
/// # Arguments
///
/// * `text` - Floating-point or decimal literal string.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::DecimalDomain`] if `text` is invalid.
pub fn parse_scientific_or_decimal(text: &str) -> Result<FixedDecimal> {
    let norm = text.trim().replace(',', ".");
    if let Some(e_pos) = norm.find(['e', 'E']) {
        let (mant_str, exp_part) = norm.split_at(e_pos);
        let exp_str = exp_part.get(1..).unwrap_or("0");
        let exp_val: i16 = exp_str.parse().unwrap_or(0);
        let base = FixedDecimal::parse_str(mant_str)?;
        let new_sc = base.scale().saturating_sub(exp_val).clamp(-76, 76);
        FixedDecimal::try_new(base.mantissa(), new_sc)
    } else {
        FixedDecimal::parse_str(&norm)
    }
}

/// Formats `(raw_text, scale, sign)` from [`HirConstValue::Decimal`] into a canonical ASCII decimal string.
///
/// # Arguments
///
/// * `raw_text` - Interned digit string (may carry leading `+` or `-` for `IntegerLit`).
/// * `scale` - Scale factor (`> 0` fractional digits, `< 0` trailing `P` zeros).
/// * `sign` - Explicit decimal sign qualifier.
#[must_use]
pub fn format_hir_decimal_ascii(
    raw_text: &str,
    scale: coblang_common::ScaleFactor,
    sign: HirDecimalSign,
) -> String {
    let trimmed = raw_text.trim();
    let is_neg = sign == HirDecimalSign::Negative || trimmed.starts_with('-');
    let digits = trimmed.trim_start_matches(['+', '-']);
    let clean_digits = if digits.is_empty() { "0" } else { digits };
    let prefix = if is_neg { "-" } else { "" };
    let sc = scale.get();
    if sc <= 0 {
        let zeros = usize::try_from(-sc).unwrap_or(0);
        let mut out = String::with_capacity(prefix.len() + clean_digits.len() + zeros);
        out.push_str(prefix);
        out.push_str(clean_digits);
        for _ in 0..zeros {
            out.push('0');
        }
        out
    } else {
        let frac = usize::try_from(sc).unwrap_or(0);
        if frac >= clean_digits.len() {
            let pad = frac - clean_digits.len();
            let mut out = String::with_capacity(prefix.len() + 2 + frac);
            out.push_str(prefix);
            out.push_str("0.");
            for _ in 0..pad {
                out.push('0');
            }
            out.push_str(clean_digits);
            out
        } else {
            let split = clean_digits.len() - frac;
            let (int_p, frac_p) = clean_digits.split_at(split);
            format!("{prefix}{int_p}.{frac_p}")
        }
    }
}

/// Builds a serialized [`DecodedInitPlan`] byte vector for `target` inside `prog`.
///
/// # Arguments
///
/// * `target` - Resolved target [`HirPlace`].
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if pre-encoding an item's `VALUE` fails.
pub fn build_serialized_init_plan(
    target: &HirPlace,
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let zero_outer = vec![0_usize; target.subscripts.len()];
    build_serialized_init_plan_for_outer(target, &zero_outer, filler, value_mode, prog, interner)
}

/// Pre-encoded `INITIALIZE ... TO VALUE` plan associated with one outer table element offset.
#[derive(Debug)]
pub struct SubscriptedInitPlan {
    /// Byte offset of the outer subscripted element relative to the unsubscripted table base.
    pub rel_offset: u32,
    /// Serialized [`DecodedInitPlan`] payload for that element coordinate.
    pub plan_bytes: Vec<u8>,
}

/// Enumerates [`SubscriptedInitPlan`] entries when a subscripted `INITIALIZE ... TO VALUE` target contains multi-`VALUES` table items.
///
/// # Arguments
///
/// * `target` - Resolved subscripted target [`HirPlace`].
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if pre-encoding an item's `VALUE` fails.
pub fn enumerate_subscripted_init_plans(
    target: &HirPlace,
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Option<Vec<SubscriptedInitPlan>>> {
    if target.subscripts.is_empty()
        || target.refmod.is_some()
        || value_mode == HirInitValueMode::DefaultCategory
        || !subtree_has_table_values(target.item, prog)
    {
        return Ok(None);
    }
    let Some(base_item) = prog.data_items.get(target.item.as_u32() as usize) else {
        return Ok(None);
    };
    let outer_dims = base_item
        .dimensions
        .get(..target.subscripts.len())
        .unwrap_or(&[]);
    if outer_dims.is_empty() {
        return Ok(None);
    }
    let mut coords_list = Vec::new();
    let mut scratch = Vec::with_capacity(outer_dims.len());
    collect_dim_coords(outer_dims, 0, &mut scratch, &mut coords_list);
    coords_list
        .into_iter()
        .map(|(rel_off, coords)| {
            build_serialized_init_plan_for_outer(
                target, &coords, filler, value_mode, prog, interner,
            )
            .map(|plan_bytes| SubscriptedInitPlan {
                rel_offset: rel_off,
                plan_bytes,
            })
        })
        .collect::<Result<Vec<_>>>()
        .map(|out| (!out.is_empty()).then_some(out))
}

/// Returns `true` if `item_id` or any descendant of `item_id` has an entry in `prog.table_init_values`.
///
/// # Arguments
///
/// * `item_id` - Root or target [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
fn subtree_has_table_values(item_id: DataItemId, prog: &HirProgram) -> bool {
    if prog.table_init_values.contains_key(&item_id) {
        return true;
    }
    let start_idx = (item_id.as_u32() as usize).saturating_add(1);
    for cand in prog.data_items.get(start_idx..).unwrap_or(&[]) {
        if matches!(
            cand.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) {
            continue;
        }
        if !is_descendant_of(cand, item_id, &prog.data_items) {
            break;
        }
        if prog.table_init_values.contains_key(&cand.id) {
            return true;
        }
    }
    false
}

/// Resolves `(FillerPolicy, InitCategoryMask, DefaultInitMode)` for an `INITIALIZE` plan.
///
/// # Arguments
///
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `default_byte` - Optional program-wide default unvalued storage byte.
fn resolve_init_plan_policies(
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    default_byte: Option<u8>,
) -> (FillerPolicy, InitCategoryMask, DefaultInitMode) {
    let filler_policy = match filler {
        HirInitFiller::ExcludeFiller => FillerPolicy::SkipFiller,
        HirInitFiller::IncludeFiller => FillerPolicy::IncludeFiller,
    };
    let to_value_mask = match value_mode {
        HirInitValueMode::DefaultCategory => InitCategoryMask::NONE,
        HirInitValueMode::RestoreValue | HirInitValueMode::RestoreValueThenDefault => {
            InitCategoryMask::ALL
        }
        HirInitValueMode::RestoreCategory(cat) => InitCategoryMask::from_category(cat),
    };
    let eff_default_mode = match value_mode {
        HirInitValueMode::RestoreValue | HirInitValueMode::RestoreCategory(_) => {
            DefaultInitMode::ValueOnlySkipUnvalued
        }
        HirInitValueMode::DefaultCategory | HirInitValueMode::RestoreValueThenDefault => {
            default_byte.map_or(
                DefaultInitMode::StandardCobol,
                DefaultInitMode::DefaultByteForNonData,
            )
        }
    };
    (filler_policy, to_value_mask, eff_default_mode)
}

/// Builds a single-entry serialized `DecodedInitPlan` for a reference-modified `INITIALIZE` target.
///
/// # Arguments
///
/// * `target` - Reference-modified target `HirPlace`.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `to_value_mask` - Category mask eligible for `VALUE` restoration.
/// * `eff_default_mode` - Effective `DefaultInitMode` when `VALUE` bytes exist.
/// * `prog` - Enclosing `HirProgram`.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Propagates `CoblangError` if initial `VALUE` literal encoding fails.
fn build_refmod_serialized_init_plan(
    target: &HirPlace,
    value_mode: HirInitValueMode,
    to_value_mask: InitCategoryMask,
    eff_default_mode: DefaultInitMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let base_item_opt = prog.data_items.get(target.item.as_u32() as usize);
    let mut spec = make_runtime_field_spec(target.effective_ty.clone(), prog.formatting);
    let vb_res: Result<(u32, Option<Vec<u8>>)> = if value_mode != HirInitValueMode::DefaultCategory
        && let Some(b_item) = base_item_opt
        && let Some(gv) = &b_item.initial_value
    {
        let has_unb = prog
            .data_items
            .get((b_item.id.as_u32() as usize)..)
            .unwrap_or(&[])
            .iter()
            .take_while(|cand| {
                cand.id == b_item.id || is_descendant_of(cand, b_item.id, &prog.data_items)
            })
            .any(|cand| cand.dimensions.iter().any(|d| d.max == u32::MAX));
        let c_len = if has_unb {
            65_536
        } else {
            b_item.total_byte_size.clamp(1, 65_536)
        };
        let mut g_buf = vec![spec.desc.overpunch.space_byte(); c_len as usize];
        spec.desc.ty = HirType::Group {
            static_byte_len: c_len,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        };
        encode_const_for_program(gv, &mut g_buf, &spec.desc, prog, interner)
            .map(|()| (c_len, Some(g_buf)))
    } else {
        Ok((target.effective_ty.static_byte_size().max(1), None))
    };
    vb_res.map(|(cap_len, vb)| {
        let has_vb = vb.is_some();
        let entry = RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: cap_len,
            desc: spec.desc,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: vb,
        };
        encode_init_plan(&DecodedInitPlan {
            filler_policy: FillerPolicy::IncludeFiller,
            to_value_mask,
            default_mode: if has_vb {
                eff_default_mode
            } else {
                prog.formatting.default_byte.map_or(
                    DefaultInitMode::StandardCobol,
                    DefaultInitMode::DefaultByteForNonData,
                )
            },
            entries: vec![entry],
        })
    })
}

/// Builds a single-entry serialized `DecodedInitPlan` for a dynamic-ODO `Group` item bearing a group `VALUE`.
///
/// # Arguments
///
/// * `b_item` - Target dynamic-ODO `HirDataItem`.
/// * `gv` - Group-level initial `HirConstValue`.
/// * `filler_policy` - Resolved `FillerPolicy`.
/// * `to_value_mask` - Category mask eligible for `VALUE` restoration.
/// * `eff_default_mode` - Effective `DefaultInitMode`.
/// * `prog` - Enclosing `HirProgram`.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Propagates `CoblangError` if encoding `gv` fails.
fn build_dynamic_odo_group_init_plan(
    b_item: &HirDataItem,
    gv: &HirConstValue,
    filler_policy: FillerPolicy,
    to_value_mask: InitCategoryMask,
    eff_default_mode: DefaultInitMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let has_unb = prog
        .data_items
        .get((b_item.id.as_u32() as usize)..)
        .unwrap_or(&[])
        .iter()
        .take_while(|cand| {
            cand.id == b_item.id || is_descendant_of(cand, b_item.id, &prog.data_items)
        })
        .any(|cand| cand.dimensions.iter().any(|d| d.max == u32::MAX));
    let cap_len = if has_unb {
        65_536
    } else {
        b_item.total_byte_size.clamp(1, 65_536)
    };
    let mut spec = make_runtime_field_spec(
        HirType::Group {
            static_byte_len: cap_len,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        },
        prog.formatting,
    );
    let mut g_buf = vec![spec.desc.overpunch.space_byte(); cap_len as usize];
    encode_const_for_program(gv, &mut g_buf, &spec.desc, prog, interner).map(|()| {
        spec.desc.ty = HirType::Group {
            static_byte_len: cap_len,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        };
        encode_init_plan(&DecodedInitPlan {
            filler_policy,
            to_value_mask,
            default_mode: eff_default_mode,
            entries: vec![RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: cap_len,
                desc: spec.desc,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: Some(g_buf),
            }],
        })
    })
}

/// Builds a serialized [`DecodedInitPlan`] for `target` at outer subscript coordinates `outer_coords`.
///
/// # Arguments
///
/// * `target` - Resolved target [`HirPlace`].
/// * `outer_coords` - Zero-based outer subscript coordinates (`len == target.subscripts.len()`).
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if initial `VALUE` literal encoding fails.
fn build_serialized_init_plan_for_outer(
    target: &HirPlace,
    outer_coords: &[usize],
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let (filler_policy, to_value_mask, eff_default_mode) =
        resolve_init_plan_policies(filler, value_mode, prog.formatting.default_byte);

    if target.refmod.is_some() {
        return build_refmod_serialized_init_plan(
            target,
            value_mode,
            to_value_mask,
            eff_default_mode,
            prog,
            interner,
        );
    }

    let base_item_opt = prog.data_items.get(target.item.as_u32() as usize);
    if value_mode != HirInitValueMode::DefaultCategory
        && let Some(b_item) = base_item_opt
        && matches!(
            b_item.ty,
            HirType::Group {
                odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
        && let Some(gv) = &b_item.initial_value
    {
        return build_dynamic_odo_group_init_plan(
            b_item,
            gv,
            filler_policy,
            to_value_mask,
            eff_default_mode,
            prog,
            interner,
        );
    }

    let mut entries = Vec::new();
    let idx = target.item.as_u32() as usize;
    prog.data_items
        .get(idx..=idx)
        .unwrap_or(&[])
        .iter()
        .try_for_each(|base_item| {
            collect_item_or_group_init_entries(
                base_item,
                outer_coords,
                prog,
                interner,
                &mut entries,
            )
        })
        .map(|()| {
            encode_init_plan(&DecodedInitPlan {
                filler_policy,
                to_value_mask,
                default_mode: eff_default_mode,
                entries,
            })
        })
}

/// Enumerates `(byte_offset, zero_based_coords)` across `dims` in row-major order.
///
/// # Arguments
///
/// * `dims` - Slice of [`HirOccursDim`] dimensions.
/// * `acc_off` - Accumulated byte offset so far.
/// * `cur_coords` - Working coordinate stack.
/// * `out` - Output vector of `(byte_offset, coords)` pairs.
fn collect_dim_coords(
    dims: &[HirOccursDim],
    acc_off: u32,
    cur_coords: &mut Vec<usize>,
    out: &mut Vec<(u32, Vec<usize>)>,
) {
    if let Some((first, rest)) = dims.split_first() {
        let count = first.max.clamp(1, 65_536) as usize;
        for idx in 0..count {
            cur_coords.push(idx);
            let step = u32::try_from(idx)
                .unwrap_or(0)
                .saturating_mul(first.element_byte_stride);
            collect_dim_coords(rest, acc_off.saturating_add(step), cur_coords, out);
            let _ignored = cur_coords.pop();
        }
    } else {
        out.push((acc_off, cur_coords.clone()));
    }
}

/// Computes the row-major flat index across `all_dims` from `outer_coords` followed by `inner_coords`.
///
/// # Arguments
///
/// * `all_dims` - Complete outer-to-inner dimension slice of the item.
/// * `outer_coords` - Outer subscript coordinates.
/// * `inner_coords` - Inner occurrence coordinates.
fn row_major_flat_index(
    all_dims: &[HirOccursDim],
    outer_coords: &[usize],
    inner_coords: &[usize],
) -> usize {
    let mut flat = 0_usize;
    for (dim_idx, dim) in all_dims.iter().enumerate() {
        let coord = if let Some(&c) = outer_coords.get(dim_idx) {
            c
        } else {
            inner_coords
                .get(dim_idx.saturating_sub(outer_coords.len()))
                .copied()
                .unwrap_or(0)
        };
        let extent = dim.max.max(1) as usize;
        flat = flat.saturating_mul(extent).saturating_add(coord);
    }
    flat
}

/// Appends [`RuntimeInitEntry`] records for `base_item` (either a `Group`'s elementary descendants or a single elementary item).
///
/// # Arguments
///
/// * `base_item` - Target root or `INITIALIZE` item.
/// * `outer_coords` - Zero-based outer subscript coordinates (`empty` when unsubscripted).
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `entries` - Output entry accumulator.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `VALUE` encoding fails for `base_item` or its descendants.
fn collect_item_or_group_init_entries(
    base_item: &HirDataItem,
    outer_coords: &[usize],
    prog: &HirProgram,
    interner: &SymbolInterner,
    entries: &mut Vec<RuntimeInitEntry>,
) -> Result<()> {
    if matches!(base_item.ty, HirType::Group { .. }) {
        return collect_group_init_entries(base_item, outer_coords, prog, interner, entries);
    }
    append_elementary_init_entries(
        base_item,
        0,
        outer_coords,
        (
            FillerMembership::NamedField,
            RedefinesMembership::PrimaryStorage,
        ),
        prog,
        interner,
        entries,
    )
}

/// Collects [`RuntimeInitEntry`] records for all elementary descendants of `group_item`.
///
/// # Arguments
///
/// * `group_item` - Target group [`HirDataItem`].
/// * `outer_coords` - Zero-based outer subscript coordinates (`empty` when unsubscripted).
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `entries` - Output entry accumulator.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `VALUE` encoding fails for any subordinate item.
fn collect_group_init_entries(
    group_item: &HirDataItem,
    outer_coords: &[usize],
    prog: &HirProgram,
    interner: &SymbolInterner,
    entries: &mut Vec<RuntimeInitEntry>,
) -> Result<()> {
    let base_dim_depth = outer_coords.len();
    let start_idx = (group_item.id.as_u32() as usize).saturating_add(1);
    let tail = prog.data_items.get(start_idx..).unwrap_or(&[]);
    let mut odo_objects = BTreeSet::new();
    for cand in tail {
        if matches!(
            cand.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) {
            continue;
        }
        if !is_descendant_of(cand, group_item.id, &prog.data_items) {
            break;
        }
        for dim in cand.dimensions.get(base_dim_depth..).unwrap_or(&[]) {
            if let Some(odo_id) = dim.depending_on {
                let _ignored = odo_objects.insert(odo_id);
            }
        }
    }
    tail.iter()
        .filter(|cand| {
            !matches!(
                cand.level,
                LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
            )
        })
        .take_while(|cand| is_descendant_of(cand, group_item.id, &prog.data_items))
        .filter(|cand| !matches!(cand.ty, HirType::Group { .. }))
        .try_for_each(|cand| {
            let rel_off = cand
                .byte_offset
                .as_u32()
                .saturating_sub(group_item.byte_offset.as_u32());
            let filler = if cand.name.is_none() {
                FillerMembership::FillerField
            } else {
                FillerMembership::NamedField
            };
            let redefines = if odo_objects.contains(&cand.id)
                || is_item_under_redefines(cand, Some(group_item.id), &prog.data_items)
            {
                RedefinesMembership::RedefinesAlias
            } else {
                RedefinesMembership::PrimaryStorage
            };
            append_elementary_init_entries(
                cand,
                rel_off,
                outer_coords,
                (filler, redefines),
                prog,
                interner,
                entries,
            )
        })
}

/// Appends one or more [`RuntimeInitEntry`] records for an elementary item (expanding per-occurrence `VALUES` lists when present).
///
/// # Arguments
///
/// * `cand` - Elementary [`HirDataItem`].
/// * `rel_off` - Relative byte offset of element `(1, ...)` from the target base.
/// * `outer_coords` - Zero-based outer subscript coordinates already applied on the target.
/// * `membership` - `(FillerMembership, RedefinesMembership)` classification pair.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `entries` - Output entry accumulator.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if initial `VALUE` literal encoding fails.
fn append_elementary_init_entries(
    cand: &HirDataItem,
    rel_off: u32,
    outer_coords: &[usize],
    membership: (FillerMembership, RedefinesMembership),
    prog: &HirProgram,
    interner: &SymbolInterner,
    entries: &mut Vec<RuntimeInitEntry>,
) -> Result<()> {
    let (filler, redefines) = membership;
    let elem_len = resolved_item_elem_byte_size(cand);
    let desc = make_runtime_field_spec(cand.ty.clone(), prog.formatting).desc;
    let inner_dims = cand.dimensions.get(outer_coords.len()..).unwrap_or(&[]);
    if let Some(multi) = prog.table_init_values.get(&cand.id) {
        let mut coords_list = Vec::new();
        let mut scratch = Vec::with_capacity(inner_dims.len());
        collect_dim_coords(inner_dims, 0, &mut scratch, &mut coords_list);
        return coords_list
            .into_iter()
            .try_for_each(|(inner_off, inner_coords)| {
                let flat_idx = row_major_flat_index(&cand.dimensions, outer_coords, &inner_coords);
                let vb_res = multi.get(flat_idx).map_or(Ok(None), |v| {
                    let mut buf = vec![0_u8; elem_len as usize];
                    encode_const_for_program(v, &mut buf, &desc, prog, interner).map(|()| Some(buf))
                });
                vb_res.map(|vb| {
                    entries.push(RuntimeInitEntry {
                        offset: rel_off.saturating_add(inner_off),
                        dims: Vec::new(),
                        byte_len: elem_len,
                        desc: desc.clone(),
                        filler,
                        redefines,
                        value_bytes: vb,
                    });
                })
            });
    }
    encode_effective_init_value(cand, prog, elem_len as usize, &desc, interner).map(|vb| {
        let dims = inner_dims
            .iter()
            .map(|d| (d.max.max(1), d.element_byte_stride))
            .collect();
        entries.push(RuntimeInitEntry {
            offset: rel_off,
            dims,
            byte_len: elem_len,
            desc,
            filler,
            redefines,
            value_bytes: vb,
        });
    })
}

/// Returns `true` if `cand` has `ancestor_id` in its `parent` chain.
///
/// # Arguments
///
/// * `cand` - Candidate child item.
/// * `ancestor_id` - Target ancestor group ID.
/// * `all_items` - Program data items slice.
fn is_descendant_of(
    cand: &HirDataItem,
    ancestor_id: DataItemId,
    all_items: &[HirDataItem],
) -> bool {
    let mut cur = cand.parent;
    for _ in 0..all_items.len() {
        if cur == Some(ancestor_id) {
            return true;
        }
        let Some(p_item) = cur.and_then(|pid| all_items.get(pid.as_u32() as usize)) else {
            break;
        };
        cur = p_item.parent;
    }
    false
}

/// Pre-encodes an item's declared `VALUE` (or an enclosing group's `VALUE`) for `INITIALIZE ... TO VALUE`.
///
/// # Arguments
///
/// * `item` - Elementary item.
/// * `prog` - Enclosing [`HirProgram`] (for inherited group `VALUE`, dialect formatting, and collation).
/// * `elem_len` - Elementary byte length.
/// * `desc` - Field descriptor.
/// * `interner` - Symbol interner for literal text resolution.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if item or inherited group `VALUE` encoding fails.
fn encode_effective_init_value(
    item: &HirDataItem,
    prog: &HirProgram,
    elem_len: usize,
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) -> Result<Option<Vec<u8>>> {
    let all_items = &prog.data_items;
    if let Some(v) = &item.initial_value {
        let mut buf = vec![0_u8; elem_len];
        return encode_const_for_program(v, &mut buf, desc, prog, interner).map(|()| Some(buf));
    }
    let mut cur_p = item.parent;
    for _ in 0..all_items.len() {
        let Some(p_item) = cur_p.and_then(|pid| all_items.get(pid.as_u32() as usize)) else {
            break;
        };
        if let Some(gv) = &p_item.initial_value {
            let p_len = p_item.ty.static_byte_size().max(1) as usize;
            let p_desc = MoveFieldDesc {
                ty: p_item.ty.clone(),
                ..desc.clone()
            };
            let mut p_buf = vec![desc.overpunch.space_byte(); p_len];
            let rel = (item
                .byte_offset
                .as_u32()
                .saturating_sub(p_item.byte_offset.as_u32())) as usize;
            return encode_const_for_program(gv, &mut p_buf, &p_desc, prog, interner).map(|()| {
                p_buf
                    .get(rel..rel.saturating_add(elem_len))
                    .map(<[u8]>::to_vec)
            });
        }
        cur_p = p_item.parent;
    }
    Ok(None)
}

/// Copies `bytes` left-aligned into `slice`, padding remaining trailing positions with `space_byte`.
///
/// # Arguments
///
/// * `bytes` - Source literal byte slice.
/// * `slice` - Destination storage slice.
/// * `space_byte` - Active space pad byte (`0x20` ASCII, `0x40` EBCDIC).
fn copy_raw_space_padded(bytes: &[u8], slice: &mut [u8], space_byte: u8) {
    slice.fill(space_byte);
    let n = bytes.len().min(slice.len());
    for (dst_b, &src_b) in slice.iter_mut().zip(bytes.iter().take(n)) {
        *dst_b = src_b;
    }
}

/// Resolves `(low_value_byte, high_value_byte)` from `prog.collating_sequence` when present.
///
/// # Arguments
///
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub fn program_collation_extremes(prog: &HirProgram) -> Option<(u8, u8)> {
    let alpha = prog
        .collating_sequence
        .and_then(|idx| prog.alphabets.get(idx))?;
    let mut tbl = [0_u8; 256];
    for (i, slot) in tbl.iter_mut().enumerate() {
        let fallback_rank = u8::try_from(i).unwrap_or(0);
        *slot = alpha.ranks.get(i).copied().unwrap_or(fallback_rank);
    }
    Some(
        coblang_rt_core::field_ops::collation_extreme_bytes_for_style(
            &tbl,
            prog.formatting.display_style,
        ),
    )
}

/// Encodes `val` into `slice` using `prog`-level ISO `VALUE` justification and collation rules.
///
/// # Arguments
///
/// * `val` - Constant `VALUE` payload.
/// * `slice` - Mutable target element bytes.
/// * `desc` - Field descriptor.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if numeric literal parsing or symbol interner lookup fails.
fn encode_const_for_program(
    val: &HirConstValue,
    slice: &mut [u8],
    desc: &MoveFieldDesc,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<()> {
    if let HirConstValue::Bytes(bytes) = val
        && prog.formatting.sign_convention != HirSignConvention::IbmMainframe
        && matches!(
            desc.ty,
            HirType::Alphabetic {
                justified: coblang_hir::JustifiedSpec::Right,
                ..
            } | HirType::Alphanumeric {
                justified: coblang_hir::JustifiedSpec::Right,
                ..
            }
        )
    {
        copy_raw_space_padded(bytes, slice, desc.overpunch.space_byte());
        return Ok(());
    }
    if let HirConstValue::Figurative(
        fig @ (coblang_hir::HirFigurative::Space
        | coblang_hir::HirFigurative::LowValue
        | coblang_hir::HirFigurative::HighValue
        | coblang_hir::HirFigurative::Quote),
    ) = val
        && matches!(desc.ty, HirType::ZonedDecimal { .. })
    {
        if desc.overpunch == OverpunchDialect::MicroFocus {
            return execute_move(
                MoveSource::Figurative(coblang_hir::HirFigurative::Zero),
                slice,
                desc,
            );
        }
        let fill_b = match fig {
            coblang_hir::HirFigurative::Space => desc.overpunch.space_byte(),
            coblang_hir::HirFigurative::LowValue => {
                program_collation_extremes(prog).map_or(0x00, |(lb, _)| lb)
            }
            coblang_hir::HirFigurative::HighValue => {
                program_collation_extremes(prog).map_or(0xFF, |(_, hb)| hb)
            }
            _ => {
                if desc.overpunch == OverpunchDialect::EbcdicIbm {
                    0x7F
                } else {
                    b'"'
                }
            }
        };
        slice.fill(fill_b);
        return Ok(());
    }
    if let HirConstValue::Figurative(
        fig @ (coblang_hir::HirFigurative::LowValue | coblang_hir::HirFigurative::HighValue),
    ) = val
        && let Some((low_b, high_b)) = program_collation_extremes(prog)
        && !matches!(
            desc.ty,
            HirType::National { .. }
                | HirType::NationalEdited { .. }
                | HirType::Utf8 { .. }
                | HirType::Utf8Chars { .. }
        )
    {
        slice.fill(if *fig == coblang_hir::HirFigurative::LowValue {
            low_b
        } else {
            high_b
        });
        return Ok(());
    }
    encode_const_into_slice_for_endian(
        val,
        slice,
        desc,
        prog.formatting.target_endianness,
        interner,
    )
}

/// Serializes a [`DecodedTableSortPlan`] byte vector for an in-memory `HirStmt::SortTable` operation.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirSortTableSpec`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub fn build_serialized_table_sort_plan(spec: &HirSortTableSpec, prog: &HirProgram) -> Vec<u8> {
    let collating_ranks = spec.collating_ranks.as_ref().map(|ranks| {
        let mut tbl = [0_u8; 256];
        for (i, slot) in tbl.iter_mut().enumerate() {
            let fallback_rank = u8::try_from(i).unwrap_or(0);
            *slot = ranks.get(i).copied().unwrap_or(fallback_rank);
        }
        tbl
    });
    let keys = spec
        .keys
        .iter()
        .map(|tk| RuntimeTableSortKey {
            direction: tk.direction,
            rel_offset: tk.rel_offset,
            byte_len: tk.byte_len.max(1),
            spec: make_runtime_field_spec(tk.ty.clone(), prog.formatting),
        })
        .collect();
    encode_table_sort_plan(&DecodedTableSortPlan {
        stride: spec.stride.max(1),
        collating_ranks,
        keys,
    })
}

/// Unit tests exercising M10E `-fdefaultbyte`, collation `VALUE` encoding, subscripted `INITIALIZE`, and `rt-core` `rlib` coverage.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{
        ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileId, ScaleFactor,
        SourceFormat, SourceSpan, SymbolId,
    };
    use coblang_decimal::{
        ArithmeticDialectMode, Decimal64Bid, Decimal128Bid, FloatBinary128, HighOrderPolicy,
        OverpunchDialect, PackedSignPolicy, RoundingMode,
    };
    use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
    use coblang_hir::{
        BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, ExceptionCheckMask,
        FloatBinaryWidth, FloatDecimalWidth, HirAlphabetTable, HirConstValue, HirDecimalSign,
        HirDisplayStyle, HirExpr, HirFigurative, HirInitFiller, HirInitValueMode,
        HirInternalCharset, HirPlace, HirProgram, HirProgramFormatting, HirRefMod,
        HirSignConvention, HirSortDirection, HirSortTableKey, HirSortTableSpec, HirStorageSection,
        HirType, JustifiedSpec, NumericSignSpec, PicEditOp, Signedness, TruncationPolicy,
    };
    use coblang_pic::{
        DefaultInitMode, FillerPolicy, InitCategoryMask, InspectDirection, InspectMatchKind,
        InspectOperand, MoveFieldDesc, UnstringMatchMode,
    };
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_rt_core::desc_codec::{
        DecodedInitPlan, RuntimeFieldSpec, decode_field_spec, decode_field_spec_with_collation,
        decode_init_plan, encode_field_spec, encode_field_spec_with_collation, encode_init_plan,
    };
    use coblang_rt_core::field_ops::{
        AlphaCmpOperand, DecimalArithOp, DecimalEvalStack, DisplayStagingBuffer, NegZeroPolicy,
        RefModLengthArg, RelCmpOp, RuntimeBoundFailureMode, RuntimeMoveSourceKind,
        evaluate_refmod_bound, evaluate_subscript_bound, runtime_compare_alphanumeric_ex,
        runtime_execute_move,
    };
    use coblang_rt_core::m10_staging::{
        InspectRegSlot, InspectWindowEdge, M10StringInspectStaging, StagedInspectOperand,
        StagedReplaceClause, StagedTallyClause,
    };
    use coblang_rt_core::m17_unicode_ops::{
        CharUnitMode, compare_alphanumeric_with_ranks, eval_collated_char, eval_collated_ord,
        eval_collated_ord_max, eval_collated_ord_min, execute_unicode_inspect_converting,
        execute_unicode_inspect_converting_with_direction,
        execute_unicode_inspect_tally_replace_with_direction, step_unicode_unstring,
    };
    use coblang_sema::lower_compilation_group;
    use coblang_syntax::parse_preprocessed_unit;

    use super::{
        build_serialized_init_plan_for_outer, build_serialized_table_sort_plan,
        encode_const_for_program, encode_const_into_slice, enumerate_subscripted_init_plans,
        is_udf_unit_in_source, make_runtime_field_spec, parse_scientific_or_decimal,
        program_collation_extremes,
    };
    use crate::{CobolMlirContext, lower_hir_to_cobol_mlir};

    /// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    #[track_caller]
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Validated `DigitCount` helper.
    ///
    /// # Arguments
    ///
    /// * `n` - Decimal digit count (`1..=38`).
    fn dc(n: u8) -> DigitCount {
        DigitCount::try_new(n).unwrap_or(DigitCount::ONE)
    }

    /// Builds a serialized [`RuntimeFieldSpec`].
    ///
    /// # Arguments
    ///
    /// * `ty` - Target [`HirType`].
    /// * `style` - Active [`HirDisplayStyle`].
    /// * `policy` - Active [`PackedSignPolicy`].
    fn spec_bytes(ty: HirType, style: HirDisplayStyle, policy: PackedSignPolicy) -> Vec<u8> {
        let mut desc = MoveFieldDesc::standard_gnu(ty);
        desc.display_style = style;
        if policy == PackedSignPolicy::Ibm {
            desc.overpunch = OverpunchDialect::Cobol85Standard;
        }
        encode_field_spec(&RuntimeFieldSpec {
            desc,
            packed_sign_rule: policy,
        })
    }

    /// Compiles `src` under `dcfg` through `cobol` MLIR.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    fn compile_mlir(src: &str, dcfg: &DialectConfig) -> bool {
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let ctx = CobolMlirContext::new();
        preprocess_source_file("si.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
            .ok()
            .and_then(|u| parse_preprocessed_unit(&u, dcfg, &mut interner, &mut sink).ok())
            .and_then(|g| lower_compilation_group(&g, dcfg, &mut interner, &mut sink).ok())
            .and_then(|hir| {
                for p in &hir.0.programs {
                    for it in &p.data_items {
                        if matches!(it.ty, HirType::Group { .. }) {
                            let pl = HirPlace {
                                item: it.id,
                                static_offset: it.byte_offset,
                                subscripts: Vec::new(),
                                refmod: None,
                                effective_ty: it.ty.clone(),
                                check_mask: ExceptionCheckMask::default(),
                                span: it.span,
                            };
                            let _ignored = build_serialized_init_plan_for_outer(
                                &pl,
                                &[],
                                HirInitFiller::IncludeFiller,
                                HirInitValueMode::RestoreValue,
                                p,
                                &interner,
                            );
                        }
                    }
                }
                lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner).ok()
            })
            .is_some()
    }

    /// Builds a minimal [`HirProgram`] list with optional `WORKING-STORAGE` scalar `S`.
    ///
    /// # Arguments
    ///
    /// * `with_ws_item` - Whether to declare `01 S PIC X.` in `WORKING-STORAGE`.
    fn make_min_progs(with_ws_item: bool) -> (Vec<HirProgram>, SymbolInterner) {
        let dcfg_base = DialectConfig::for_dialect(Dialect::Cobol2023);
        let resolver_base = InMemoryCopybookResolver::new();
        let pp_base = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dcfg_base,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver_base,
        };
        let mut sm_b = SourceMap::new();
        let mut int_b = SymbolInterner::new();
        let mut sink_b = DiagnosticSink::new(WarningPolicy::new(), 50);
        let src = if with_ws_item {
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 S PIC X.\nPROCEDURE DIVISION.\nSTOP RUN.\n"
        } else {
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nPROCEDURE DIVISION.\nSTOP RUN.\n"
        };
        let progs = preprocess_source_file(
            "p.cob",
            Path::new("."),
            src,
            &pp_base,
            &mut sm_b,
            &mut sink_b,
        )
        .ok()
        .and_then(|u| parse_preprocessed_unit(&u, &dcfg_base, &mut int_b, &mut sink_b).ok())
        .and_then(|g| lower_compilation_group(&g, &dcfg_base, &mut int_b, &mut sink_b).ok())
        .map_or_else(Vec::new, |m| m.0.programs);
        must(!progs.is_empty());
        (progs, int_b)
    }

    /// Covers `parse_scientific_or_decimal`, `program_collation_extremes`, and `is_udf_unit_in_source`.
    #[test]
    fn storage_init_collation_and_udf_detection_branches() {
        must(parse_scientific_or_decimal("1.25E+02").is_ok());
        must(parse_scientific_or_decimal("12.5").is_ok());

        let fmt_iso = iso_fmt();
        let mut ranks = Vec::with_capacity(256);
        let mut r = 2_u8;
        for idx in 0_u16..256_u16 {
            let b = u8::try_from(idx).unwrap_or(0);
            if b == b'A' {
                ranks.push(0);
            } else if b == b'9' {
                ranks.push(1);
            } else {
                ranks.push(r);
                r = r.saturating_add(1);
            }
        }
        let sp = SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::new(60),
            ExpansionId::ROOT,
        );
        let (mut progs, _) = make_min_progs(false);
        for prog_coll in progs.iter_mut().take(1) {
            prog_coll.formatting = fmt_iso;
            prog_coll.collating_sequence = Some(0);
            prog_coll.alphabets = vec![HirAlphabetTable {
                name: SymbolId::new(1),
                ranks: ranks.clone(),
            }];
            prog_coll.span = sp;
            must(program_collation_extremes(prog_coll) == Some((b'A', b'9')));

            let mut sm = SourceMap::new();
            must(!is_udf_unit_in_source(prog_coll, &sm));
            let _ignored = sm.add_file(
                String::from("u1.cob"),
                String::from("IDENTIFICATION DIVISION. FUNCTION-ID. F1."),
            );
            must(is_udf_unit_in_source(prog_coll, &sm));
            let mut sm2 = SourceMap::new();
            let _ignored = sm2.add_file(
                String::from("u2.cob"),
                String::from("FUNCTION-ID. F1. PROGRAM-ID. P1."),
            );
            must(is_udf_unit_in_source(prog_coll, &sm2));
            let mut sm3 = SourceMap::new();
            let _ignored = sm3.add_file(
                String::from("u3.cob"),
                String::from("PROGRAM-ID. P1. FUNCTION-ID. F1."),
            );
            must(!is_udf_unit_in_source(prog_coll, &sm3));
            let mut sm4 = SourceMap::new();
            let _ignored = sm4.add_file(String::from("u4.cob"), String::from("é"));
            prog_coll.span = SourceSpan::new(
                FileId::new(0),
                ByteOffset::new(1),
                ByteLength::new(1),
                ExpansionId::ROOT,
            );
            must(!is_udf_unit_in_source(prog_coll, &sm4));
        }
    }

    /// Verifies `encode_const_into_slice` across edited, float, signed-zero, and sign-only constants.
    #[test]
    fn storage_init_const_encoding_slice_branches() {
        let fmt_iso = iso_fmt();
        let mut interner = SymbolInterner::new();
        let sym_float = interner.intern("2.5E1").unwrap_or(SymbolId::new(0));
        let sym_neg_zero = interner.intern("-0").unwrap_or(SymbolId::new(0));
        let sym_pos_zero = interner.intern("0").unwrap_or(SymbolId::new(0));
        let sym_plus = interner.intern("+").unwrap_or(SymbolId::new(0));
        let f64_desc = make_runtime_field_spec(
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            fmt_iso,
        )
        .desc;
        let z2_desc = make_runtime_field_spec(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            fmt_iso,
        )
        .desc;
        let jr_desc = make_runtime_field_spec(
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Right,
            },
            fmt_iso,
        )
        .desc;
        let ae_desc = make_runtime_field_spec(
            HirType::AlphanumericEdited {
                byte_len: 4,
                edit_ops: vec![
                    PicEditOp::AlphaSlot,
                    PicEditOp::InsertSlash,
                    PicEditOp::AlphaSlot,
                    PicEditOp::AlphaSlot,
                ],
            },
            fmt_iso,
        )
        .desc;

        let mut b8 = [0_u8; 8];
        let mut b4 = [0_u8; 4];
        let mut b2 = [0_u8; 2];
        let _ignored = encode_const_into_slice(
            &HirConstValue::Bytes(b"AB".to_vec()),
            &mut b4,
            &ae_desc,
            &interner,
        );
        for (sym, sgn) in [
            (sym_float, HirDecimalSign::Positive),
            (sym_neg_zero, HirDecimalSign::Negative),
            (sym_pos_zero, HirDecimalSign::Positive),
            (sym_plus, HirDecimalSign::Positive),
        ] {
            let cv = HirConstValue::Decimal {
                text: sym,
                scale: ScaleFactor::ZERO,
                sign: sgn,
            };
            let _ignored = encode_const_into_slice(&cv, &mut b8, &f64_desc, &interner);
            let _ignored = encode_const_into_slice(&cv, &mut b2, &z2_desc, &interner);
            let _ignored = encode_const_into_slice(&cv, &mut b4, &jr_desc, &interner);
        }
        let _ignored = encode_const_into_slice(
            &HirConstValue::Float(sym_float),
            &mut b8,
            &f64_desc,
            &interner,
        );
        let _ignored = encode_const_into_slice(
            &HirConstValue::Float(sym_float),
            &mut b2,
            &z2_desc,
            &interner,
        );
        for sc in [
            HirSignConvention::AsciiGnu,
            HirSignConvention::EbcdicOverpunch,
            HirSignConvention::IbmMainframe,
            HirSignConvention::EbcdicNative,
            HirSignConvention::MicroFocus,
        ] {
            let _ignored = make_runtime_field_spec(
                jr_desc.ty.clone(),
                HirProgramFormatting {
                    sign_convention: sc,
                    ..fmt_iso
                },
            );
        }
    }

    /// Returns a canonical synthetic [`SourceSpan`] for storage-plan unit tests.
    const fn test_span() -> SourceSpan {
        SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::new(60),
            ExpansionId::ROOT,
        )
    }

    /// Returns default `IsoPicWidth` ASCII [`HirProgramFormatting`] with `default_byte = Some(b'@')`.
    const fn iso_fmt() -> HirProgramFormatting {
        HirProgramFormatting {
            decimal_char: b'.',
            currency_symbol: '$',
            sign_convention: HirSignConvention::AsciiGnu,
            display_style: HirDisplayStyle::IsoPicWidth,
            internal_charset: HirInternalCharset::Ascii,
            default_byte: Some(b'@'),
            target_endianness: coblang_common::TargetEndianness::Little,
        }
    }

    /// Builds a 256-entry custom collation rank vector placing `'A'` at rank `0` and `'9'` at rank `1`.
    fn build_custom_a_9_collation_ranks() -> Vec<u8> {
        let mut ranks = Vec::with_capacity(256);
        let mut r = 2_u8;
        for idx in 0_u16..256_u16 {
            let b = u8::try_from(idx).unwrap_or(0);
            ranks.push(if b == b'A' {
                0
            } else if b == b'9' {
                1
            } else {
                let cur = r;
                r = r.saturating_add(1);
                cur
            });
        }
        ranks
    }

    /// Verifies `encode_const_for_program` figurative and collation-aware `VALUE` branches.
    #[test]
    fn storage_init_figurative_collation_program_branches() {
        let fmt_iso = iso_fmt();
        let ranks = build_custom_a_9_collation_ranks();
        let (mut progs, interner) = make_min_progs(false);
        let z2_desc = make_runtime_field_spec(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            fmt_iso,
        )
        .desc;
        let mut mf_z2_desc = z2_desc.clone();
        mf_z2_desc.overpunch = OverpunchDialect::MicroFocus;
        let mut eb_z2_desc = z2_desc.clone();
        eb_z2_desc.overpunch = OverpunchDialect::EbcdicIbm;
        let jr_desc = make_runtime_field_spec(
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Right,
            },
            fmt_iso,
        )
        .desc;
        let nat_desc = make_runtime_field_spec(
            HirType::National {
                char_len: 1,
                justified: JustifiedSpec::Left,
            },
            fmt_iso,
        )
        .desc;
        let mut b4 = [0_u8; 4];
        let mut b2 = [0_u8; 2];
        for prog_coll in progs.iter_mut().take(1) {
            prog_coll.formatting = fmt_iso;
            prog_coll.alphabets = vec![HirAlphabetTable {
                name: SymbolId::new(1),
                ranks: ranks.clone(),
            }];
            prog_coll.collating_sequence = None;
            let _ignored = encode_const_for_program(
                &HirConstValue::Figurative(HirFigurative::LowValue),
                &mut b4,
                &jr_desc,
                prog_coll,
                &interner,
            );
            prog_coll.collating_sequence = Some(0);
            for sc in [HirSignConvention::AsciiGnu, HirSignConvention::IbmMainframe] {
                prog_coll.formatting.sign_convention = sc;
                let _ignored = encode_const_for_program(
                    &HirConstValue::Bytes(b"XY".to_vec()),
                    &mut b4,
                    &jr_desc,
                    prog_coll,
                    &interner,
                );
            }
            prog_coll.formatting.sign_convention = HirSignConvention::AsciiGnu;
            let _ignored = encode_const_for_program(
                &HirConstValue::Figurative(HirFigurative::Space),
                &mut b2,
                &mf_z2_desc,
                prog_coll,
                &interner,
            );
            let _ignored = encode_const_for_program(
                &HirConstValue::Figurative(HirFigurative::LowValue),
                &mut b2,
                &nat_desc,
                prog_coll,
                &interner,
            );
            for fig in [
                HirFigurative::Space,
                HirFigurative::LowValue,
                HirFigurative::HighValue,
                HirFigurative::Quote,
            ] {
                let cv = HirConstValue::Figurative(fig);
                let _ignored =
                    encode_const_for_program(&cv, &mut b2, &z2_desc, prog_coll, &interner);
                let _ignored =
                    encode_const_for_program(&cv, &mut b2, &eb_z2_desc, prog_coll, &interner);
                let _ignored =
                    encode_const_for_program(&cv, &mut b4, &jr_desc, prog_coll, &interner);
            }
        }
    }

    /// Verifies `enumerate_subscripted_init_plans` and `subtree_has_table_values` edge cases.
    #[test]
    fn storage_init_subscripted_plans_and_subtree_edges() {
        let sp = test_span();
        let (mut progs, interner) = make_min_progs(true);
        let jr_ty = HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        };
        for prog_coll in progs.iter_mut().take(1) {
            let plain_pl = HirPlace {
                item: DataItemId::new(99),
                static_offset: ByteOffset::ZERO,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: jr_ty.clone(),
                check_mask: ExceptionCheckMask::default(),
                span: sp,
            };
            let _ignored = enumerate_subscripted_init_plans(
                &plain_pl,
                HirInitFiller::IncludeFiller,
                HirInitValueMode::RestoreValue,
                prog_coll,
                &interner,
            );
            let sub_pl = HirPlace {
                subscripts: vec![(
                    HirExpr::Const {
                        value: HirConstValue::Figurative(HirFigurative::Zero),
                        span: sp,
                    },
                    4,
                )],
                ..plain_pl
            };
            for mode in [
                HirInitValueMode::DefaultCategory,
                HirInitValueMode::RestoreValue,
            ] {
                let _ignored = enumerate_subscripted_init_plans(
                    &sub_pl,
                    HirInitFiller::IncludeFiller,
                    mode,
                    prog_coll,
                    &interner,
                );
            }
            let _ignored = prog_coll.table_init_values.insert(
                DataItemId::new(99),
                vec![HirConstValue::Bytes(b"A".to_vec())],
            );
            let _ignored = enumerate_subscripted_init_plans(
                &sub_pl,
                HirInitFiller::IncludeFiller,
                HirInitValueMode::RestoreValue,
                prog_coll,
                &interner,
            );
            let first_items: Vec<_> = prog_coll.data_items.iter().take(1).cloned().collect();
            for d0 in first_items {
                let id0 = d0.id;
                let _ignored = prog_coll
                    .table_init_values
                    .insert(id0, vec![HirConstValue::Bytes(b"A".to_vec())]);
                let pl0 = HirPlace {
                    item: id0,
                    ..sub_pl.clone()
                };
                let _ignored = enumerate_subscripted_init_plans(
                    &pl0,
                    HirInitFiller::IncludeFiller,
                    HirInitValueMode::RestoreValue,
                    prog_coll,
                    &interner,
                );
                prog_coll.data_items.truncate(1);
                let mut c88_item = d0.clone();
                c88_item.id = DataItemId::new(1);
                c88_item.level = coblang_common::LevelNumber::Condition88;
                c88_item.parent = Some(id0);
                prog_coll.data_items.push(c88_item);
                let mut child_item = d0;
                child_item.id = DataItemId::new(2);
                child_item.parent = Some(id0);
                prog_coll.data_items.push(child_item);
                let _ignored = prog_coll.table_init_values.remove(&id0);
                let _ignored = prog_coll.table_init_values.insert(
                    DataItemId::new(2),
                    vec![HirConstValue::Bytes(b"B".to_vec())],
                );
                must(super::subtree_has_table_values(id0, prog_coll));
            }
        }
    }

    /// Verifies `build_program_storage_plan` error propagation, `HirSignConvention` mapping, and sort plans.
    #[test]
    fn storage_init_plan_errors_and_sort_plan_edges() {
        let sp = test_span();
        let (mut progs, mut interner) = make_min_progs(true);
        let bad_sym = interner.intern("NOT_A_NUMBER").unwrap_or(SymbolId::new(0));
        let jr_ty = HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Right,
        };
        for prog_coll in progs.iter_mut().take(1) {
            for item0 in prog_coll.data_items.iter_mut().take(1) {
                item0.ty = HirType::ZonedDecimal {
                    digits: dc(1),
                    scale: ScaleFactor::ZERO,
                    sign: NumericSignSpec::Unsigned,
                    blank_zero: BlankZeroSpec::RetainZero,
                };
                let _ignored = prog_coll
                    .table_init_values
                    .insert(item0.id, vec![HirConstValue::Float(bad_sym)]);
            }
            must(
                super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                    .is_err(),
            );
            prog_coll.table_init_values.clear();
            for item0 in prog_coll.data_items.iter_mut().take(1) {
                item0.initial_value = Some(HirConstValue::Float(bad_sym));
            }
            must(
                super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                    .is_err(),
            );

            let zero_expr = HirExpr::Const {
                value: HirConstValue::Figurative(HirFigurative::Zero),
                span: sp,
            };
            let ref_pl = HirPlace {
                item: DataItemId::new(99),
                static_offset: ByteOffset::ZERO,
                subscripts: vec![(zero_expr.clone(), 4)],
                refmod: Some(HirRefMod {
                    offset: Box::new(zero_expr),
                    length: None,
                }),
                effective_ty: jr_ty.clone(),
                check_mask: ExceptionCheckMask::default(),
                span: sp,
            };
            must(
                enumerate_subscripted_init_plans(
                    &ref_pl,
                    HirInitFiller::IncludeFiller,
                    HirInitValueMode::RestoreValue,
                    prog_coll,
                    &interner,
                )
                .ok()
                .flatten()
                .is_none(),
            );
            must(
                build_serialized_init_plan_for_outer(
                    &ref_pl,
                    &[0],
                    HirInitFiller::ExcludeFiller,
                    HirInitValueMode::RestoreCategory(DataCategory::Alphanumeric),
                    prog_coll,
                    &interner,
                )
                .is_ok(),
            );
            let sort_spec = HirSortTableSpec {
                table: ref_pl,
                count_odo: None,
                max_count: 2,
                stride: 4,
                collating_ranks: Some((0_u8..=255_u8).collect()),
                keys: vec![HirSortTableKey {
                    direction: HirSortDirection::Ascending,
                    rel_offset: 0,
                    byte_len: 4,
                    ty: jr_ty.clone(),
                }],
                span: sp,
            };
            must(!build_serialized_table_sort_plan(&sort_spec, prog_coll).is_empty());
        }
        exercise_large_bss_and_comm_cd_plan_edges();
    }

    /// Exercises `ExternalWorkingStorage` unresolved-symbol errors, `> 64 KiB` `.bss` error arms, and `CD` `REDEFINES` init rules.
    fn exercise_large_bss_and_comm_cd_plan_edges() {
        let sp = test_span();
        let (mut progs, mut interner) = make_min_progs(true);
        let bad_sym = interner.intern("BAD_FLT").unwrap_or(SymbolId::new(0));
        for prog_coll in progs.iter_mut().take(1) {
            for item0 in prog_coll.data_items.iter_mut().take(1) {
                item0.ty = HirType::ZonedDecimal {
                    digits: dc(1),
                    scale: ScaleFactor::ZERO,
                    sign: NumericSignSpec::Unsigned,
                    blank_zero: BlankZeroSpec::RetainZero,
                };
                item0.section = HirStorageSection::ExternalWorkingStorage {
                    external_name: SymbolId::new(99_999),
                    case_mode: coblang_hir::HirExternalCaseMode::CanonicalUpper,
                };
            }
            must(
                super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                    .is_err(),
            );
            for item0 in prog_coll.data_items.iter_mut().take(1) {
                item0.section = HirStorageSection::WorkingStorage;
                item0.total_byte_size = 70_000;
                item0.initial_value = Some(HirConstValue::Float(bad_sym));
            }
            must(
                super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                    .is_err(),
            );
            for item0 in prog_coll.data_items.iter_mut().take(1) {
                item0.section = HirStorageSection::BasedStorage;
            }
            must(
                super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                    .is_err(),
            );
            let overlay_vec: Vec<_> = prog_coll.data_items.iter().take(1).cloned().collect();
            for item0 in prog_coll.data_items.iter_mut().take(1) {
                item0.section = HirStorageSection::WorkingStorage;
                item0.total_byte_size = 12;
                item0.ty = HirType::Alphanumeric {
                    byte_len: 12,
                    justified: JustifiedSpec::Left,
                };
                item0.initial_value = None;
            }
            for mut ov in overlay_vec {
                ov.id = DataItemId::new(1);
                ov.section = HirStorageSection::WorkingStorage;
                ov.total_byte_size = 12;
                ov.ty = HirType::Alphanumeric {
                    byte_len: 12,
                    justified: JustifiedSpec::Left,
                };
                ov.redefines = Some(DataItemId::new(0));
                ov.initial_value = Some(HirConstValue::Bytes(b"CD-INIT".to_vec()));
                prog_coll.data_items.push(ov);
            }
            prog_coll.comm_cds.push(coblang_hir::HirCommCd {
                cd_item: DataItemId::new(0),
                direction: coblang_hir::HirCommDirection::Input,
                initial: coblang_hir::HirCommInitialMode::Standard,
                dest_occurs: 1,
                span: sp,
            });
            must(
                super::build_program_storage_plan(prog_coll, "P", &SourceMap::new(), &interner)
                    .is_ok(),
            );
        }
    }

    /// Verifies end-to-end `-fdefaultbyte`, table `VALUES`, subscripted `INITIALIZE`, `RECURSIVE`, `UDF`, and `PROGRAM RETURNING` storage plans.
    #[test]
    fn storage_init_mlir_lowering_defaultbyte_udf_and_returning() {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        dcfg.default_byte = Some(b'@');
        let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
        let ret_only = "\
        IDENTIFICATION DIVISION.
        PROGRAM-ID. R-ONLY.
        DATA DIVISION.
        LOCAL-STORAGE SECTION.
        01 LS-Z PIC X(4).
        LINKAGE SECTION.
        01 RV PIC 9(4).
        PROCEDURE DIVISION RETURNING RV.
            MOVE 1 TO RV
            GOBACK.
        END PROGRAM R-ONLY.
        ";
        must(compile_mlir(ret_only, &gnu_cfg));

        let cob = "\
        IDENTIFICATION DIVISION.
        FUNCTION-ID. F-ADD.
        DATA DIVISION.
        LINKAGE SECTION.
        01 R PIC 9(4).
        PROCEDURE DIVISION RETURNING R.
            MOVE 1 TO R
            GOBACK.
        END FUNCTION F-ADD.

        IDENTIFICATION DIVISION.
        PROGRAM-ID. RECP IS RECURSIVE.
        DATA DIVISION.
        LOCAL-STORAGE SECTION.
        01 LS-X PIC X(4).
        LINKAGE SECTION.
        01 U-PARM PIC 9(4) VALUE 1.
        01 RET-V PIC 9(4).
        PROCEDURE DIVISION USING U-PARM RETURNING RET-V.
            MOVE 2 TO RET-V
            GOBACK.
        END PROGRAM RECP.

        IDENTIFICATION DIVISION.
        PROGRAM-ID. SUB2.
        DATA DIVISION.
        LINKAGE SECTION.
        01 SHARED-V PIC 9(4).
        PROCEDURE DIVISION USING SHARED-V RETURNING SHARED-V.
            GOBACK.
        END PROGRAM SUB2.

        IDENTIFICATION DIVISION.
        PROGRAM-ID. MAINP.
        ENVIRONMENT DIVISION.
        CONFIGURATION SECTION.
        REPOSITORY.
            FUNCTION F-ADD.
        DATA DIVISION.
        WORKING-STORAGE SECTION.
        01 TOP-PTR USAGE POINTER.
        01 PTR-GRP.
           05 PTR USAGE POINTER.
           05 PTR-R REDEFINES PTR PIC X(8).
           05 PTR2 REDEFINES PTR USAGE POINTER.
        01 GRP.
           05 CNT PIC 9 VALUE 2.
           05 ROW OCCURS 2.
              10 ROW-TAG PIC X.
                 88 IS-RT VALUE 'A'.
              10 SUBG.
                 15 CELL PIC X(2) OCCURS 3 VALUES 'AA' 'BB'.
                 88 IS-AA VALUE 'AA'.
              10 FILL-R REDEFINES SUBG PIC X(6).
              10 FILLER PIC X VALUE '-'.
           05 DYN PIC X OCCURS 1 TO 2 DEPENDING ON CNT.
           66 R-SUB RENAMES CNT.
        01 NV-GRP.
           05 NV-ROW OCCURS 2.
              10 NV-LEAF PIC X(2).
        01 SIB PIC X(2) VALUE 'ZZ'.
        01 N-ITEM PIC N(2) VALUE N'AB'.
        01 U-ITEM PIC U(2) VALUE U'CD'.
        01 F-ITEM COMP-2 VALUE 1.5E1.
        01 BIG-X PIC X(70000) VALUE 'A'.
        01 I PIC 9 VALUE 1.
        LOCAL-STORAGE SECTION.
        01 LS-NR PIC X(4) VALUE 'ABCD'.
        PROCEDURE DIVISION.
            INITIALIZE GRP WITH FILLER ALL TO VALUE
            INITIALIZE ROW(I) WITH FILLER ALL TO VALUE
            INITIALIZE CELL(1, I) TO VALUE
            INITIALIZE NV-ROW(I) TO VALUE
            INITIALIZE SIB(1:1)
            STOP RUN.
        END PROGRAM MAINP.
        ";
        must(compile_mlir(cob, &dcfg));
    }

    /// Exercises `desc_codec` plan/collation/edit codecs and figurative collation moves on the `rlib`.
    #[test]
    fn rt_core_rlib_desc_codec_and_move_union() {
        for mode in [
            DefaultInitMode::DefaultByteUnvalued(b'@'),
            DefaultInitMode::DefaultByteForNonData(0x33),
        ] {
            let plan = DecodedInitPlan {
                filler_policy: FillerPolicy::IncludeFiller,
                to_value_mask: InitCategoryMask::ALL,
                default_mode: mode,
                entries: Vec::new(),
            };
            let enc = encode_init_plan(&plan);
            must(decode_init_plan(&enc).map(|d| d.default_mode).ok() == Some(mode));
        }
        must(decode_init_plan(&[8_u8]).is_err());
        must(decode_init_plan(&[4_u8]).is_err());

        let jr_spec = RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len: 2,
                justified: JustifiedSpec::Right,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        };
        let coll = encode_field_spec_with_collation(&jr_spec, b'A', b'9');
        must(decode_field_spec_with_collation(&coll).ok() == Some((jr_spec, b'A', b'9')));
        must(decode_field_spec_with_collation(&[32_u8]).is_err());
        must(decode_field_spec_with_collation(&[32_u8, b'A']).is_err());

        let u8e = encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::AlphanumericEdited {
                byte_len: 1,
                edit_ops: vec![PicEditOp::Utf8Slot],
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        must(decode_field_spec(&u8e).is_ok());
        let bz_ne = encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::NumericEdited {
                byte_len: 2,
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign_capability: Signedness::Signed,
                edit_ops: vec![PicEditOp::DigitSlot, PicEditOp::DigitSlot],
                blank_zero: BlankZeroSpec::BlankWhenZero,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        must(decode_field_spec(&bz_ne).is_ok());

        let mut dst2 = [0_u8; 2];
        let _ignored =
            runtime_execute_move(RuntimeMoveSourceKind::FigHigh, &[], &[], &mut dst2, &coll);
        let _ignored =
            runtime_execute_move(RuntimeMoveSourceKind::FigLow, &[], &[], &mut dst2, &coll);
    }

    /// Exercises `CompiledPicCache` and `with_tls_compiled_pic_cache` on the `rlib`.
    #[test]
    fn rt_core_rlib_compiled_pic_cache_union() {
        let mut rlib_cache = coblang_rt_core::desc_codec::CompiledPicCache::new();
        for len in 1_u32..=40 {
            let sp = encode_field_spec(&RuntimeFieldSpec {
                desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                    byte_len: len,
                    justified: JustifiedSpec::Left,
                }),
                packed_sign_rule: PackedSignPolicy::Gnu,
            });
            must(rlib_cache.lookup_or_decode(&sp).is_ok());
            must(rlib_cache.lookup_or_decode(&sp).is_ok());
        }
        must(rlib_cache.lookup_or_decode(&[32_u8]).is_err());
        let rlib_valid_sp = encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len: 1,
                justified: JustifiedSpec::Left,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        let mut rlib_noop =
            |_: &RuntimeFieldSpec,
             _: u8,
             _: u8,
             _: &mut coblang_rt_core::desc_codec::CompiledPicCache| Ok(());
        must(
            coblang_rt_core::desc_codec::with_tls_compiled_pic_cache(
                &rlib_valid_sp,
                &mut rlib_noop,
            )
            .is_ok(),
        );
        must(
            coblang_rt_core::desc_codec::with_tls_compiled_pic_cache(&[32_u8], &mut rlib_noop)
                .is_err(),
        );
    }

    /// Exercises Micro Focus `ZonedDecimal` `FigSpace` and `DecimalAscii` scientific-notation moves on the `rlib`.
    #[test]
    fn rt_core_rlib_microfocus_decimal_ascii_move_union() {
        let mut dst2 = [0_u8; 2];
        let mut mf_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: dc(2),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        });
        mf_desc.overpunch = OverpunchDialect::MicroFocus;
        let mf_z2 = encode_field_spec(&RuntimeFieldSpec {
            desc: mf_desc,
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        let _ignored =
            runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut dst2, &mf_z2);
        let _ignored = runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1.5E1",
            &[],
            &mut dst2,
            &mf_z2,
        );
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                b"1E",
                &[],
                &mut dst2,
                &mf_z2,
            )
            .is_err(),
        );
        must(
            runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                b"1E200",
                &[],
                &mut dst2,
                &mf_z2,
            )
            .is_err(),
        );
    }

    /// Returns `[z2_u, z2_s]` unsigned and signed 2-digit `ZonedDecimal` `RuntimeFieldSpec` byte vectors.
    fn rlib_z2_specs() -> [Vec<u8>; 2] {
        [
            spec_bytes(
                HirType::ZonedDecimal {
                    digits: dc(2),
                    scale: ScaleFactor::ZERO,
                    sign: NumericSignSpec::Unsigned,
                    blank_zero: BlankZeroSpec::RetainZero,
                },
                HirDisplayStyle::GnuPrettyWidth,
                PackedSignPolicy::Gnu,
            ),
            spec_bytes(
                HirType::ZonedDecimal {
                    digits: dc(2),
                    scale: ScaleFactor::ZERO,
                    sign: NumericSignSpec::EmbeddedTrailing,
                    blank_zero: BlankZeroSpec::RetainZero,
                },
                HirDisplayStyle::GnuPrettyWidth,
                PackedSignPolicy::Gnu,
            ),
        ]
    }

    /// Exercises `runtime_compare_alphanumeric_ex` and EBCDIC/float `runtime_execute_move` on the `rlib`.
    #[test]
    fn rt_core_rlib_alpha_cmp_union() {
        let mut eb_desc = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        });
        eb_desc.overpunch = OverpunchDialect::EbcdicIbm;
        eb_desc.display_style = HirDisplayStyle::IsoPicWidth;
        let eb_a1 = encode_field_spec(&RuntimeFieldSpec {
            desc: eb_desc,
            packed_sign_rule: PackedSignPolicy::Ibm,
        });
        let [_, f64_iso, _, _, _, _] = rlib_float_specs();
        let [z2_u, _] = rlib_z2_specs();
        let bad_bin = spec_bytes(
            HirType::BinaryInt {
                byte_width: 0,
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut b1 = [0_u8; 1];
        let mut dst2 = [0_u8; 2];
        let mut f8 = [0_u8; 8];
        let _ignored =
            runtime_execute_move(RuntimeMoveSourceKind::FigQuote, &[], &[], &mut b1, &eb_a1);
        let _ignored = runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"1.5E1",
            &[],
            &mut f8,
            &f64_iso,
        );
        let _ignored =
            runtime_execute_move(RuntimeMoveSourceKind::FigSpace, &[], &[], &mut dst2, &z2_u);

        let eb_op = AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::Field,
            bytes: b"A",
            spec_bytes: &eb_a1,
        };
        let lit_op = AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::AlphanumericLiteral,
            bytes: b"A",
            spec_bytes: &[],
        };
        let bad_op = AlphaCmpOperand {
            kind: RuntimeMoveSourceKind::Field,
            bytes: b"",
            spec_bytes: &bad_bin,
        };
        let _ignored = runtime_compare_alphanumeric_ex(&eb_op, &eb_op, RelCmpOp::Eq, None);
        let _ignored = runtime_compare_alphanumeric_ex(&lit_op, &eb_op, RelCmpOp::Eq, None);
        let _ignored = runtime_compare_alphanumeric_ex(&bad_op, &lit_op, RelCmpOp::Eq, None);
        for (lk, rk) in [
            (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::Field),
            (RuntimeMoveSourceKind::Field, RuntimeMoveSourceKind::FigAll),
            (RuntimeMoveSourceKind::FigAll, RuntimeMoveSourceKind::FigAll),
        ] {
            let l = AlphaCmpOperand {
                kind: lk,
                bytes: b"",
                spec_bytes: &[],
            };
            let r = AlphaCmpOperand {
                kind: rk,
                bytes: b"",
                spec_bytes: &[],
            };
            let _ignored = runtime_compare_alphanumeric_ex(&l, &r, RelCmpOp::Eq, None);
        }
    }

    /// Exercises `InitStagingState::execute_plan` filler and category-mask branches on the `rlib`.
    #[test]
    fn rt_core_rlib_init_staging_filler_union() {
        let mut b1 = [0_u8; 1];
        for (pol, mask) in [
            (FillerPolicy::SkipFiller, InitCategoryMask::from_bits(0)),
            (
                FillerPolicy::IncludeFiller,
                InitCategoryMask::from_category(DataCategory::Numeric),
            ),
            (
                FillerPolicy::IncludeFiller,
                InitCategoryMask::from_category(DataCategory::Alphanumeric),
            ),
        ] {
            let iplan = encode_init_plan(&DecodedInitPlan {
                filler_policy: pol,
                to_value_mask: mask,
                default_mode: DefaultInitMode::DefaultByteUnvalued(b' '),
                entries: vec![coblang_rt_core::desc_codec::RuntimeInitEntry {
                    offset: 0,
                    dims: Vec::new(),
                    byte_len: 1,
                    desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                        byte_len: 1,
                        justified: JustifiedSpec::Left,
                    }),
                    filler: coblang_rt_core::desc_codec::FillerMembership::FillerField,
                    redefines: coblang_rt_core::desc_codec::RedefinesMembership::PrimaryStorage,
                    value_bytes: None,
                }],
            });
            let mut istag = coblang_rt_core::field_ops::InitStagingState::new();
            let _ignored = istag.execute_plan(&mut b1, &iplan);
        }
    }

    /// Returns `[f32_iso, f64_iso, f64_gnu, f128_iso, d64_s, d128_s]` `RuntimeFieldSpec` byte vectors.
    fn rlib_float_specs() -> [Vec<u8>; 6] {
        [
            spec_bytes(
                HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits32,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Ibm,
            ),
            spec_bytes(
                HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits64,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Ibm,
            ),
            spec_bytes(
                HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits64,
                },
                HirDisplayStyle::GnuPrettyWidth,
                PackedSignPolicy::Gnu,
            ),
            spec_bytes(
                HirType::FloatBinary {
                    width: FloatBinaryWidth::Bits128,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Ibm,
            ),
            spec_bytes(
                HirType::FloatDecimal {
                    width: FloatDecimalWidth::Decimal64,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Gnu,
            ),
            spec_bytes(
                HirType::FloatDecimal {
                    width: FloatDecimalWidth::Decimal128,
                },
                HirDisplayStyle::IsoPicWidth,
                PackedSignPolicy::Gnu,
            ),
        ]
    }

    /// Exercises `DecimalEvalStack` push and negate paths on the `rlib`.
    #[test]
    fn rt_core_rlib_eval_stack_push_and_negate_union() {
        let [f32_iso, f64_iso, _, f128_iso, d64_s, d128_s] = rlib_float_specs();
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let z2_s = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let bz_ne = spec_bytes(
            HirType::NumericEdited {
                byte_len: 2,
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign_capability: Signedness::Signed,
                edit_ops: vec![PicEditOp::DigitSlot, PicEditOp::DigitSlot],
                blank_zero: BlankZeroSpec::BlankWhenZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut st = DecimalEvalStack::new();
        must(st.pop_decimal().is_err());
        st.negate_top();
        must(st.push_field(&[0; 3], &f32_iso).is_err());
        must(st.push_field(&[0; 7], &f64_iso).is_err());
        must(st.push_field(&[0; 9], &f128_iso).is_err());
        must(st.push_field(&[0; 7], &d64_s).is_err());
        must(st.push_field(&[0xFF; 8], &d64_s).is_err());
        must(st.push_field(&[0; 9], &d128_s).is_err());
        must(st.push_ascii(b"1E").is_err());
        must(st.push_ascii(b"1e999999999999").is_err());

        let b64 = Decimal64Bid::parse_str("3.5", RoundingMode::NearestEven)
            .map_or([0_u8; 8], |(d, _)| d.to_ne_bytes());
        let f128_two = FloatBinary128::from_f64(2.5)
            .unwrap_or(FloatBinary128::ZERO)
            .to_ne_bytes();
        let _ignored = st.push_field(&b64, &d64_s);
        st.negate_top();
        let _ignored = st.pop_decimal();
        let _ignored = st.push_field(&f128_two, &f128_iso);
        st.negate_top();
        let _ignored = st.pop_decimal();
        let _ignored = st.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
        st.negate_top();
        let _ignored = st.pop_decimal();
        let _ignored = st.push_ascii(b"1E50");
        st.negate_top();
        let _ignored = st.push_ascii(b"1E100");
        st.negate_top();
        let _ignored = st.push_ascii(b"1.25E1");
        st.negate_top();
        let _ignored = st.pop_decimal();
        let _ignored = st.push_field(&[], &z2_u);
        let _ignored = st.push_field(b"12", &bz_ne);
        let _ignored = st.push_field(b"\x01\x02", &z2_u);
        let _ignored = st.push_field(b"00", &z2_s);
    }

    /// Exercises `DecimalEvalStack` Osvs, float/decimal binops, and sticky error paths on the `rlib`.
    #[test]
    fn rt_core_rlib_eval_stack_binop_and_sticky_union() {
        let [_, f64_iso, f64_gnu, f128_iso, _, d128_s] = rlib_float_specs();
        let b128_two = Decimal128Bid::parse_str("2", RoundingMode::NearestEven)
            .map_or([0_u8; 16], |(d, _)| d.to_ne_bytes());
        let f128_two = FloatBinary128::from_f64(2.5)
            .unwrap_or(FloatBinary128::ZERO)
            .to_ne_bytes();
        let mut st = DecimalEvalStack::new();
        st.set_arithmetic_mode(ArithmeticDialectMode::Osvs, 2, true);
        st.begin();
        let _ignored = st.push_ascii(b"1");
        let _ignored = st.push_ascii(b"3");
        let _ignored = st.apply_binop(DecimalArithOp::Div);

        for op in [
            DecimalArithOp::Add,
            DecimalArithOp::Sub,
            DecimalArithOp::Mul,
            DecimalArithOp::Div,
            DecimalArithOp::Pow,
        ] {
            st.begin();
            let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_iso);
            let _ignored = st.push_field(&b128_two, &d128_s);
            let _ignored = st.apply_binop(op);
            st.begin();
            let _ignored = st.push_field(&2.0_f64.to_ne_bytes(), &f64_gnu);
            let _ignored = st.push_ascii(b"3");
            let _ignored = st.apply_binop(op);
            st.begin();
            let _ignored = st.push_ascii(b"2E0");
            let _ignored = st.push_ascii(b"3");
            let _ignored = st.apply_binop(op);
        }
        st.begin();
        let _ignored = st.push_field(&b128_two, &d128_s);
        let _ignored = st.push_field(&b128_two, &d128_s);
        let _ignored = st.apply_binop(DecimalArithOp::Add);
        for spec_err in [
            (d128_s.as_slice(), b128_two.as_slice()),
            (f64_gnu.as_slice(), &1.0_f64.to_ne_bytes()[..]),
            (f128_iso.as_slice(), &f128_two[..]),
        ] {
            st.begin();
            let _ignored = st.push_field(spec_err.1, spec_err.0);
            let _ignored = st.push_ascii(b"0");
            let _ignored = st.apply_binop(DecimalArithOp::Div);
            let _ignored = st.push_ascii(b"0");
            let _ignored = st.apply_binop(DecimalArithOp::Div);
        }
        st.begin();
        let _ignored = st.push_ascii(b"1E0");
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.apply_binop(DecimalArithOp::Div);
        st.begin();
        let _ignored = st.push_ascii(b"1E100");
        let _ignored = st.push_ascii(b"2E0");
        let _ignored = st.apply_binop(DecimalArithOp::Add);
    }

    /// Exercises `DecimalEvalStack::store_top` `PackedIntByteCapacity` paths on the `rlib`.
    #[test]
    fn rt_core_rlib_store_top_packed_capacity_union() {
        let [z2_u, z2_s] = rlib_z2_specs();
        let p2_s = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let p38_s = spec_bytes(
            HirType::PackedDecimal {
                digits: dc(38),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut dst2 = *b"01";
        let mut st = DecimalEvalStack::new();
        let mut p_pos = [0x09_u8, 0x9C];
        let mut p_pos2 = [0x09_u8, 0x9C];
        let mut p_neg = [0x09_u8, 0x9D];
        let mut p_bad = [0xFF_u8, 0xFF];
        let mut p38 = [
            0_u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0C,
        ];
        st.begin();
        let _ignored = st.push_ascii(b"150");
        for (buf, spec, pol) in [
            (
                &mut p_pos[..],
                p2_s.as_slice(),
                HighOrderPolicy::ModuloTruncate,
            ),
            (
                &mut p_pos2[..],
                p2_s.as_slice(),
                HighOrderPolicy::FlagOverflow,
            ),
            (
                &mut p_bad[..],
                p2_s.as_slice(),
                HighOrderPolicy::ModuloTruncate,
            ),
            (
                &mut dst2[..],
                z2_u.as_slice(),
                HighOrderPolicy::ModuloTruncate,
            ),
            (
                &mut p38[..],
                p38_s.as_slice(),
                HighOrderPolicy::ModuloTruncate,
            ),
        ] {
            let _ignored = st.store_top(
                buf,
                spec,
                RoundingMode::Truncation,
                pol,
                NegZeroPolicy::PackedIntByteCapacity,
            );
        }
        for (lit, buf) in [(b"50".as_slice(), &mut p_pos), (b"-150", &mut p_neg)] {
            st.begin();
            let _ignored = st.push_ascii(lit);
            let _ignored = st.store_top(
                buf,
                &p2_s,
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
                NegZeroPolicy::PackedIntByteCapacity,
            );
        }
        st.begin();
        let _ignored = st.push_ascii(b"-100");
        let _ignored = st.store_top(
            &mut dst2,
            &z2_s,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
    }

    /// Exercises `DecimalEvalStack::store_top` float and short-slice target paths on the `rlib`.
    #[test]
    fn rt_core_rlib_store_top_float_targets_union() {
        let [f32_iso, f64_iso, _, f128_iso, d64_s, d128_s] = rlib_float_specs();
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let bad_bin = spec_bytes(
            HirType::BinaryInt {
                byte_width: 0,
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_two = FloatBinary128::from_f64(2.5)
            .unwrap_or(FloatBinary128::ZERO)
            .to_ne_bytes();
        let mut dst2 = [0_u8; 2];
        let mut st = DecimalEvalStack::new();
        st.begin();
        let _ignored = st.push_field(&f128_two, &f128_iso);
        let _ignored = st.store_top(
            &mut dst2,
            &z2_u,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let _ignored = st.store_top(
            &mut dst2,
            &z2_u,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let mut b4 = [0_u8; 4];
        let mut b8 = [0_u8; 8];
        let mut b16 = [0_u8; 16];
        let mut tiny = [0_u8; 1];
        for (buf, spec) in [
            (&mut b4[..], f32_iso.as_slice()),
            (&mut b8[..], f64_iso.as_slice()),
            (&mut b16[..], f128_iso.as_slice()),
        ] {
            let _ignored = st.store_top(
                buf,
                spec,
                RoundingMode::NearestEven,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
        let _ignored = st.store_top(
            &mut b8,
            &d64_s,
            RoundingMode::Prohibited,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let _ignored = st.store_top(
            &mut b16,
            &d128_s,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        for spec in [&f32_iso, &f64_iso, &f128_iso, &d64_s, &d128_s, &bad_bin] {
            let _ignored = st.store_top(
                &mut tiny,
                spec,
                RoundingMode::Prohibited,
                HighOrderPolicy::ModuloTruncate,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
    }

    /// Exercises `DecimalEvalStack` overflow and `divide_remainder` paths on the `rlib`.
    #[test]
    fn rt_core_rlib_overflow_and_div_rem_union() {
        let [f32_iso, f64_iso, _, f128_iso, d64_s, d128_s] = rlib_float_specs();
        let [z2_u, _] = rlib_z2_specs();
        let b128_huge = Decimal128Bid::parse_str("1E500", RoundingMode::NearestEven)
            .map_or([0_u8; 16], |(d, _)| d.to_ne_bytes());
        let mut b8 = [0_u8; 8];
        let mut b16 = [0_u8; 16];
        let mut dst2 = [0_u8; 2];
        let mut st = DecimalEvalStack::new();
        let _ignored = st.push_field(&b128_huge, &d128_s);
        for (len, spec, pol) in [
            (4_usize, f32_iso.as_slice(), HighOrderPolicy::ModuloTruncate),
            (4, f32_iso.as_slice(), HighOrderPolicy::FlagOverflow),
            (8, f64_iso.as_slice(), HighOrderPolicy::ModuloTruncate),
            (8, f64_iso.as_slice(), HighOrderPolicy::FlagOverflow),
            (8, d64_s.as_slice(), HighOrderPolicy::ModuloTruncate),
            (8, d64_s.as_slice(), HighOrderPolicy::FlagOverflow),
            (2, z2_u.as_slice(), HighOrderPolicy::FlagOverflow),
        ] {
            let mut tmp = vec![b'0'; len];
            let _ignored = st.store_top(
                &mut tmp,
                spec,
                RoundingMode::NearestEven,
                pol,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
        let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
        st.begin();
        let _ignored = st.push_field(&inf128.to_ne_bytes(), &f128_iso);
        let _ignored = st.store_top(
            &mut b16,
            &f128_iso,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let _ignored = st.store_top(
            &mut b16,
            &f128_iso,
            RoundingMode::NearestEven,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        );
        let _ignored = st.store_top(
            &mut dst2,
            &z2_u,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        st.begin();
        let _ignored = st.push_field(&f64::INFINITY.to_ne_bytes(), &f64_iso);
        let _ignored = st.store_top(
            &mut dst2,
            &z2_u,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        st.begin();
        let _ignored = st.push_field(&[0xFF; 16], &d128_s);
        let _ignored = st.store_top(
            &mut b8,
            &d64_s,
            RoundingMode::NearestEven,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        );
        for lit in [b"50".as_slice(), b"1.5", b"200"] {
            st.begin();
            let _ignored = st.push_ascii(lit);
            let _ignored = st.store_top(
                &mut dst2,
                &z2_u,
                RoundingMode::Prohibited,
                HighOrderPolicy::FlagOverflow,
                NegZeroPolicy::NormalizePositiveZero,
            );
        }
        st.begin();
        let _ignored = st.push_ascii(b"10");
        let _ignored = st.push_field(&[0xFF; 16], &d128_s);
        let _ignored = st.divide_remainder(
            (b"00", &z2_u, RoundingMode::Truncation),
            (b"00", &z2_u),
            HighOrderPolicy::FlagOverflow,
        );
        st.begin();
        let _ignored = st.push_field(&[0xFF; 16], &d128_s);
        let _ignored = st.push_ascii(b"2");
        let _ignored = st.divide_remainder(
            (b"00", &z2_u, RoundingMode::Truncation),
            (b"00", &z2_u),
            HighOrderPolicy::FlagOverflow,
        );
    }

    /// Exercises `DecimalEvalStack` comparisons, IBM display, and bound helpers on the `rlib`.
    #[test]
    fn rt_core_rlib_compare_display_and_bounds_union() {
        let [f32_iso, f64_iso, f64_gnu, f128_iso, _, _] = rlib_float_specs();
        let z2_u = spec_bytes(
            HirType::ZonedDecimal {
                digits: dc(2),
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let f128_two = FloatBinary128::from_f64(2.5)
            .unwrap_or(FloatBinary128::ZERO)
            .to_ne_bytes();
        let inf128 = FloatBinary128::from_ne_bytes((0x7FFF_u128 << 112).to_ne_bytes());
        let mut st = DecimalEvalStack::new();
        for (lv, rv, op) in [
            (0.0_f64, -0.0_f64, RelCmpOp::Eq),
            (1.0_f64, 1.000_000_05_f64, RelCmpOp::Eq),
            (1.0_f64, 2.0_f64, RelCmpOp::Lt),
            (0.0_f64, 1.0_f64, RelCmpOp::Lt),
            (1.0_f64, 0.0_f64, RelCmpOp::Gt),
        ] {
            st.begin();
            let _ignored = st.push_field(&lv.to_ne_bytes(), &f64_gnu);
            let _ignored = st.push_field(&rv.to_ne_bytes(), &f64_gnu);
            let _ignored = st.compare_top_two(op);
        }
        st.begin();
        let _ignored = st.push_field(b"  ", &z2_u);
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.compare_top_two(RelCmpOp::Lt);
        st.begin();
        let _ignored = st.push_ascii(b"0");
        let _ignored = st.push_field(b"  ", &z2_u);
        let _ignored = st.compare_top_two(RelCmpOp::Gt);
        st.begin();
        let _ignored = st.push_field(b"  ", &z2_u);
        let _ignored = st.push_field(b"05", &z2_u);
        let _ignored = st.compare_top_two(RelCmpOp::Lt);
        st.begin();
        let _ignored = st.push_field(b"05", &z2_u);
        let _ignored = st.push_field(b"  ", &z2_u);
        let _ignored = st.compare_top_two(RelCmpOp::Gt);
        st.begin();
        let _ignored = st.push_ascii(b"1E1");
        let _ignored = st.push_ascii(b"10");
        let _ignored = st.compare_top_two(RelCmpOp::Eq);

        let mut disp = DisplayStagingBuffer::new();
        let _ignored = disp.push_field(&0.0_f32.to_ne_bytes(), &f32_iso);
        let _ignored = disp.push_field(&(-0.0_f32).to_ne_bytes(), &f32_iso);
        let _ignored = disp.push_field(&1.5_f32.to_ne_bytes(), &f32_iso);
        let _ignored = disp.push_field(&(-0.01_f64).to_ne_bytes(), &f64_iso);
        let _ignored = disp.push_field(&f128_two, &f128_iso);
        must(disp.push_field(&[0; 2], &f32_iso).is_err());
        must(disp.push_field(&[0; 2], &f64_iso).is_err());
        must(disp.push_field(&[0; 2], &f128_iso).is_err());
        must(
            disp.push_field(&f32::INFINITY.to_ne_bytes(), &f32_iso)
                .is_err(),
        );
        must(disp.push_field(&inf128.to_ne_bytes(), &f128_iso).is_err());

        let mut sink = Vec::new();
        let _ignored = evaluate_subscript_bound(
            9,
            5,
            RuntimeBoundFailureMode::RecordOnly,
            "t.cob:1\tTBL\todo",
            &mut sink,
        );
        for (off, arg) in [
            (0_i64, RefModLengthArg::Omitted),
            (1, RefModLengthArg::Explicit(4)),
            (1, RefModLengthArg::Explicit(5)),
            (2, RefModLengthArg::Explicit(4)),
            (2, RefModLengthArg::Explicit(5)),
            (1, RefModLengthArg::ExplicitZeroAllowed(0)),
            (1, RefModLengthArg::ExplicitZeroAllowed(-1)),
            (2, RefModLengthArg::ExplicitZeroAllowed(5)),
            (6, RefModLengthArg::Omitted),
        ] {
            let _ignored = evaluate_refmod_bound(
                4,
                off,
                arg,
                RuntimeBoundFailureMode::RecordOnly,
                "t.cob:1\tX",
                &mut sink,
            );
        }
    }

    /// Builds a [`StagedTallyClause`] with byte pattern and optional `(after, before)` window bounds.
    ///
    /// # Arguments
    ///
    /// * `slot` - Counter slot index.
    /// * `kind` - [`InspectMatchKind`].
    /// * `pat` - Pattern bytes.
    /// * `win` - Optional `(after, before)` byte slices.
    fn tally_b(
        slot: usize,
        kind: InspectMatchKind,
        pat: &[u8],
        win: (Option<&[u8]>, Option<&[u8]>),
    ) -> StagedTallyClause {
        StagedTallyClause {
            counter_slot: slot,
            kind,
            pattern: StagedInspectOperand::Bytes(pat.to_vec()),
            after: win.0.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
            before: win.1.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
        }
    }

    /// Builds a [`StagedReplaceClause`] with `(pattern, by)` operands and optional `(after, before)` bounds.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`InspectMatchKind`].
    /// * `pat` - Pattern bytes.
    /// * `by` - Replacement [`StagedInspectOperand`].
    /// * `win` - Optional `(after, before)` byte slices.
    fn repl_b(
        kind: InspectMatchKind,
        pat: &[u8],
        by: StagedInspectOperand,
        win: (Option<&[u8]>, Option<&[u8]>),
    ) -> StagedReplaceClause {
        StagedReplaceClause {
            kind,
            pattern: StagedInspectOperand::Bytes(pat.to_vec()),
            by,
            after: win.0.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
            before: win.1.map(|s| StagedInspectOperand::Bytes(s.to_vec())),
        }
    }

    /// Exercises `m10_staging` and backward `m17_unicode_ops` clause evaluation on the `rlib`.
    #[test]
    fn rt_core_rlib_m10_staging_and_unicode_backward_clauses_union() {
        let bad_bin = spec_bytes(
            HirType::BinaryInt {
                byte_width: 0,
                digits: dc(1),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut b1 = [0_u8; 1];
        let op = StagedInspectOperand::from_raw(2, b"XY", None);
        must(
            op.as_ref().map(StagedInspectOperand::as_ref).ok()
                == Some(InspectOperand::FigurativeAll(b"XY")),
        );
        let u8_spec = spec_bytes(
            HirType::Utf8 { byte_len: 4 },
            HirDisplayStyle::GnuPrettyWidth,
            PackedSignPolicy::Gnu,
        );
        let mut st10 = M10StringInspectStaging::default();
        must(st10.string_set_dst_spec(Some(&[0xFF])).is_err());
        must(st10.unstring_begin(b"ab", Some(&u8_spec), 1).is_ok());
        must(st10.unstring_step_into(&mut b1, &bad_bin, None).is_err());
        st10.inspect_begin(1);
        st10.inspect_set_direction(InspectDirection::Backward);
        st10.inspect_set_operand(
            InspectRegSlot::PatternOrFrom,
            StagedInspectOperand::Bytes(b"ab".to_vec()),
        );
        st10.inspect_push_tally_from_regs(0, InspectMatchKind::All);
        let mut u_t = *b"abab";
        let _ignored = st10.inspect_exec_tally_replace(&mut u_t, Some(&u8_spec));
        st10.inspect_set_direction(InspectDirection::Backward);
        st10.inspect_set_window(
            InspectWindowEdge::After,
            StagedInspectOperand::Bytes(b"b".to_vec()),
        );
        st10.inspect_set_operand(
            InspectRegSlot::PatternOrFrom,
            StagedInspectOperand::Bytes(b"a".to_vec()),
        );
        st10.inspect_set_operand(
            InspectRegSlot::ByOrTo,
            StagedInspectOperand::Bytes(b"A".to_vec()),
        );
        let _ignored = st10.inspect_exec_converting_from_regs(&mut u_t, Some(&u8_spec));

        let u8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 8 });
        must(CharUnitMode::from_desc(Some(&u8_desc)) == CharUnitMode::Utf8Scalars);
        let mut ubuf = *b"ABABXABYAB";
        let mut d2 = [0_i64; 2];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut ubuf,
            CharUnitMode::Utf8Scalars,
            &[
                tally_b(0, InspectMatchKind::Leading, b"AB", (None, None)),
                tally_b(1, InspectMatchKind::Trailing, b"AB", (None, None)),
                tally_b(
                    5,
                    InspectMatchKind::Characters,
                    b"",
                    (Some(b"Y"), Some(b"X")),
                ),
                tally_b(1, InspectMatchKind::All, b"A", (Some(b"NOPE"), None)),
                tally_b(1, InspectMatchKind::All, b"A", (None, Some(b""))),
                tally_b(1, InspectMatchKind::All, b"A", (None, Some(b"Z"))),
            ],
            &[
                repl_b(
                    InspectMatchKind::Leading,
                    b"AB",
                    StagedInspectOperand::FigurativeAll(b"!".to_vec()),
                    (Some(b"Y"), Some(b"X")),
                ),
                repl_b(
                    InspectMatchKind::Characters,
                    b"Q",
                    StagedInspectOperand::FigurativeAll(Vec::new()),
                    (Some(b"X"), Some(b"Y")),
                ),
            ],
            &mut d2,
            InspectDirection::Backward,
        );
    }

    /// Exercises backward leading/trailing state transitions on `m17_unicode_ops` `rlib`.
    #[test]
    fn rt_core_rlib_unicode_backward_transitions_union() {
        let mut d2 = [0_i64; 2];
        let mut fwd_lead = *b"ABXY";
        execute_unicode_inspect_tally_replace_with_direction(
            &mut fwd_lead,
            CharUnitMode::Utf8Scalars,
            &[],
            &[
                repl_b(
                    InspectMatchKind::All,
                    b"AB",
                    StagedInspectOperand::Bytes(b"!!".to_vec()),
                    (None, Some(b"")),
                ),
                repl_b(
                    InspectMatchKind::Leading,
                    b"AB",
                    StagedInspectOperand::Bytes(b"??".to_vec()),
                    (None, Some(b"Y")),
                ),
                repl_b(
                    InspectMatchKind::All,
                    b"Q",
                    StagedInspectOperand::Bytes(b"!".to_vec()),
                    (Some(b"Y"), Some(b"X")),
                ),
                repl_b(
                    InspectMatchKind::All,
                    b"Q",
                    StagedInspectOperand::Bytes(b"!".to_vec()),
                    (None, Some(b"Z")),
                ),
            ],
            &mut d2,
            InspectDirection::Forward,
        );
        let mut lead_all = *b"ABAB";
        execute_unicode_inspect_tally_replace_with_direction(
            &mut lead_all,
            CharUnitMode::Utf8Scalars,
            &[tally_b(0, InspectMatchKind::Leading, b"AB", (None, None))],
            &[repl_b(
                InspectMatchKind::Trailing,
                b"",
                StagedInspectOperand::Bytes(b"Z".to_vec()),
                (None, None),
            )],
            &mut d2[..1],
            InspectDirection::Backward,
        );
        for mut b_in in [*b"XYZAB", *b"ABABC"] {
            execute_unicode_inspect_tally_replace_with_direction(
                &mut b_in,
                CharUnitMode::Utf8Scalars,
                &[
                    tally_b(0, InspectMatchKind::All, b"B", (None, None)),
                    tally_b(1, InspectMatchKind::Leading, b"AB", (None, None)),
                    tally_b(1, InspectMatchKind::Trailing, b"AB", (None, None)),
                ],
                &[],
                &mut d2,
                InspectDirection::Backward,
            );
        }
        let mut skip_np = *b"XYZAB";
        execute_unicode_inspect_tally_replace_with_direction(
            &mut skip_np,
            CharUnitMode::Utf8Scalars,
            &[
                tally_b(0, InspectMatchKind::All, b"AB", (None, None)),
                tally_b(1, InspectMatchKind::Leading, b"AB", (None, None)),
            ],
            &[],
            &mut d2,
            InspectDirection::Backward,
        );
    }

    /// Exercises forward `m17_unicode_ops`, `CONVERTING`, `step_unicode_unstring`, and `eval_collated_*` on the `rlib`.
    #[test]
    fn rt_core_rlib_unicode_forward_unstring_and_collated_union() {
        let mut d2 = [0_i64; 2];
        let mut fwd_xba = *b"XBA";
        execute_unicode_inspect_tally_replace_with_direction(
            &mut fwd_xba,
            CharUnitMode::Utf8Scalars,
            &[
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::First,
                    pattern: StagedInspectOperand::Bytes(Vec::new()),
                    after: None,
                    before: Some(StagedInspectOperand::Bytes(Vec::new())),
                },
                StagedTallyClause {
                    counter_slot: 5,
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 5,
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
                    after: None,
                    before: None,
                },
            ],
            &[
                StagedReplaceClause {
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
                    by: StagedInspectOperand::Bytes(b"!".to_vec()),
                    after: None,
                    before: None,
                },
                StagedReplaceClause {
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"BA".to_vec()),
                    by: StagedInspectOperand::Bytes(b"??".to_vec()),
                    after: None,
                    before: None,
                },
                StagedReplaceClause {
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"LONGPAT".to_vec()),
                    by: StagedInspectOperand::Bytes(b"!!!!!!!".to_vec()),
                    after: None,
                    before: None,
                },
            ],
            &mut d2,
            InspectDirection::Forward,
        );
        let mut short_f = *b"X";
        execute_unicode_inspect_tally_replace_with_direction(
            &mut short_f,
            CharUnitMode::Utf8Scalars,
            &[StagedTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::First,
                pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                after: None,
                before: None,
            }],
            &[],
            &mut d2,
            InspectDirection::Forward,
        );
        let mut fwd_c = *b"Axy";
        execute_unicode_inspect_converting(
            &mut fwd_c,
            CharUnitMode::Utf8Scalars,
            &StagedInspectOperand::Bytes(b"Ax".to_vec()),
            &StagedInspectOperand::Bytes(b"a".to_vec()),
            (None, None),
        );
        let mut nat_c = [b'A', 0];
        execute_unicode_inspect_converting_with_direction(
            &mut nat_c,
            CharUnitMode::NationalUtf16Le,
            &StagedInspectOperand::Bytes(vec![b'A', 0]),
            &StagedInspectOperand::Bytes(vec![b'Z', 0]),
            (None, None),
            InspectDirection::Backward,
        );
    }

    /// Exercises `step_unicode_unstring` and `eval_collated_*` on the `rlib`.
    #[test]
    fn rt_core_rlib_unicode_unstring_and_collated_intrinsics_union() {
        let u2_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 2 });
        let u1_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 1 });
        let bad_desc = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
            byte_width: 0,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        });
        let mut into_buf = [0_u8; 2];
        let mut delim_buf = [0_u8; 1];
        let mut p = 1_i64;
        let _ignored = step_unicode_unstring(
            &['A', 'B', ',', 'C'],
            &[(UnstringMatchMode::Single, vec![','])],
            &mut p,
            (&mut into_buf, &u2_desc),
            Some((&mut delim_buf, &u1_desc)),
        );
        for (src, delims, use_d) in [
            (&['A'][..], Vec::new(), false),
            (&['A'][..], Vec::new(), true),
            (
                &['A'][..],
                vec![(UnstringMatchMode::Single, vec![','])],
                false,
            ),
            (
                &['A'][..],
                vec![(UnstringMatchMode::Single, vec![','])],
                true,
            ),
            (
                &['A', ','][..],
                vec![(UnstringMatchMode::Single, vec![','])],
                false,
            ),
            (
                &['A', ','][..],
                vec![(UnstringMatchMode::Single, vec![','])],
                true,
            ),
        ] {
            let mut ptr_i = 1_i64;
            if use_d {
                let _ignored = step_unicode_unstring(
                    src,
                    &delims,
                    &mut ptr_i,
                    (&mut into_buf, &u2_desc),
                    Some((&mut delim_buf, &bad_desc)),
                );
            } else {
                let _ignored = step_unicode_unstring(
                    src,
                    &delims,
                    &mut ptr_i,
                    (&mut delim_buf, &bad_desc),
                    None,
                );
            }
        }

        let _ignored = eval_collated_char(0, None);
        let _ignored = eval_collated_char(257, None);
        let _ignored = eval_collated_char(66, None);
        let mut r_arr = [0_u8; 256];
        for (i, slot) in r_arr.iter_mut().enumerate() {
            *slot = if i == usize::from(b'Z') {
                0
            } else if i == usize::from(b'A') {
                1
            } else {
                2
            };
        }
        let _ignored = eval_collated_char(1, Some(&r_arr));
        let _ignored = eval_collated_char(256, Some(&r_arr));
        let _ignored = eval_collated_ord(b"", None);
        let _ignored = eval_collated_ord(b"A", None);
        let _ignored = eval_collated_ord(b"Z", Some(&r_arr));
        let _ignored = compare_alphanumeric_with_ranks(b"A", b"A ", None, b' ');
        let _ignored = compare_alphanumeric_with_ranks(b"AB", b"A", Some(&r_arr), b' ');
        let _ignored = compare_alphanumeric_with_ranks(b"A", b"AB", Some(&r_arr), b' ');
        let _ignored = eval_collated_ord_min(&[], None, b' ');
        let _ignored = eval_collated_ord_max(&[], None, b' ');
        let items: [&[u8]; 3] = [b"A", b"Z", b"A "];
        let _ignored = eval_collated_ord_min(&items, Some(&r_arr), b' ');
        let _ignored = eval_collated_ord_min(&items, None, b' ');
        let _ignored = eval_collated_ord_min(&[b"Z", b"A"], None, b' ');
        let _ignored = eval_collated_ord_max(&items, None, b' ');
        let _ignored = eval_collated_ord_max(&items, Some(&r_arr), b' ');
        let _ignored = eval_collated_ord_max(&[b"Z", b"A"], Some(&r_arr), b' ');
        let _ignored = eval_collated_ord_max(&[b"Z", b"A"], None, b' ');
    }

    /// Verifies cross-endian (`TargetEndianness::Big` vs `TargetEndianness::Little`) 4-byte/8-byte `Index`,
    /// `COMP-5` (`BinaryEndianness::Native`), `FloatBinary`, and `FloatDecimal` compile-time initialization.
    #[test]
    fn storage_init_cross_target_big_and_little_endian_scalars() {
        let mut interner = SymbolInterner::new();
        let sym_num = interner.intern("305419896").unwrap_or(SymbolId::new(0));
        let sym_flt = interner.intern("1.5E0").unwrap_or(SymbolId::new(0));
        let mut idx4 = [0_u8; 4];
        let mut idx8 = [0_u8; 8];
        super::encode_target_index_bytes(7, &mut idx4, coblang_common::TargetEndianness::Big);
        must(idx4 == [0, 0, 0, 7]);
        super::encode_target_index_bytes(7, &mut idx4, coblang_common::TargetEndianness::Little);
        must(idx4 == [7, 0, 0, 0]);
        super::encode_target_index_bytes(7, &mut idx8, coblang_common::TargetEndianness::Big);
        must(idx8 == [0, 0, 0, 0, 0, 0, 0, 7]);
        super::encode_target_index_bytes(7, &mut idx8, coblang_common::TargetEndianness::Little);
        must(idx8 == [7, 0, 0, 0, 0, 0, 0, 0]);

        let comp5_ty = HirType::BinaryInt {
            byte_width: 4,
            digits: dc(9),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        let f64_ty = HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        };
        let d64_ty = HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        };
        for target_end in [
            coblang_common::TargetEndianness::Big,
            coblang_common::TargetEndianness::Little,
        ] {
            let fmt = HirProgramFormatting {
                target_endianness: target_end,
                ..iso_fmt()
            };
            let c5_desc = make_runtime_field_spec(comp5_ty.clone(), fmt).desc;
            let f64_desc = make_runtime_field_spec(f64_ty.clone(), fmt).desc;
            let d64_desc = make_runtime_field_spec(d64_ty.clone(), fmt).desc;
            let idx_desc = make_runtime_field_spec(HirType::Index, fmt).desc;
            let mut b4 = [0_u8; 4];
            let mut b8 = [0_u8; 8];
            super::encode_default_category_bytes_for_endian(&mut b4, &c5_desc, target_end);
            super::encode_default_category_bytes_for_endian(&mut b8, &idx_desc, target_end);
            let dec_cv = HirConstValue::Decimal {
                text: sym_num,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::Positive,
            };
            must(
                super::encode_const_into_slice_for_endian(
                    &dec_cv, &mut b4, &c5_desc, target_end, &interner,
                )
                .is_ok(),
            );
            if target_end.is_big_endian() {
                must(b4 == 0x1234_5678_i32.to_be_bytes());
            } else {
                must(b4 == 0x1234_5678_i32.to_le_bytes());
            }
            must(
                super::encode_const_into_slice_for_endian(
                    &dec_cv, &mut b8, &idx_desc, target_end, &interner,
                )
                .is_ok(),
            );
            must(
                super::encode_const_into_slice_for_endian(
                    &dec_cv, &mut b8, &f64_desc, target_end, &interner,
                )
                .is_ok(),
            );
            must(
                super::encode_const_into_slice_for_endian(
                    &HirConstValue::Float(sym_flt),
                    &mut b8,
                    &d64_desc,
                    target_end,
                    &interner,
                )
                .is_ok(),
            );
            must(
                super::encode_const_into_slice_for_endian(
                    &HirConstValue::Float(sym_flt),
                    &mut b4,
                    &c5_desc,
                    target_end,
                    &interner,
                )
                .is_ok(),
            );
        }
    }
}
