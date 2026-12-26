//! Cohesive `hierarchy` submodule for `layout`.

use super::alignment_and_size::instantiate_hierarchy_or_77;
use super::const_eval::{handle_condition_88, handle_constant_78};
use super::era_rules::{
    has_subordinate_hierarchy_child, next_non_88_is_subordinate, resolve_odo_targets,
};
use super::occurs_odo::handle_renames_66;
use super::redefines_and_renames::close_stack_to_level;
use super::same_as_typedef::{
    consume_same_as_subordinates, emit_non_matching_level_diagnostic, handle_like_entry,
    handle_same_as_entry, instantiate_typedef_entries, measure_typedef_byte_size,
    peek_occurs_group_sync_align, validate_and_record_special_names_role,
    validate_type_instance_clauses,
};
use super::{
    AncestorFrame, DataLayoutEnv, EntryKind, HierarchyAnchors, HierarchyCursor, NonTypeRoleAnchors,
    SectionLayoutCtx, SolvedDataLayout, SyncDialectRule, TypeRoleCursor, TypeRoleDispatch,
    VariableChildState, WorkEntryOrigin, solve_entry_slice_with_ids,
};
use crate::picture::PictureContext;
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};
use coblang_common::{
    ByteOffset, DataItemId, Dialect, FileConnectorId, LevelNumber, Result, ScaleFactor, ScopeId,
    SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, RelaxedSyntaxMode, SymbolInterner,
};
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirDataItem, HirStorageSection, HirType, Signedness,
    TruncationPolicy,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, DataDivision, DataEntry, DataEntryName, GlobalVisibility, JustificationMode,
    ResidencyKind, SyncAlignment, UsageKind,
};

impl SyncDialectRule {
    /// Selects the [`SyncDialectRule`] from `dialect` configuration and feature dispositions.
    ///
    /// # Arguments
    ///
    /// * `dialect` - Active [`DialectConfig`].
    #[must_use]
    pub fn from_dialect_config(dialect: &DialectConfig) -> Self {
        if dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::SynchronizedClause)
            == Some(&coblang_diag::FeatureDisposition::Ignore)
        {
            return Self::Ignored;
        }
        if dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::Ibmcomp)
            == Some(&coblang_diag::FeatureDisposition::Ok)
        {
            return Self::IbmDefault;
        }
        let ibm_sync_rule = dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::IbmSync)
            .copied();
        if ibm_sync_rule == Some(coblang_diag::FeatureDisposition::Ok) {
            return Self::IbmDefault;
        }
        if matches!(
            ibm_sync_rule,
            Some(
                coblang_diag::FeatureDisposition::Error
                    | coblang_diag::FeatureDisposition::Unconformable
                    | coblang_diag::FeatureDisposition::Ignore
            )
        ) || (dialect.base_dialect == Dialect::MicroFocus
            && dialect.binary_size != coblang_diag::BinarySizePolicy::TwoFourEight)
        {
            return Self::MicroFocus;
        }
        if matches!(
            dialect.base_dialect,
            Dialect::Default
                | Dialect::Gnu
                | Dialect::Cobol2002
                | Dialect::Cobol2014
                | Dialect::Cobol2023
                | Dialect::XOpen
        ) {
            return Self::Cobol2002;
        }
        Self::IbmDefault
    }

    /// Computes natural byte alignment (`1`, `2`, `4`, or `8`) for `ty` under `sync` and `usage` on 64-bit targets.
    ///
    /// # Arguments
    ///
    /// * `sync` - Effective `SYNCHRONIZED` alignment mode.
    /// * `usage` - Effective `USAGE` kind on the item, if any.
    /// * `ty` - Compiled [`HirType`].
    #[must_use]
    pub const fn alignment_for_item(
        self,
        sync: SyncAlignment,
        usage: Option<&UsageKind>,
        ty: &HirType,
    ) -> u32 {
        self.alignment_for_item_with_ptr_width(
            sync,
            usage,
            ty,
            coblang_common::PointerByteWidth::Bytes8,
        )
    }

    /// Computes natural byte alignment (`1`, `2`, `4`, or `8`) for `ty` parameterized by target `ptr_width`
    /// (`4`-byte alignment for pointers/indices on `wasm32-*` `ILP32`, `8`-byte alignment on 64-bit targets).
    ///
    /// # Arguments
    ///
    /// * `sync` - Effective `SYNCHRONIZED` alignment mode.
    /// * `usage` - Effective `USAGE` kind on the item, if any.
    /// * `ty` - Compiled [`HirType`].
    /// * `ptr_width` - Active target [`coblang_common::PointerByteWidth`].
    #[must_use]
    pub const fn alignment_for_item_with_ptr_width(
        self,
        sync: SyncAlignment,
        usage: Option<&UsageKind>,
        ty: &HirType,
        ptr_width: coblang_common::PointerByteWidth,
    ) -> u32 {
        if matches!(sync, SyncAlignment::Unsynchronized) {
            return 1;
        }
        if matches!(
            usage,
            Some(
                UsageKind::CompX
                    | UsageKind::CompN
                    | UsageKind::BinaryCharSigned
                    | UsageKind::BinaryCharUnsigned
                    | UsageKind::BinaryShortSigned
                    | UsageKind::BinaryShortUnsigned
                    | UsageKind::BinaryLongSigned
                    | UsageKind::BinaryLongUnsigned
                    | UsageKind::BinaryDoubleSigned
                    | UsageKind::BinaryDoubleUnsigned
                    | UsageKind::BinaryCLongSigned
                    | UsageKind::BinaryCLongUnsigned
            )
        ) {
            return 1;
        }
        match self {
            Self::Ignored => 1,
            Self::MicroFocus => match ty {
                HirType::Pointer
                | HirType::ProgramPointer
                | HirType::Index
                | HirType::ObjectRef { .. } => ptr_width.as_u32(),
                HirType::National { .. } | HirType::NationalEdited { .. } => 2,
                _ => 1,
            },
            Self::IbmDefault => match ty {
                HirType::BinaryInt { byte_width, .. } => match *byte_width {
                    1 => 1,
                    2 => 2,
                    _ => 4,
                },
                HirType::FloatBinary { .. }
                | HirType::FloatDecimal { .. }
                | HirType::Pointer
                | HirType::ProgramPointer
                | HirType::Index
                | HirType::ObjectRef { .. } => {
                    let sz = ty.static_byte_size_for_target(ptr_width);
                    if sz > 8 { 8 } else { sz }
                }
                HirType::National { .. } | HirType::NationalEdited { .. } => 2,
                _ => 1,
            },
            Self::Cobol2002 => {
                let max_align = ptr_width.as_u32();
                match ty {
                    HirType::BinaryInt { byte_width, .. } => match *byte_width {
                        1 => 1,
                        2 => 2,
                        3..=4 => 4,
                        _ => {
                            if max_align < 8 {
                                max_align
                            } else {
                                8
                            }
                        }
                    },
                    HirType::FloatBinary { .. }
                    | HirType::FloatDecimal { .. }
                    | HirType::Pointer
                    | HirType::ProgramPointer
                    | HirType::Index
                    | HirType::ObjectRef { .. } => {
                        let sz = ty.static_byte_size_for_target(ptr_width);
                        if sz > max_align { max_align } else { sz }
                    }
                    HirType::National { .. } | HirType::NationalEdited { .. } => 2,
                    _ => 1,
                }
            }
        }
    }
}

impl VariableChildState {
    /// Returns `true` when any subordinate variable-length ODO child has been seen.
    #[must_use]
    pub(super) const fn is_variable(self) -> bool {
        !matches!(self, Self::StaticSoFar)
    }

    /// Records an ODO child span if still in `StaticSoFar`.
    ///
    /// # Arguments
    ///
    /// * `odo_span` - Source span of the first subordinate ODO child.
    #[must_use]
    pub(super) const fn record_odo(self, odo_span: SourceSpan) -> Self {
        match self {
            Self::StaticSoFar => Self::SeenVariableChild(odo_span),
            other => other,
        }
    }
}

/// Solves all `DATA DIVISION` sections into `HirDataItem`s and populates `symtab` for `scope`.
///
/// # Arguments
///
/// * `data` - Parsed [`DataDivision`] AST.
/// * `scope` - Owning lexical scope ID.
/// * `pic_ctx` - Active [`PictureContext`] from `SPECIAL-NAMES`.
/// * `dialect` - Active [`DialectConfig`].
/// * `symtab` - Shared [`SymbolTable`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
pub fn solve_data_division(
    data: &DataDivision,
    scope: ScopeId,
    pic_ctx: PictureContext,
    dialect: &DialectConfig,
    symtab: &mut SymbolTable,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<SolvedDataLayout> {
    solve_data_division_with_preload(
        SolvedDataLayout::default(),
        data,
        scope,
        pic_ctx,
        DataLayoutEnv {
            dialect,
            symtab,
            interner,
            sink,
        },
    )
}

/// Solves all `DATA DIVISION` sections starting from an optional `preloaded` inherited-`GLOBAL` layout.
///
/// # Arguments
///
/// * `out` - Preloaded [`SolvedDataLayout`] containing any inherited `GLOBAL` items.
/// * `data` - Parsed [`DataDivision`] AST.
/// * `scope` - Owning lexical scope ID.
/// * `pic_ctx` - Active [`PictureContext`] from `SPECIAL-NAMES`.
/// * `env` - Shared [`DataLayoutEnv`] holding dialect configuration, symbol tables, and diagnostic sink.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
pub fn solve_data_division_with_preload(
    mut out: SolvedDataLayout,
    data: &DataDivision,
    scope: ScopeId,
    pic_ctx: PictureContext,
    env: DataLayoutEnv<'_>,
) -> Result<SolvedDataLayout> {
    let DataLayoutEnv {
        dialect,
        symtab,
        interner,
        sink,
    } = env;
    symtab.inject_special_registers(scope, &mut out.items, interner)?;
    symtab.inject_custom_registers(scope, &dialect.custom_registers, &mut out.items, interner)?;
    for dreg in &dialect.disabled_registers {
        let dsym = interner.intern(dreg)?;
        symtab.evict_synthesized_register_chain(scope, dsym, &out.items);
    }
    let has_linage_fd = data.file_section.iter().any(|fd| fd.linage.is_some());
    let lc_sym = interner
        .lookup("LINAGE-COUNTER")
        .unwrap_or(SymbolId::new(0));
    if has_linage_fd && let Some(sc) = symtab.scope_mut(scope) {
        let _ignored = sc.by_name.remove(&lc_sym);
    }

    solve_file_section_fds(
        &data.file_section,
        (scope, lc_sym, pic_ctx),
        &mut out,
        DataLayoutEnv {
            dialect,
            symtab,
            interner,
            sink,
        },
    );

    for (entries, sec) in [
        (&data.working_storage, HirStorageSection::WorkingStorage),
        (&data.local_storage, HirStorageSection::LocalStorage),
        (&data.linkage, HirStorageSection::Linkage),
    ] {
        let mut ctx = SectionLayoutCtx {
            scope,
            section: sec,
            file_qual: None,
            inherited_global: GlobalVisibility::Local,
            pic_ctx,
            dialect,
            symtab,
            interner,
            sink,
        };
        solve_entry_slice(entries, &mut out, &mut ctx);
    }

    if !data.communication_section.is_empty() {
        let mut comm_ctx = SectionLayoutCtx {
            scope,
            section: HirStorageSection::WorkingStorage,
            file_qual: None,
            inherited_global: GlobalVisibility::Local,
            pic_ctx,
            dialect,
            symtab,
            interner,
            sink,
        };
        solve_communication_section_cds(&data.communication_section, &mut out, &mut comm_ctx);
    }

    crate::m18_report::solve_report_section_storage_infallible(
        &data.report_section,
        scope,
        pic_ctx,
        &mut out,
        DataLayoutEnv {
            dialect,
            symtab,
            interner,
            sink,
        },
    );

    resolve_odo_targets(data, scope, &mut out, dialect, symtab, interner, sink);
    Ok(out)
}

/// Solves all `FILE SECTION` `FD`/`SD` record layouts, `LINAGE-COUNTER` items, and `01` implicit `REDEFINES` bindings.
///
/// # Arguments
///
/// * `file_section` - Parsed [`coblang_syntax::ast::FdSdEntry`] slice.
/// * `scope_cfg` - `(scope, linage_counter_sym, pic_ctx)` unit configuration triple.
/// * `out` - Mutable [`SolvedDataLayout`] accumulator.
/// * `env` - Shared [`DataLayoutEnv`].
pub(super) fn solve_file_section_fds(
    file_section: &[coblang_syntax::ast::FdSdEntry],
    scope_cfg: (ScopeId, SymbolId, PictureContext),
    out: &mut SolvedDataLayout,
    env: DataLayoutEnv<'_>,
) {
    let (scope, lc_sym, pic_ctx) = scope_cfg;
    let DataLayoutEnv {
        dialect,
        symtab,
        interner,
        sink,
    } = env;
    for fd in file_section {
        let fc_id = FileConnectorId::new(u32::try_from(out.fd_bindings.len()).unwrap_or(0));
        symtab.insert_symbol(
            scope,
            fd.file_name,
            SymbolCandidate {
                target: ResolvedSymbol::File(fc_id),
                qualifiers: Vec::new(),
                visibility: fd.global,
            },
        );
        if fd.linage.is_some() {
            register_fd_linage_counter(fd, fc_id, lc_sym, scope, out, symtab);
        }
        let start_item_len = out.items.len();
        let mut ctx = SectionLayoutCtx {
            scope,
            section: HirStorageSection::FileSection(fc_id),
            file_qual: Some(fd.file_name),
            inherited_global: fd.global,
            pic_ctx,
            dialect,
            symtab,
            interner,
            sink,
        };
        solve_entry_slice(&fd.records, out, &mut ctx);
        let mut rec_ids = Vec::new();
        let mut max_rec = 0_u32;
        for item in out.items.get_mut(start_item_len..).unwrap_or(&mut []) {
            if item.level == LevelNumber::Hierarchy(1) {
                if let Some(&first_rec_id) = rec_ids.first() {
                    item.redefines = Some(first_rec_id);
                }
                rec_ids.push(item.id);
                max_rec = max_rec.max(item.total_byte_size);
            }
        }
        out.fd_bindings
            .push((fd.file_name, fc_id, rec_ids, max_rec, fd.span));
    }
}

/// Solves `COMMUNICATION SECTION` `CD` synthesized descriptors and binds trailing `01` overlay records.
///
/// # Arguments
///
/// * `cds` - Parsed [`coblang_syntax::ast::CommDescriptionAst`] slice.
/// * `out` - Mutable [`SolvedDataLayout`] accumulator.
/// * `ctx` - Working-storage section layout context.
pub(super) fn solve_communication_section_cds(
    cds: &[coblang_syntax::ast::CommDescriptionAst],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    for cd in cds {
        let cd_start = out.items.len();
        solve_entry_slice(&cd.synthesized_cd_entries, out, ctx);
        let cd_item_id = out
            .items
            .get(cd_start)
            .map_or(DataItemId::new(0), |it| it.id);
        let cd_base_bytes = out.items.get(cd_start).map_or(0, |it| it.total_byte_size);
        let mut max_bytes = cd_base_bytes;
        let rec_start = out.items.len();
        solve_entry_slice(&cd.record_entries, out, ctx);
        for item in out.items.get_mut(rec_start..).unwrap_or(&mut []) {
            if item.level == LevelNumber::Hierarchy(1) {
                item.redefines = Some(cd_item_id);
                let _ignored = out.comm_overlay_roots.insert(item.id);
                max_bytes = max_bytes.max(item.total_byte_size);
            }
        }
        if max_bytes > cd_base_bytes {
            for cd_item in out.items.iter_mut().skip(cd_start).take(1) {
                cd_item.total_byte_size = max_bytes;
                cd_item.ty = HirType::Group {
                    static_byte_len: max_bytes,
                    odo_presence: DynamicOdoPresence::StaticSize,
                };
            }
        }
        let (direction, initial, dest_occurs) =
            crate::comm_sema::map_comm_cd_direction(cd.direction);
        out.comm_cds.push(coblang_hir::HirCommCd {
            cd_item: cd_item_id,
            direction,
            initial,
            dest_occurs,
            span: cd.span,
        });
    }
}

/// Registers a per-`FD` `LINAGE-COUNTER OF <file>` 32-bit special register in `out` and `symtab`.
///
/// # Arguments
///
/// * `fd` - Source `FD` AST entry.
/// * `fc_id` - Assigned [`FileConnectorId`].
/// * `lc_sym` - Interned `"LINAGE-COUNTER"` symbol.
/// * `scope` - Unit [`ScopeId`].
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `symtab` - Mutable [`SymbolTable`].
pub(super) fn register_fd_linage_counter(
    fd: &coblang_syntax::ast::FdSdEntry,
    fc_id: FileConnectorId,
    lc_sym: SymbolId,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    symtab: &mut SymbolTable,
) {
    let lc_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
    out.items.push(HirDataItem {
        id: lc_id,
        scope,
        name: Some(lc_sym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::SpecialRegister,
        ty: HirType::BinaryInt {
            byte_width: 4,
            digits: coblang_common::DigitCount::try_new(9)
                .unwrap_or(coblang_common::DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 4,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: fd.span,
    });
    symtab.insert_symbol(
        scope,
        lc_sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(lc_id),
            qualifiers: vec![fd.file_name],
            visibility: fd.global,
        },
    );
    out.fd_linage_counters.push((fc_id, lc_id));
}

/// Lays out a contiguous slice of `DataEntry` declarations within a single section.
///
/// # Arguments
///
/// * `entries` - Slice of AST entries.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(super) fn solve_entry_slice(
    entries: &[DataEntry],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let _ignored = solve_entry_slice_with_ids(entries, out, ctx);
}

/// Attempts to handle `TYPEDEF`, `TYPE`/`USAGE <typedef>`, `SAME AS`, or `LIKE` role on `cursor.entry`.
///
/// # Arguments
///
/// * `cursor` - Active [`TypeRoleCursor`] pointing at the current entry.
/// * `anchors` - `(&mut current_01_root, &mut current_renames_anchor, &mut last_conditional_item)` tuple.
/// * `mapped_id` - Output mapped `Option<DataItemId>` for `cursor.idx`.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(super) fn try_dispatch_type_role_entry(
    cursor: &TypeRoleCursor<'_>,
    anchors: (
        &mut Option<DataItemId>,
        &mut Option<DataItemId>,
        &mut Option<(DataItemId, GlobalVisibility)>,
    ),
    mapped_id: &mut Option<DataItemId>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> TypeRoleDispatch {
    let TypeRoleCursor {
        entries,
        idx,
        origin,
        entry,
    } = *cursor;
    let (current_01_root, current_renames_anchor, last_conditional_item) = anchors;
    match entry.flags.type_role {
        coblang_syntax::ast::TypeRole::DataInstance => TypeRoleDispatch::NotHandled,
        coblang_syntax::ast::TypeRole::Typedef { base, strength } => {
            close_stack_to_level(stack, 1, &mut out.items, ctx);
            let span_end =
                collect_typedef_template(entries, idx, entry, (base, strength), out, ctx);
            *last_conditional_item = None;
            TypeRoleDispatch::AdvanceTo(span_end)
        }
        coblang_syntax::ast::TypeRole::TypeInstance { type_sym, syntax } => {
            let (bad_sub_span, next_idx) = if origin == WorkEntryOrigin::SourceWritten {
                consume_same_as_subordinates(entries, idx, entry)
            } else {
                (None, idx + 1)
            };
            validate_type_instance_clauses(entry, syntax, bad_sub_span, ctx);
            if let LevelNumber::Hierarchy(decl_lvl) = entry.level {
                let is_expanded_child = entry.clause_counts.typedef_origin
                    == coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild;
                let close_to = stack
                    .iter()
                    .position(|f| {
                        if is_expanded_child {
                            f.level >= decl_lvl
                        } else {
                            f.declared_level >= decl_lvl
                        }
                    })
                    .and_then(|i| stack.get(i))
                    .map_or(decl_lvl, |f| f.level);
                close_stack_to_level(stack, close_to, &mut out.items, ctx);
            } else {
                close_stack_to_level(stack, 1, &mut out.items, ctx);
            }
            instantiate_typedef_entries(entry, type_sym, stack, out, ctx).map_or(
                TypeRoleDispatch::AdvanceTo(next_idx),
                |expanded| TypeRoleDispatch::SpliceExpanded {
                    replace_end: next_idx,
                    expanded,
                },
            )
        }
        coblang_syntax::ast::TypeRole::SameAs(ref path) => {
            let (bad_sub_span, next_idx) = consume_same_as_subordinates(entries, idx, entry);
            if let Some(same_id) = handle_same_as_entry(entry, path, bad_sub_span, stack, out, ctx)
            {
                if entry.level == LevelNumber::Hierarchy(1) {
                    *current_01_root = Some(same_id);
                    *current_renames_anchor = Some(same_id);
                } else if entry.level == LevelNumber::Independent77 {
                    *current_renames_anchor = Some(same_id);
                }
                *mapped_id = Some(same_id);
            }
            TypeRoleDispatch::AdvanceTo(next_idx)
        }
        coblang_syntax::ast::TypeRole::Like {
            ref path,
            length_delta,
        } => {
            let (bad_sub_span, next_idx) = consume_same_as_subordinates(entries, idx, entry);
            if let Some(like_id) =
                handle_like_entry(entry, path, length_delta, bad_sub_span, stack, out, ctx)
            {
                if entry.level == LevelNumber::Hierarchy(1) {
                    *current_01_root = Some(like_id);
                    *current_renames_anchor = Some(like_id);
                } else if entry.level == LevelNumber::Independent77 {
                    *current_renames_anchor = Some(like_id);
                }
                *mapped_id = Some(like_id);
            }
            TypeRoleDispatch::AdvanceTo(next_idx)
        }
    }
}

/// Dispatches non-typedef [`DataEntry`] items by level (`78`, `88`, `66`, `77`, `01`..`49`).
///
/// # Arguments
///
/// * `work` - Expanded entry slice.
/// * `idx` - Current index into `work`.
/// * `entry` - Current [`DataEntry`].
/// * `anchors` - Mutable `(current_01_root, current_renames_anchor, last_conditional_item)` state.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(super) fn dispatch_non_type_role_entry(
    work: &[DataEntry],
    idx: usize,
    entry: &DataEntry,
    anchors: NonTypeRoleAnchors<'_>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    let (current_01_root, current_renames_anchor, last_conditional_item, last_data_item) = anchors;
    match entry.level {
        LevelNumber::Constant78 => {
            handle_constant_78(entry, *last_data_item, stack, out, ctx);
            *last_conditional_item = None;
            None
        }
        LevelNumber::Condition88 => {
            handle_condition_88(entry, *last_conditional_item, stack, out, ctx);
            None
        }
        LevelNumber::Renames66 => {
            close_stack_to_level(stack, 1, &mut out.items, ctx);
            handle_renames_66(entry, *current_01_root, *current_renames_anchor, out, ctx);
            *last_conditional_item = None;
            None
        }
        LevelNumber::Independent77 => {
            *current_01_root = None;
            let (id, vis) = handle_independent_77_entry(work, idx, entry, stack, out, ctx);
            *current_renames_anchor = Some(id);
            *last_conditional_item = Some((id, vis));
            Some(id)
        }
        LevelNumber::Hierarchy(lvl) => handle_hierarchy_entry(
            &HierarchyCursor {
                work,
                idx,
                entry,
                lvl,
            },
            (
                current_01_root,
                current_renames_anchor,
                last_conditional_item,
                *last_data_item,
            ),
            stack,
            out,
            ctx,
        ),
    }
}

/// Validates and instantiates a hierarchical (`01`..`49`) [`DataEntry`].
///
/// # Arguments
///
/// * `cursor` - Hierarchical entry cursor (`work`, `idx`, `entry`, `lvl`).
/// * `anchors` - Mutable `(current_01_root, current_renames_anchor, last_conditional_item, last_data_item)` state.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(super) fn handle_hierarchy_entry(
    cursor: &HierarchyCursor<'_>,
    anchors: HierarchyAnchors<'_>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    let HierarchyCursor {
        work,
        idx,
        entry,
        lvl,
    } = *cursor;
    let (current_01_root, current_renames_anchor, last_conditional_item, last_data_item) = anchors;
    if entry.flags.residency == ResidencyKind::CompileTimeConstant {
        close_stack_to_level(stack, 1, &mut out.items, ctx);
        handle_constant_78(entry, last_data_item, stack, out, ctx);
        *last_conditional_item = None;
        None
    } else {
        close_and_validate_hierarchy_level(
            lvl,
            entry.clause_counts.typedef_origin,
            entry.span,
            stack,
            &mut out.items,
            ctx,
        );
        let entry_kind = if has_subordinate_hierarchy_child(work, idx, lvl) {
            EntryKind::Group
        } else {
            EntryKind::Elementary
        };
        let occ_sync = if matches!(entry_kind, EntryKind::Group) && entry.occurs.is_some() {
            peek_occurs_group_sync_align(work, idx, lvl, stack, ctx)
        } else {
            1
        };
        let (id, vis) =
            instantiate_hierarchy_or_77(entry, (lvl, entry_kind, occ_sync), stack, out, ctx);
        record_entry_post_hooks(entry, id, out, ctx);
        if lvl == 1 {
            *current_01_root = Some(id);
            *current_renames_anchor = Some(id);
        }
        *last_conditional_item = Some((id, vis));
        Some(id)
    }
}

/// Validates and instantiates an independent level-`77` [`DataEntry`].
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Index of `entry` in `entries`.
/// * `entry` - Level-`77` [`DataEntry`].
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(super) fn handle_independent_77_entry(
    entries: &[DataEntry],
    idx: usize,
    entry: &DataEntry,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (DataItemId, GlobalVisibility) {
    close_stack_to_level(stack, 1, &mut out.items, ctx);
    if next_non_88_is_subordinate(entries, idx) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `77` item must be elementary and cannot have subordinate items"),
        ));
    }
    let (id, vis) =
        instantiate_hierarchy_or_77(entry, (77, EntryKind::Elementary, 1), stack, out, ctx);
    record_entry_post_hooks(entry, id, out, ctx);
    (id, vis)
}

/// Closes open group frames `>= lvl` and emits non-matching level or missing-`01` diagnostics.
///
/// # Arguments
///
/// * `lvl` - Incoming hierarchy level (`1`..=`49`).
/// * `typedef_origin` - Provenance of the entry (`ExpandedChild` compares normalized `f.level`).
/// * `span` - Entry span.
/// * `stack` - Open ancestor stack.
/// * `items` - Program `HirDataItem` arena.
/// * `ctx` - Layout context.
pub(super) fn close_and_validate_hierarchy_level(
    lvl: u8,
    typedef_origin: coblang_syntax::ast::data_div::TypedefExpansionOrigin,
    span: SourceSpan,
    stack: &mut Vec<AncestorFrame>,
    items: &mut [HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let is_expanded_child =
        typedef_origin == coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild;
    let close_to = stack
        .iter()
        .find(|f| {
            if is_expanded_child {
                f.level >= lvl
            } else {
                f.declared_level >= lvl
            }
        })
        .map_or(lvl, |f| f.level);
    let popped_deeper = lvl > 1
        && stack.last().is_some_and(|top| {
            if is_expanded_child {
                top.level > lvl
            } else {
                top.declared_level > lvl
            }
        });
    let had_matching_level = stack.iter().any(|f| {
        if is_expanded_child {
            f.level == lvl
        } else {
            f.declared_level == lvl
        }
    });
    close_stack_to_level(stack, close_to, items, ctx);
    if popped_deeper && !had_matching_level && !stack.is_empty() {
        emit_non_matching_level_diagnostic(lvl, span, ctx);
    }
    if lvl > 1 && stack.is_empty() && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("level `{lvl:02}` entry has no enclosing `01` record"),
        ));
    }
}

/// Records `SPECIAL-NAMES` role and ISO `VALIDATE` rules on a newly allocated [`DataItemId`].
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`].
/// * `id` - Allocated [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn record_entry_post_hooks(
    entry: &DataEntry,
    id: DataItemId,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if entry.flags.residency == ResidencyKind::ConstantSection
        || out
            .items
            .get(id.as_u32() as usize)
            .and_then(|it| it.parent)
            .is_some_and(|pid| out.constant_section_items.contains(&pid))
    {
        out.constant_section_items.insert(id);
    }
    if let Some(sn_role) = entry.flags.special_names_role {
        validate_and_record_special_names_role(entry, sn_role, id, out, ctx);
    }
    if let Some(val_spec) = &entry.flags.validation {
        out.validation_rules.entry(id).or_default().spec = Some((**val_spec).clone());
    }
    validate_and_record_pic_l_entry(entry, id, out, ctx);
}

/// Returns `true` when `raw` contains an `'L'`/`'l'` character outside `(...)` repetition factors.
///
/// # Arguments
///
/// * `raw` - Raw `PICTURE` character-string text.
#[must_use]
pub(super) fn has_unparenthesized_pic_l(raw: &str) -> bool {
    let mut depth = 0_u32;
    for b in raw.bytes() {
        if b == b'(' {
            depth = depth.saturating_add(1);
        } else if b == b')' {
            depth = depth.saturating_sub(1);
        } else if b.eq_ignore_ascii_case(&b'L') && depth == 0 {
            return true;
        }
    }
    false
}

/// Validates ISO 2023 `PICTURE L ... DEPENDING [ON]` clause combinations and queues target resolution.
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`].
/// * `id` - Allocated [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn validate_and_record_pic_l_entry(
    entry: &DataEntry,
    id: DataItemId,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let cur_upper = ctx.pic_ctx.currency_symbol.to_ascii_uppercase();
    let raw_pic_opt = entry
        .picture
        .and_then(|(s, _)| ctx.interner.resolve_original(s).ok());
    let has_any_l = cur_upper != 'L' && raw_pic_opt.is_some_and(has_unparenthesized_pic_l);
    if let Some((_, dep_sp)) = &entry.flags.pic_depending_on
        && !has_any_l
        && entry.occurs.is_none()
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(*dep_sp),
            String::from(
                "DEPENDING clause needs either an OCCURS clause or a variable-length PICTURE",
            ),
        ));
    }
    if !has_any_l {
        return;
    }
    if entry.flags.pic_depending_on.is_none() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("variable-length PICTURE requires DEPENDING clause"),
        ));
    }
    let item_lbl = match entry.name {
        DataEntryName::Named(s) => ctx.interner.resolve_original(s).unwrap_or("FILLER"),
        DataEntryName::Filler => "FILLER",
    };
    if entry.value.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("variable-length PICTURE and VALUE are mutually exclusive"),
        ));
    }
    if entry.blank_when_zero == BlankWhenZeroMode::BlankWhenZero {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            format!("'{item_lbl}' cannot have BLANK WHEN ZERO clause"),
        ));
    }
    if entry.justified == JustificationMode::JustifiedRight {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            format!("'{item_lbl}' cannot have JUSTIFIED RIGHT clause"),
        ));
    }
    let is_char_display_ty = out.items.get(id.as_u32() as usize).is_some_and(|it| {
        matches!(
            it.ty,
            HirType::Alphabetic { .. } | HirType::Alphanumeric { .. }
        )
    });
    let valid_leading_l = is_char_display_ty
        && raw_pic_opt.is_some_and(|raw| {
            raw.strip_prefix(['L', 'l'])
                .is_some_and(|rest| !has_unparenthesized_pic_l(rest))
        })
        && entry
            .usage
            .as_ref()
            .is_none_or(|u| *u == UsageKind::Display);
    if valid_leading_l && let Some((path, dep_sp)) = &entry.flags.pic_depending_on {
        out.next_pic_l_ordinal = out.next_pic_l_ordinal.saturating_add(1);
        out.pending_pic_l
            .push((id, path.clone(), *dep_sp, out.next_pic_l_ordinal));
    }
}

/// Collects an `01`/`77 ... IS TYPEDEF` entry and its subordinate children into `out.typedefs`, returning the next index.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `start_idx` - Index of the `TYPEDEF` root entry.
/// * `root` - Root `TYPEDEF` [`DataEntry`].
/// * `spec` - `(base_opt, strength)` pair describing base `TYPEDEF` derivation and `STRONG` nominal typing.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn collect_typedef_template(
    entries: &[DataEntry],
    start_idx: usize,
    root: &DataEntry,
    spec: (
        Option<(SymbolId, coblang_syntax::ast::TypeInstanceSyntax)>,
        coblang_syntax::ast::TypedefStrength,
    ),
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> usize {
    let (base_opt, strength) = spec;
    let root_lvl = root.level.as_u8();
    let allow_77 = ctx.dialect.base_dialect != Dialect::Cobol85
        || ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed;
    if root_lvl != 1 && !(allow_77 && root_lvl == 77) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(root.span),
            String::from("`TYPEDEF` is only permitted on `01` level entries"),
        ));
    }
    let mut end = start_idx + 1;
    while let Some(next) = entries.get(end) {
        match next.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => end += 1,
            LevelNumber::Hierarchy(l) if root_lvl == 1 && l > root_lvl => end += 1,
            _ => break,
        }
    }
    let mut slice = if let Some((base_sym, syntax)) = base_opt {
        validate_type_instance_clauses(root, syntax, None, ctx);
        let empty_stack = Vec::new();
        let mut exp =
            instantiate_typedef_entries(root, base_sym, &empty_stack, out, ctx).unwrap_or_default();
        exp.extend_from_slice(entries.get(start_idx + 1..end).unwrap_or(&[]));
        exp
    } else {
        entries.get(start_idx..end).unwrap_or(&[]).to_vec()
    };
    if let Some(first) = slice.first_mut() {
        first.flags.type_role = coblang_syntax::ast::TypeRole::DataInstance;
    }
    let is_strong = strength == coblang_syntax::ast::TypedefStrength::Strong
        || base_opt.is_some_and(|(bs, _)| out.strong_typedefs.contains(&bs));
    if is_strong {
        for item_entry in &slice {
            if item_entry.redefines.is_some() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(item_entry.span),
                    String::from("`REDEFINES` is not permitted within a `STRONG` `TYPEDEF`"),
                ));
            }
        }
    }
    if let DataEntryName::Named(sym) = root.name {
        for ch in slice.get(1..).unwrap_or(&[]) {
            let self_ref = match ch.flags.type_role {
                coblang_syntax::ast::TypeRole::TypeInstance { type_sym, .. } => type_sym == sym,
                coblang_syntax::ast::TypeRole::Typedef {
                    base: Some((bs, _)),
                    ..
                } => bs == sym,
                _ => false,
            };
            if self_ref {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(ch.span),
                    String::from("item may not reference itself"),
                ));
            }
        }
        if is_strong {
            let _ignored = out.strong_typedefs.insert(sym);
        }
        let solved_sz = measure_typedef_byte_size(&slice, out, ctx);
        out.typedef_sizes.insert(sym, solved_sz);
        out.typedefs.insert(sym, slice);
    }
    end
}
